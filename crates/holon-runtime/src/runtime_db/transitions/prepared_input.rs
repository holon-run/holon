//! Original whole-transaction receipts for explicitly frozen transition commands.
//!
//! Prepared commands own their payload exactly once. A replay carries the
//! original outcome only; current installation facts come from a fresh resolver.
use super::*;
#[path = "prepared_child_monitor_binding.rs"]
mod child_binding;
#[path = "prepared_child_task_running.rs"]
mod child_running;
#[path = "prepared_child_task_terminal.rs"]
mod child_terminal;
#[path = "prepared_command_task_terminal.rs"]
mod command_terminal;
#[path = "prepared_task_terminal_business.rs"]
mod task_terminal_business;
use crate::diagnostics::attribution;
use crate::runtime_db::input_mutation_receipts::{
    canonical_command_digest, insert_input_mutation_receipt_tx, lookup_input_mutation_receipt_tx,
    InputMutationFamily, InputMutationOutcome, InputMutationReceipt, InputMutationResult,
    InputMutationScopeOutcome, PreparedInputMutation,
};
use crate::runtime_db::provider_admission::acknowledge_frozen_stopped_provider_pause_tx;
use crate::runtime_db::repositories;
use crate::runtime_db::write_queue::RuntimeDbWriteContext;
use crate::types::MessageOrigin;
pub(in crate::runtime_db) use child_binding::ExistingOriginalChildBindingWriteProof;
pub(in crate::runtime_db) use child_running::ExistingOriginalChildRunningWriteProof;
pub(crate) use child_terminal::OriginalChildStatusSelection;
use holon_storage::write_callback_phases::{WriteCallbackPhase, WriteCallbackPhases};
#[path = "prepared_timer.rs"]
mod timer_writes;
#[path = "prepared_external_trigger.rs"]
mod trigger_writes;
pub(crate) use timer_writes::{PreparedTimerTransition, TimerMutationOutcome};
pub(crate) use trigger_writes::{
    ExternalTriggerMutationOutcome, PreparedExternalTriggerTransition,
};
#[path = "prepared_task_baselines.rs"]
mod task_baselines;
#[path = "prepared_task_stop.rs"]
mod task_stop;
#[path = "prepared_task_stop_phase.rs"]
mod task_stop_phase;
#[path = "prepared_input_task_writes.rs"]
mod task_writes;
pub(crate) use task_baselines::PreparedTaskBaselines;
pub(crate) use task_stop_phase::worktree_receipt_exists_tx;
#[path = "prepared_current_writes.rs"]
mod current_writes;
#[path = "prepared_live_input.rs"]
mod live_input;
#[path = "prepared_live_task.rs"]
mod live_task;
#[cfg(test)]
pub(crate) fn with_full_task_oracle<T>(run: impl FnOnce() -> T) -> T {
    live_task::with_full_task_oracle(run)
}
#[path = "prepared_input_native_birth.rs"]
mod native_input;
#[path = "prepared_task_status_metadata.rs"]
mod task_status_metadata;
#[path = "prepared_task_stop_result.rs"]
mod task_stop_result;

/// Exact source, nonterminal Turn and execution baseline for an online
/// recovery write. Capture on the read side; recheck under the settlement writer.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub(crate) struct TerminalSettlementFence {
    queue: QueueEntryRecord,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<Box<BoundFailureSource>>,
    turn_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    turn: Option<TurnRecord>,
    attempt: Option<crate::domain::execution_protocol::ExecutionAttempt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pending_command: Option<Box<ToolExecutionRecord>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    abort_intent: Option<crate::runtime_db::current_run_abort::CurrentRunAbortIntent>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
struct BoundFailureSource {
    message: MessageEnvelope,
    revision: u64,
    require_attachment: bool,
}

impl TerminalSettlementFence {
    pub(crate) fn source(&self) -> Option<&MessageEnvelope> {
        self.source.as_ref().map(|source| &source.message)
    }

    fn bind_source_tx(
        &mut self,
        tx: &Transaction<'_>,
        scope: &InputEvidenceScope,
        require_attachment: bool,
    ) -> Result<()> {
        use crate::runtime::resident_input_evidence::{InputEvidenceFamily, InputEvidenceKey};
        use crate::runtime_db::input_evidence_snapshot as inputs;
        let id = &self.queue.message_id;
        let key = InputEvidenceKey::new(InputEvidenceFamily::Message, id);
        inputs::require_existing_owned_input_evidence_tx(tx, scope, &key)?;
        let revision = inputs::canonical_input::revision_on(tx, scope, &key)?
            .context("missing bound Message revision")?;
        if require_attachment {
            let attempt = self.attempt.as_ref().context("missing bound attempt")?;
            anyhow::ensure!(
                crate::runtime_db::task_result_settlement::canonical_live_turn_id_tx(tx, attempt)?
                    .as_ref()
                    == Some(&self.turn_id),
                "bound failure attachment changed"
            );
        }
        self.source = Some(Box::new(BoundFailureSource {
            message: crate::runtime_db::evidence::committed_message_tx(tx, &scope.agent_id, id)?,
            revision,
            require_attachment,
        }));
        Ok(())
    }

    pub(crate) fn for_bound_failure(
        runtime_db: &RuntimeDb,
        scope: &InputEvidenceScope,
        record: &QueueEntryRecord,
        message: &MessageEnvelope,
        run_id: &str,
        turn_id: &str,
        attempt_id: &str,
        require_attachment: bool,
    ) -> Result<Self> {
        let fence = runtime_db.read_for_preparation(|tx| {
            let mut fence = Self::read_tx(tx, record, turn_id, None, None)?;
            fence.bind_source_tx(tx, scope, require_attachment)?;
            Ok(fence)
        })?;
        let turn = fence.turn.as_ref().context("missing bound failure Turn")?;
        let attempt = fence
            .attempt
            .as_ref()
            .context("missing bound failure attempt")?;
        anyhow::ensure!(
            fence.source() == Some(message)
                && attempt.attempt_id == attempt_id
                && attempt.run_id.as_deref().is_none_or(|id| id == run_id)
                && message.id == record.message_id
                && message.agent_id == record.agent_id
                && turn.run_id.as_deref() == Some(run_id)
                && turn.effective_owner() == attempt.turn_owner()
                && message.message_seq == Some(attempt.source.generation),
            "terminal settlement original execution changed"
        );
        Ok(fence)
    }

    pub(crate) fn has_open_turn_for_message_tx(
        tx: &Transaction<'_>,
        agent_id: &str,
        message_id: &str,
    ) -> Result<bool> {
        let exists: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM turn_records
                WHERE agent_id = ?1
                  AND (trigger_message_id = ?2
                       OR json_extract(payload_json, '$.trigger.message_id') = ?2)
                  AND json_type(payload_json, '$.terminal') IS NOT 'object'
            )",
            params![agent_id, message_id],
            |row| row.get(0),
        )?;
        Ok(exists)
    }

    pub(crate) fn capture(
        runtime_db: &RuntimeDb,
        record: &QueueEntryRecord,
        turn_id: &str,
        attempt_id: Option<&str>,
        abort_retry: Option<&TurnRecord>,
    ) -> Result<Self> {
        let fence = runtime_db
            .read_for_preparation(|tx| Self::read_tx(tx, record, turn_id, abort_retry, None))?;
        anyhow::ensure!(
            fence
                .attempt
                .as_ref()
                .map(|attempt| attempt.attempt_id.as_str())
                == attempt_id,
            "terminal settlement execution binding changed"
        );
        Ok(fence)
    }

    pub(crate) fn for_command_exit(
        runtime_db: &RuntimeDb,
        record: &QueueEntryRecord,
        run_id: &str,
        attempt_id: &str,
        pending: &ToolExecutionRecord,
    ) -> Result<Self> {
        let turn_id = pending.turn_id.as_deref().context("missing command Turn")?;
        let fence = runtime_db.read_for_preparation(|tx| {
            Self::read_tx(tx, record, turn_id, None, Some(&pending.id))
        })?;
        let turn = fence.turn.as_ref().context("missing command Turn")?;
        anyhow::ensure!(
            turn.run_id.as_deref() == Some(run_id)
                && turn.turn_index == pending.turn_index
                && fence.attempt.as_ref().is_some_and(|attempt| {
                    // Activation attempts may predate run allocation. The linked
                    // Turn above must always carry the exact run.
                    attempt.attempt_id == attempt_id
                        && attempt.run_id.as_deref().is_none_or(|id| id == run_id)
                })
                && pending.status == crate::types::ToolExecutionStatus::Pending
                && fence.pending_command.as_deref() == Some(pending),
            "foreground command no longer owns the pending attempt {attempt_id}"
        );
        Ok(fence)
    }

    pub(crate) fn has_command_abort(&self) -> bool {
        self.pending_command.is_some() && self.abort_intent.is_some()
    }

    // An abort can win after capture. Only attach its intent; never refresh
    // the queue, Turn, open attempt or pending command from a new baseline.
    pub(crate) fn bind_command_abort(&mut self, runtime_db: &RuntimeDb) -> Result<()> {
        anyhow::ensure!(
            self.pending_command.is_some(),
            "operator abort won the terminal settlement fence"
        );
        let turn = self.turn.as_ref().context("missing command Turn")?;
        let attempt = self.attempt.as_ref().context("missing command attempt")?;
        if self.abort_intent.is_none() {
            self.abort_intent = Some(runtime_db.read_for_preparation(|tx| {
                crate::runtime_db::current_run_abort::exact_abort_intent_tx(
                    tx,
                    turn,
                    &self.queue.message_id,
                    Some(&attempt.attempt_id),
                )
            })?);
        }
        Ok(())
    }

    fn read_tx(
        tx: &Transaction<'_>,
        record: &QueueEntryRecord,
        turn_id: &str,
        abort_retry: Option<&TurnRecord>,
        command_id: Option<&str>,
    ) -> Result<Self> {
        use crate::domain::execution_protocol::ExecutionAttemptState;
        let payload: String = tx.query_row(
            "SELECT payload_json FROM queue_entries WHERE message_id = ?1",
            [&record.message_id],
            |row| row.get(0),
        )?;
        let queue = repositories::decode_queue_entry_payload(&payload)?;
        anyhow::ensure!(
            queue.status == QueueEntryStatus::Dequeued
                && queue.agent_id == record.agent_id
                && queue.message_id == record.message_id
                && queue.created_at == record.created_at
                && queue.priority == record.priority,
            "terminal settlement source or Turn is no longer unsettled"
        );
        let turn = holon_storage::turn::context_turn_by_id_on(tx, Some(&record.agent_id), turn_id)?;
        if let Some(turn) = turn.as_ref() {
            anyhow::ensure!(
                turn.terminal.is_none()
                    && turn
                        .trigger
                        .as_ref()
                        .and_then(|trigger| trigger.message_id.as_deref())
                        == Some(record.message_id.as_str()),
                "terminal settlement source or Turn is no longer unsettled"
            );
        }
        let protocol =
            execution_protocol_repository::context_execution_protocol_on(tx, &record.agent_id)?;
        let mut attempts = protocol
            .as_ref()
            .into_iter()
            .flat_map(|state| state.attempts.values())
            .filter(|attempt| {
                // Same-message replays keep the interrupted predecessor's
                // terminal attempt for this source in the protocol. It is
                // history, not competing work; only open attempts for this
                // source still compete with the settlement fence.
                attempt.turn_id.as_deref() == Some(turn_id)
                    || (attempt
                        .source_message_id
                        .as_deref()
                        .is_some_and(|source| source == record.message_id)
                        && attempt.state == ExecutionAttemptState::Open)
            });
        let attempt = attempts.next();
        anyhow::ensure!(
            attempts.next().is_none()
                && attempt.is_none_or(|attempt| {
                    attempt.state == ExecutionAttemptState::Open
                        && attempt.terminal_outcome_id.is_none()
                        && attempt.turn_id.as_deref().is_none_or(|id| id == turn_id)
                        && attempt.source_message_id.as_deref() == Some(record.message_id.as_str())
                }),
            "terminal settlement recovery requires no attempt or the exact open attempt"
        );
        if turn.is_none() {
            anyhow::ensure!(
                abort_retry.is_none()
                    && command_id.is_none()
                    && attempt.is_some_and(|attempt| attempt.turn_id.is_none()),
                "terminal settlement recovery requires the original Turn"
            );
            anyhow::ensure!(
                !Self::has_open_turn_for_message_tx(tx, &record.agent_id, &record.message_id)?,
                "terminal settlement source or Turn is no longer unsettled"
            );
        }
        if let Some(retry) = abort_retry {
            let turn = turn
                .as_ref()
                .context("terminal settlement recovery requires the original Turn")?;
            anyhow::ensure!(
                (attempt.is_none() || command_id.is_some())
                    && record.status == QueueEntryStatus::Aborted
                    && retry.agent_id == turn.agent_id
                    && retry.turn_id == turn.turn_id
                    && retry.run_id == turn.run_id
                    && retry.terminal.as_ref().is_some_and(|terminal| {
                        terminal.kind == crate::types::TurnTerminalKind::Aborted
                            && terminal.reason.as_deref() == Some("operator_aborted")
                    }),
                "terminal settlement requires the original operator abort"
            );
        }
        let abort_intent = if abort_retry.is_some()
            || crate::runtime_db::current_run_abort::input_aborted_tx(
                tx,
                &record.agent_id,
                &record.message_id,
            )? {
            anyhow::ensure!(
                abort_retry.is_some() || (command_id.is_some() && attempt.is_some()),
                "operator-aborted input fenced terminal settlement"
            );
            let turn = turn
                .as_ref()
                .context("terminal settlement recovery requires the original Turn")?;
            Some(crate::runtime_db::current_run_abort::exact_abort_intent_tx(
                tx,
                turn,
                &record.message_id,
                attempt.map(|attempt| attempt.attempt_id.as_str()),
            )?)
        } else {
            None
        };
        Ok(Self {
            queue,
            source: None,
            turn_id: turn_id.to_owned(),
            turn,
            attempt: attempt.cloned(),
            pending_command: command_id
                .map(|id| {
                    crate::runtime_db::evidence::committed_tool_tx(tx, &record.agent_id, id)
                        .map(Box::new)
                })
                .transpose()?,
            abort_intent,
        })
    }

    fn validate_tx(
        &self,
        tx: &Transaction<'_>,
        scope: &InputEvidenceScope,
        command: &QueueTransitionCommand,
    ) -> Result<()> {
        let record = match &command.mutation {
            QueueMutation::Upsert(record)
            | QueueMutation::CompareAndSet { record, .. }
            | QueueMutation::SettleWithProviderRecovery { record, .. } => record,
            _ => anyhow::bail!("terminal settlement fence requires the original queue mutation"),
        };
        let mut current = Self::read_tx(
            tx,
            record,
            &self.turn_id,
            self.abort_intent.as_ref().and(command.turn_record.as_ref()),
            self.pending_command
                .as_ref()
                .map(|pending| pending.id.as_str()),
        )?;
        if let Some(source) = &self.source {
            current
                .bind_source_tx(tx, scope, source.require_attachment)
                .context("terminal settlement original source no longer available")?;
        }
        anyhow::ensure!(
            command.operation == QueueOperation::Settle
                && command.turn_record.as_ref().is_some_and(|turn| {
                    turn.turn_id == self.turn_id && turn.terminal.is_some()
                })
                && *self == current,
            "terminal settlement fence changed before settlement"
        );
        Ok(())
    }
}

/// Every argument of the original queue transaction is frozen before its owner
/// ticket begins. No field is inferred from a callback or the current database.
#[derive(Debug, serde::Serialize)]
pub(crate) struct PreparedQueueTransition {
    pub command: QueueTransitionCommand,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_settlement_fence: Option<Box<TerminalSettlementFence>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    // Keep the per-message proof out of the shared transition enum's stack footprint.
    pub claim_source: Option<Box<crate::runtime_db::queue_source::PreparedQueueClaimSource>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supervised_invocation: Option<PreparedSupervisedInvocationAdmission>,
    pub execution_protocol: ExecutionProtocolTransition,
    pub wait_transition: Option<QueueWaitTransition>,
    pub task_expectation: Option<TaskExpectation>,
    pub completion: Option<CompletionTransition>,
    pub wait_registration: Option<WaitTransitionCommand>,
    pub terminal_tool_executions: Vec<ToolExecutionRecord>,
    pub extra_wait_conditions: Vec<WaitConditionRecord>,
    pub delivery: Option<AgentMessageDeliveryRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_wait_scope: Option<InputEvidenceScope>,
    pub timer_wake_claim: Option<TimerWakeClaim>,
    pub task_result_settlement:
        Option<crate::runtime_db::task_result_settlement::TaskResultActivationSettlement>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) stopped_provider_pause:
        Option<crate::runtime_db::provider_admission::FrozenStoppedProviderPause>,
}
impl PreparedQueueTransition {
    pub(crate) fn new(command: QueueTransitionCommand) -> Self {
        Self {
            command,
            terminal_settlement_fence: None,
            claim_source: None,
            supervised_invocation: None,
            execution_protocol: Default::default(),
            wait_transition: None,
            task_expectation: None,
            completion: None,
            wait_registration: None,
            terminal_tool_executions: Vec::new(),
            extra_wait_conditions: Vec::new(),
            delivery: None,
            message_wait_scope: None,
            timer_wake_claim: None,
            task_result_settlement: None,
            stopped_provider_pause: None,
        }
    }

    /// Freeze the original dispatch Stop address that won over a parked
    /// provider pause. The final queue transaction re-verifies it in the
    /// same transaction before the frozen ACK may commit.
    pub(crate) fn with_stopped_provider_pause(
        mut self,
        original: &crate::runtime_db::control_transition::ControlStoppedRun<'_>,
        pause: &crate::runtime_db::provider_admission::ProviderDispatchPause,
    ) -> Result<Self> {
        anyhow::ensure!(
            self.stopped_provider_pause.is_none(),
            "prepared queue transition already froze a stopped provider pause"
        );
        self.stopped_provider_pause = Some(
            crate::runtime_db::provider_admission::FrozenStoppedProviderPause::freeze(
                original, pause,
            )?,
        );
        Ok(self)
    }

    fn is_stopped_provider_pause_ack(&self) -> bool {
        self.stopped_provider_pause
            .as_ref()
            .is_some_and(|frozen| frozen.is_original_ack_shape(self))
    }
}

/// Both owners are reserved before this original cross-agent admission begins.
#[derive(Debug, serde::Serialize)]
pub(crate) struct PreparedSupervisedInvocationAdmission {
    pub parent_scope: InputEvidenceScope,
    pub parent_task: TaskRecord,
    pub child_incarnation: u64,
}

/// A borrowed view can only be minted from the frozen original Task bundle.
/// It is not a new mutation command and owns no second command body.
pub(crate) struct OriginalTaskCleanupView<'a> {
    descriptor: &'a PreparedInputMutation,
    task: &'a crate::types::TaskRecord,
    result: &'a crate::runtime_db::task_result_settlement::TaskResultSettlementRecord,
    message: &'a crate::types::MessageEnvelope,
}
impl OriginalTaskCleanupView<'_> {
    pub(crate) fn descriptor(&self) -> &PreparedInputMutation {
        self.descriptor
    }
    pub(crate) fn task(&self) -> &crate::types::TaskRecord {
        self.task
    }
    pub(crate) fn result(
        &self,
    ) -> &crate::runtime_db::task_result_settlement::TaskResultSettlementRecord {
        self.result
    }
    pub(crate) fn message(&self) -> &crate::types::MessageEnvelope {
        self.message
    }
}

/// The child is a business write member, not a read-only group expansion.
#[derive(Debug, serde::Serialize)]
pub(crate) struct PreparedTaskTransition {
    pub command: TaskTransitionCommand,
    pub execution_protocol: ExecutionProtocolTransition,
    pub synchronize_execution_protocol: bool,
    child: Option<PreparedTaskChildDeletion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stop_intent: Option<crate::runtime_db::task_stop::PreparedTaskStop>,
    #[serde(skip_serializing_if = "Option::is_none")]
    original_command_terminal: Option<command_terminal::PreparedOriginalCommandTerminal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    original_child_terminal: Option<child_terminal::PreparedOriginalChildTerminal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    original_child_binding: Option<child_binding::PreparedOriginalChildMonitorBinding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    original_child_running: Option<child_running::PreparedOriginalChildRunning>,
    #[serde(skip_serializing_if = "Option::is_none")]
    original_command_creation: Option<
        std::sync::Arc<crate::runtime_db::command_task_creation::OriginalCommandTaskCreation>,
    >,
}
#[derive(Debug, serde::Serialize)]
struct PreparedTaskChildDeletion {
    scope: InputEvidenceScope,
    expected_identity: crate::types::AgentIdentityRecord,
    deletion_id: String,
}
impl PreparedTaskTransition {
    pub(crate) fn new(
        command: TaskTransitionCommand,
        execution_protocol: ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
        expected_child: Option<crate::types::AgentIdentityRecord>,
        deletion_id: Option<String>,
    ) -> Result<Self> {
        let child = match (&command.agent_deletion, expected_child, deletion_id) {
            (None, None, None) => None,
            (Some(request), Some(identity), Some(deletion_id)) => {
                anyhow::ensure!(
                    identity.agent_id == request.agent_id
                        && identity.agent_id != command.agent_id
                        && identity.incarnation > 0
                        && matches!(
                            identity.status,
                            crate::types::AgentRegistryStatus::Active
                                | crate::types::AgentRegistryStatus::Deleting
                        )
                        && !deletion_id.trim().is_empty(),
                    "Task child deletion differs from original identity"
                );
                Some(PreparedTaskChildDeletion {
                    scope: InputEvidenceScope {
                        agent_id: identity.agent_id.clone(),
                        identity_incarnation: identity.incarnation,
                    },
                    expected_identity: identity,
                    deletion_id,
                })
            }
            _ => anyhow::bail!("Task deletion requires complete original child facts"),
        };
        Ok(Self {
            command,
            execution_protocol,
            synchronize_execution_protocol,
            child,
            stop_intent: None,
            original_command_terminal: None,
            original_child_terminal: None,
            original_child_binding: None,
            original_child_running: None,
            original_command_creation: None,
        })
    }

    pub(crate) fn with_original_command_creation(
        mut self,
        creation: std::sync::Arc<
            crate::runtime_db::command_task_creation::OriginalCommandTaskCreation,
        >,
    ) -> Result<Self> {
        anyhow::ensure!(
            serde_json::to_value(&self.command.task)? == serde_json::to_value(creation.task())?
                && self.command.agent_id == creation.scope().agent_id
                && self.command.expected_owner_incarnation == creation.scope().identity_incarnation
                && self.child.is_none()
                && self.stop_intent.is_none()
                && self.original_command_terminal.is_none()
                && self.original_child_terminal.is_none()
                && self.original_child_binding.is_none()
                && self.original_child_running.is_none()
                && self.command.task_result_settlement.is_none()
                && self.command.queue_entry.is_none()
                && self.command.message_evidence.is_empty(),
            "Command creation differs from original creator or combines terminal authority"
        );
        self.original_command_creation = Some(creation);
        Ok(self)
    }
}

#[derive(Debug, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum InputTransitionCommand {
    Audit {
        agent_id: String,
        events: Vec<AuditEvent>,
        #[serde(skip)]
        fault: Option<TransitionFaultPoint>,
    },
    Posture {
        command: AgentPostureTransitionCommand,
        started_turn: Option<TurnRecord>,
        #[serde(skip_serializing_if = "Option::is_none")]
        abort_intent: Option<super::super::current_run_abort::CurrentRunAbortIntent>,
    },
    Queue(PreparedQueueTransition),
    QueueHeadNoProgress {
        command: QueueHeadNoProgressCommand,
        prepared_at: chrono::DateTime<Utc>,
        audit_event_id: String,
    },
    Terminal(TurnTerminalTransitionCommand),
    Task(PreparedTaskTransition),
    TaskResult(PreparedTaskResultTransition),
    LiveInputAttachment(LiveInputAttachmentCommand),
    LiveInputRecovery(LiveInputRecoveryCommand),
    ContextBudgetStopRecovery {
        agent_id: String,
        protocol: ExecutionProtocolTransition,
        audit_events: Vec<AuditEvent>,
    },
    ProviderResultHandoff(ProviderResultHandoffCommand),
    TaskStatusMetadata(task_status_metadata::PreparedTaskStatusMetadataCommand),
    Timer(PreparedTimerTransition),
    ExternalTrigger(PreparedExternalTriggerTransition),
    TaskStopProgress(task_stop_phase::PreparedTaskStopProgressCommand),
    TaskStopContinuation(task_stop_result::PreparedTaskStopResultCommand),
    Work {
        command: WorkItemTransitionCommand,
        execution_protocol: ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
    },
    Focus {
        command: WorkItemFocusTransitionCommand,
        execution_protocol: ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
        completion_tool_execution: Option<ToolExecutionRecord>,
    },
    Wait {
        command: WaitTransitionCommand,
        execution_protocol: ExecutionProtocolTransition,
        task_expectation: Option<TaskExpectation>,
    },
}
impl InputTransitionCommand {
    fn write_context(&self) -> RuntimeDbWriteContext {
        let operation = match self {
            Self::Audit { .. } => "runtime_db.prepared_input.audit",
            Self::Posture { .. } => "runtime_db.prepared_input.posture",
            Self::Queue(queue) => match queue.command.operation {
                QueueOperation::Admit => "runtime_db.prepared_input.queue_admit",
                QueueOperation::Discard => "runtime_db.prepared_input.queue_discard",
                QueueOperation::Claim => "runtime_db.prepared_input.queue_claim",
                QueueOperation::Interject => "runtime_db.prepared_input.queue_interject",
                QueueOperation::Requeue => "runtime_db.prepared_input.queue_requeue",
                QueueOperation::Settle => "runtime_db.prepared_input.queue_settle",
                QueueOperation::RepairDrop => "runtime_db.prepared_input.queue_repair_drop",
            },
            Self::QueueHeadNoProgress { .. } => "runtime_db.prepared_input.queue_head_no_progress",
            Self::Terminal(_) => "runtime_db.prepared_input.terminal",
            Self::Task(_) => "runtime_db.prepared_input.task",
            Self::TaskResult(command) => command.operation.write_operation(),
            Self::LiveInputAttachment(_) => "runtime_db.prepared_input.live_input_attachment",
            Self::LiveInputRecovery(_) => "runtime_db.prepared_input.live_input_recovery",
            Self::ContextBudgetStopRecovery { .. } => {
                "runtime_db.prepared_input.context_budget_stop_recovery"
            }
            Self::ProviderResultHandoff(_) => "runtime_db.prepared_input.provider_result_handoff",
            Self::TaskStatusMetadata(_) => "runtime_db.prepared_input.task_status_metadata",
            Self::Timer(_) => "runtime_db.prepared_input.timer",
            Self::ExternalTrigger(_) => "runtime_db.prepared_input.external_trigger",
            Self::TaskStopProgress(_) => "runtime_db.prepared_input.task_stop_progress",
            Self::TaskStopContinuation(_) => "runtime_db.prepared_input.task_stop_continuation",
            Self::Work { .. } => "runtime_db.prepared_input.work",
            Self::Focus { .. } => "runtime_db.prepared_input.focus",
            Self::Wait { .. } => "runtime_db.prepared_input.wait",
        };
        // These commands may write several tables in one transaction.
        let mut context = RuntimeDbWriteContext::sync(operation, "unknown");
        let detail = match self {
            Self::Audit { events, .. } => {
                let kinds: Vec<&str> = events
                    .iter()
                    .map(|event| event.kind.as_str())
                    .take(3)
                    .collect();
                (!kinds.is_empty()).then(|| kinds.join(","))
            }
            Self::Posture { command, .. } => {
                let kinds: Vec<&str> = command
                    .audit_events
                    .iter()
                    .map(|event| event.kind.as_str())
                    .filter(|kind| *kind != "agent_state_mutated")
                    .take(3)
                    .collect();
                (!kinds.is_empty()).then(|| kinds.join(","))
            }
            _ => None,
        };
        if let Some(detail) = detail {
            context = context.with_detail(detail);
        }
        context
    }

    fn family(&self) -> InputMutationFamily {
        match self {
            Self::Audit { .. } => InputMutationFamily::Audit,
            Self::Posture { .. } => InputMutationFamily::AgentPosture,
            Self::Queue(_) => InputMutationFamily::Queue,
            Self::QueueHeadNoProgress { .. } => InputMutationFamily::QueueHeadNoProgress,
            Self::Terminal(_) => InputMutationFamily::Terminal,
            Self::Task(_) => InputMutationFamily::Task,
            Self::TaskResult(_) => InputMutationFamily::TaskResult,
            Self::LiveInputAttachment(_) => InputMutationFamily::LiveInputAttachment,
            Self::LiveInputRecovery(_) => InputMutationFamily::LiveInputRecovery,
            Self::ContextBudgetStopRecovery { .. } => {
                InputMutationFamily::ContextBudgetStopRecovery
            }
            Self::ProviderResultHandoff(_) => InputMutationFamily::ProviderResultHandoff,
            Self::Timer(_) => InputMutationFamily::Timer,
            Self::TaskStopProgress(_)
            | Self::TaskStopContinuation(_)
            | Self::TaskStatusMetadata(_) => InputMutationFamily::Task,
            Self::ExternalTrigger(_) => InputMutationFamily::ExternalTrigger,
            Self::Work { .. } => InputMutationFamily::WorkItem,
            Self::Focus { .. } => InputMutationFamily::Focus,
            Self::Wait { .. } => InputMutationFamily::Wait,
        }
    }
    fn agent_id(&self) -> &str {
        match self {
            Self::Audit { agent_id, .. } => agent_id,
            Self::Posture { command, .. } => &command.agent_id,
            Self::Queue(command) => &command.command.agent_id,
            Self::QueueHeadNoProgress { command, .. } => &command.agent_id,
            Self::Terminal(command) => &command.agent_id,
            Self::Task(task) => &task.command.agent_id,
            Self::TaskResult(command) => command.agent_id(),
            Self::LiveInputAttachment(command) => &command.expected_attempt.agent_id,
            Self::LiveInputRecovery(command) => &command.expected_attempt.agent_id,
            Self::ContextBudgetStopRecovery { agent_id, .. } => agent_id,
            Self::ProviderResultHandoff(command) => &command.expected_attempt.agent_id,
            Self::TaskStatusMetadata(command) => &command.scope().agent_id,
            Self::Timer(command) => command.agent_id(),
            Self::ExternalTrigger(command) => command.agent_id(),
            Self::TaskStopProgress(command) => &command.scope().agent_id,
            Self::TaskStopContinuation(command) => &command.scope().agent_id,
            Self::Work { command, .. } => &command.agent_id,
            Self::Focus { command, .. } => &command.agent_id,
            Self::Wait { command, .. } => &command.agent_id,
        }
    }
}

#[derive(Debug)]
struct PreparedTaskBaseline {
    resident: std::sync::Arc<crate::runtime::resident_task::ResidentTaskDomain>,
    coverage_json: String,
    unpublished: bool,
}

impl PreparedTaskBaseline {
    fn new(
        resident: std::sync::Arc<crate::runtime::resident_task::ResidentTaskDomain>,
    ) -> Result<Self> {
        Ok(Self {
            coverage_json: serde_json::to_string(resident.coverage())?,
            resident,
            unpublished: false,
        })
    }
}

/// Identity of the live turn that issued a Work command.
///
/// The lane records *who issued* the command (the agent's live turn), not that
/// an attempt payload authorizes it: `ExecutionAttempt.turn_id` and
/// `source_message_id` are preallocated or replay hints. `Turn` therefore names
/// a turn and is validated against the live execution binding, while `Idle`
/// means the issuer had no live turn at all (control plane or idle agent).
#[derive(Debug, Clone)]
pub enum WorkCommandLane {
    Idle,
    Turn { turn_id: String, message_id: String },
}

impl WorkCommandLane {
    pub(crate) fn from_tool_context(context: &crate::tool::spec::ToolExecutionContext) -> Self {
        match (&context.turn_id, &context.message_id) {
            (Some(turn_id), Some(message_id)) => Self::Turn {
                turn_id: turn_id.clone(),
                message_id: message_id.clone(),
            },
            _ => Self::Idle,
        }
    }

    /// Lane of the turn that carries this execution binding.
    pub(crate) fn for_binding(binding: &crate::types::WorkItemExecutionBinding) -> Self {
        Self::Turn {
            turn_id: binding.turn_id.clone(),
            message_id: binding.source_message_id.clone(),
        }
    }

    fn validate(&self, tx: &Transaction<'_>, agent_id: &str) -> Result<()> {
        let (valid, kind, message) = match self {
            Self::Idle => (
                !crate::runtime_db::work_item_source_revision_repair::agent_has_open_attempt(
                    tx, agent_id,
                )?,
                "work_item_execution_active",
                "work command requires the agent execution lane to be idle",
            ),
            Self::Turn {
                turn_id,
                message_id,
            } => (
                {
                    let state = agent_state_tx(tx, agent_id)?;
                    let current_turn_matches = state
                        .as_ref()
                        .and_then(|state| state.current_turn_id.as_deref())
                        == Some(turn_id.as_str());
                    let binding_matches = state.as_ref().is_some_and(|state| {
                        state
                            .current_execution_binding
                            .as_ref()
                            .is_some_and(|binding| {
                                binding.turn_id == *turn_id
                                    && binding.source_message_id == *message_id
                            })
                    });
                    // The attempt payload hint is diagnostic only: a live turn
                    // owns its lane even when the attempt was admitted before the
                    // turn identity existed or as a recovery successor. A command
                    // issued for an ended turn stays stale because terminal
                    // settlement replaces both the turn id and the binding.
                    current_turn_matches
                        && binding_matches
                        && crate::runtime_db::work_item_source_revision_repair::agent_has_open_attempt(
                            tx, agent_id,
                        )?
                },
                "work_item_execution_binding_stale",
                "work command no longer belongs to the agent's active turn",
            ),
        };
        if !valid {
            return Err(crate::runtime_error::RuntimeError::new(
                crate::runtime_error::RuntimeErrorDomain::Conflict,
                kind,
                message,
            )
            .with_safe_context("agent_id", agent_id)
            .into());
        }
        Ok(())
    }
}

const RECEIPTLESS_COMMAND_DIGEST: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

pub(crate) const BOOTSTRAP_INACTIVE_QUEUE_EXECUTION_BINDING_CONFLICT_RECORD_TYPE: &str =
    "bootstrap_inactive_queue_execution_binding";

/// Expected original execution binding captured from the interrupted state
/// during preparation for the bootstrap inactive-queue memory branch.
/// Transient in-memory commit guard only: never persisted and never alters the
/// canonical command digest or receipt protocol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct InactiveQueueExecutionBinding {
    pub(crate) scope: InputEvidenceScope,
    pub(crate) turn_index: u64,
    pub(crate) turn_id: String,
    pub(crate) source_message_id: String,
    pub(crate) activation_id: String,
}

/// Deliberately not Clone: the owned command is not copied into its receipt or
/// witness. The witness retains only descriptor + original-attempt completion.
#[derive(Debug)]
pub(crate) struct PreparedInputTransition {
    descriptor: PreparedInputMutation,
    primary_scope: InputEvidenceScope,
    command: Box<InputTransitionCommand>,
    persists_receipt: bool,
    memory: Option<crate::runtime_db::dispatch_memory::DispatchMemoryIntent>,
    ended_memory: Option<crate::runtime::ended_dispatch::EndedDispatchAuthorization>,
    original_dispatch_claim: Option<crate::runtime::started_dispatch::OriginalDispatchClaim>,
    auto_base_descriptor: Option<PreparedInputMutation>,
    task_bases: Vec<PreparedTaskBaseline>,
    work_command_lane: Option<WorkCommandLane>,
    inactive_queue_execution_binding: Option<InactiveQueueExecutionBinding>,
    priority: crate::runtime_db::write_queue::RuntimeDbWritePriority,
}
impl PreparedInputTransition {
    pub(crate) fn with_control_priority(mut self) -> Self {
        self.priority = crate::runtime_db::write_queue::RuntimeDbWritePriority::ControlInteractive;
        self
    }

    pub(crate) fn with_work_command_lane(mut self, lane: Option<WorkCommandLane>) -> Self {
        self.work_command_lane = lane;
        self
    }

    pub(crate) fn with_inactive_queue_execution_binding(
        mut self,
        expected: InactiveQueueExecutionBinding,
    ) -> Self {
        self.inactive_queue_execution_binding = Some(expected);
        self
    }

    #[cfg(test)]
    pub(crate) fn has_inactive_queue_execution_binding(&self) -> bool {
        self.inactive_queue_execution_binding.is_some()
    }
    /// Only the original typed Queue ACK can carry this read-only observation.
    pub(crate) fn stopped_provider_pause_ack(&self) -> Option<StoppedProviderPauseAck<'_>> {
        match self.command.as_ref() {
            InputTransitionCommand::Queue(queue) => StoppedProviderPauseAck::from_queue(queue),
            _ => None,
        }
    }

    pub(crate) fn with_stopped_provider_pause_memory(
        mut self,
        memory: crate::runtime_db::provider_admission::StoppedProviderPauseMemory,
    ) -> Result<Self> {
        anyhow::ensure!(
            self.memory.is_none() && self.ended_memory.is_none(),
            "stopped ACK cannot carry an ordinary memory command"
        );
        let InputTransitionCommand::Queue(queue) = self.command.as_mut() else {
            anyhow::bail!("stopped memory observation requires its original typed Queue ACK");
        };
        anyhow::ensure!(
            queue.is_stopped_provider_pause_ack(),
            "stopped memory observation requires its original typed Queue ACK"
        );
        queue
            .stopped_provider_pause
            .as_mut()
            .expect("typed ACK")
            .with_memory(memory)?;
        self.descriptor = PreparedInputMutation::new(
            self.descriptor.family(),
            self.descriptor.command_nonce().to_owned(),
            self.descriptor.scopes().to_vec(),
            canonical_command_digest(self.command.as_ref())?,
            self.descriptor.prepared_at(),
        )?;
        self.persists_receipt = true;
        Ok(self)
    }

    /// One original scheduler recovery transaction, with its own replay receipt.
    pub(crate) fn context_budget_stop_recovery(
        scope: InputEvidenceScope,
        command_nonce: String,
        prepared_at: chrono::DateTime<Utc>,
        command: crate::domain::execution_protocol::RecheckContextBudgetStop,
        audit_events: Vec<AuditEvent>,
    ) -> Result<Self> {
        anyhow::ensure!(
            !command.command_id.is_empty()
                && !command.work_item_id.is_empty()
                && audit_events.iter().all(|event| !event.id.is_empty()),
            "context budget recovery has an empty original address"
        );
        let agent_id = scope.agent_id.clone();
        Self::prepare(
            scope,
            command_nonce,
            prepared_at,
            InputTransitionCommand::ContextBudgetStopRecovery {
                agent_id,
                protocol: ExecutionProtocolTransition {
                    commands: vec![
                        crate::domain::execution_protocol::ExecutionProtocolCommand::RecheckContextBudgetStop(Box::new(command)),
                    ],
                    ..Default::default()
                },
                audit_events,
            },
        )
    }

    /// A separate original transaction, never a synthetic State mutation.
    pub(crate) fn audit(
        scope: InputEvidenceScope,
        command_nonce: String,
        prepared_at: chrono::DateTime<Utc>,
        event: AuditEvent,
        fault: Option<TransitionFaultPoint>,
    ) -> Result<Self> {
        Self::audit_many(scope, command_nonce, prepared_at, vec![event], fault)
    }

    /// Preserve the original atomic append-many boundary and item order.
    pub(crate) fn audit_many(
        scope: InputEvidenceScope,
        command_nonce: String,
        prepared_at: chrono::DateTime<Utc>,
        events: Vec<AuditEvent>,
        fault: Option<TransitionFaultPoint>,
    ) -> Result<Self> {
        let persists_receipt = events
            .iter()
            .any(|event| event.id.starts_with("audit:operator-provider-entry:"));
        let agent_id = scope.agent_id.clone();
        Self::prepare_with_receipt_policy(
            scope,
            command_nonce,
            prepared_at,
            InputTransitionCommand::Audit {
                agent_id,
                events,
                fault,
            },
            persists_receipt,
        )
    }

    pub(crate) fn original_task_cleanup(&self) -> Result<OriginalTaskCleanupView<'_>> {
        let InputTransitionCommand::Task(task) = self.command.as_ref() else {
            anyhow::bail!("original Task cleanup requires a Task command");
        };
        let result = task
            .command
            .task_result_settlement
            .as_ref()
            .context("original Task cleanup has no pending result")?;
        let mut messages = task
            .command
            .message_evidence
            .iter()
            .filter(|message| message.id == result.message_id);
        let message = messages
            .next()
            .context("original Task cleanup result Message missing")?;
        anyhow::ensure!(
            messages.next().is_none(),
            "ambiguous original Task result Message"
        );
        Ok(OriginalTaskCleanupView {
            descriptor: &self.descriptor,
            task: &task.command.task,
            result,
            message,
        })
    }

    pub(crate) fn plain_posture(
        scope: InputEvidenceScope,
        command_nonce: String,
        prepared_at: chrono::DateTime<Utc>,
        command: AgentPostureTransitionCommand,
    ) -> Result<Self> {
        anyhow::ensure!(
            command.agent_id == command.agent_state.record.id,
            "agent posture transition identity mismatch"
        );
        Self::prepare_with_receipt_policy(
            scope,
            command_nonce,
            prepared_at,
            InputTransitionCommand::Posture {
                command,
                started_turn: None,
                abort_intent: None,
            },
            false,
        )
    }

    pub(crate) fn posture(
        scope: InputEvidenceScope,
        command_nonce: String,
        prepared_at: chrono::DateTime<Utc>,
        command: AgentPostureTransitionCommand,
        started_turn: Option<TurnRecord>,
    ) -> Result<Self> {
        anyhow::ensure!(
            command.agent_id == command.agent_state.record.id,
            "agent posture transition identity mismatch"
        );
        if let Some(turn) = started_turn.as_ref() {
            anyhow::ensure!(
                turn.agent_id == command.agent_id
                    && Some(&turn.turn_id) == command.agent_state.record.current_turn_id.as_ref()
                    && turn.turn_index == command.agent_state.record.turn_index
                    && turn.terminal.is_none(),
                "started Turn and posture differ"
            );
        }
        Self::prepare(
            scope,
            command_nonce,
            prepared_at,
            InputTransitionCommand::Posture {
                command,
                started_turn,
                abort_intent: None,
            },
        )
    }
    pub(crate) fn current_run_abort(
        scope: InputEvidenceScope,
        command_nonce: String,
        prepared_at: chrono::DateTime<Utc>,
        command: AgentPostureTransitionCommand,
        intent: super::super::current_run_abort::CurrentRunAbortIntent,
    ) -> Result<Self> {
        anyhow::ensure!(
            intent.agent_id == command.agent_id
                && command.expected_incarnation == Some(intent.identity_incarnation)
                && scope.identity_incarnation == intent.identity_incarnation,
            "current-run abort scope differs"
        );
        Self::prepare(
            scope,
            command_nonce,
            prepared_at,
            InputTransitionCommand::Posture {
                command,
                started_turn: None,
                abort_intent: Some(intent),
            },
        )
    }
    pub(crate) fn queue(
        scope: InputEvidenceScope,
        command_nonce: String,
        prepared_at: chrono::DateTime<Utc>,
        command: PreparedQueueTransition,
    ) -> Result<Self> {
        Self::prepare(
            scope,
            command_nonce,
            prepared_at,
            InputTransitionCommand::Queue(command),
        )
    }
    /// One bounded defer/quarantine attempt. Its clock and event identity are
    /// frozen before SQL; replay returns its original optional disposition.
    pub(crate) fn queue_head_no_progress(
        scope: InputEvidenceScope,
        command_nonce: String,
        prepared_at: chrono::DateTime<Utc>,
        command: QueueHeadNoProgressCommand,
    ) -> Result<Self> {
        let audit_event_id = format!("queue-progress:{command_nonce}");
        Self::prepare(
            scope,
            command_nonce,
            prepared_at,
            InputTransitionCommand::QueueHeadNoProgress {
                command,
                prepared_at,
                audit_event_id,
            },
        )
    }
    pub(crate) fn terminal(
        scope: InputEvidenceScope,
        command_nonce: String,
        prepared_at: chrono::DateTime<Utc>,
        command: TurnTerminalTransitionCommand,
    ) -> Result<Self> {
        Self::prepare(
            scope,
            command_nonce,
            prepared_at,
            InputTransitionCommand::Terminal(command),
        )
    }
    pub(crate) fn work(
        scope: InputEvidenceScope,
        command_nonce: String,
        prepared_at: chrono::DateTime<Utc>,
        command: WorkItemTransitionCommand,
        execution_protocol: ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
    ) -> Result<Self> {
        Self::prepare(
            scope,
            command_nonce,
            prepared_at,
            InputTransitionCommand::Work {
                command,
                execution_protocol,
                synchronize_execution_protocol,
            },
        )
    }
    pub(crate) fn focus(
        scope: InputEvidenceScope,
        command_nonce: String,
        prepared_at: chrono::DateTime<Utc>,
        command: WorkItemFocusTransitionCommand,
        execution_protocol: ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
        completion_tool_execution: Option<ToolExecutionRecord>,
    ) -> Result<Self> {
        Self::prepare(
            scope,
            command_nonce,
            prepared_at,
            InputTransitionCommand::Focus {
                command,
                execution_protocol,
                synchronize_execution_protocol,
                completion_tool_execution,
            },
        )
    }
    pub(crate) fn wait(
        scope: InputEvidenceScope,
        command_nonce: String,
        prepared_at: chrono::DateTime<Utc>,
        command: WaitTransitionCommand,
        execution_protocol: ExecutionProtocolTransition,
        task_expectation: Option<TaskExpectation>,
    ) -> Result<Self> {
        Self::prepare(
            scope,
            command_nonce,
            prepared_at,
            InputTransitionCommand::Wait {
                command,
                execution_protocol,
                task_expectation,
            },
        )
    }
    pub(crate) fn task(
        scope: InputEvidenceScope,
        command_nonce: String,
        prepared_at: chrono::DateTime<Utc>,
        command: PreparedTaskTransition,
    ) -> Result<Self> {
        let child_scope = command
            .child
            .as_ref()
            .map(|child| child.scope.clone())
            .or_else(|| {
                command
                    .stop_intent
                    .as_ref()
                    .and_then(|intent| intent.child.as_ref())
                    .map(|child| child.scope.clone())
            });
        let mut prepared = Self::prepare(
            scope.clone(),
            command_nonce,
            prepared_at,
            InputTransitionCommand::Task(command),
        )?;
        if let Some(child_scope) = child_scope {
            prepared = prepared.with_scope_group(vec![scope, child_scope])?;
        }
        prepared.validate_primary_namespace()?;
        Ok(prepared)
    }
    pub(crate) fn task_result(
        scope: InputEvidenceScope,
        command_nonce: String,
        prepared_at: chrono::DateTime<Utc>,
        command: PreparedTaskResultTransition,
    ) -> Result<Self> {
        command.validate()?;
        Self::prepare(
            scope,
            command_nonce,
            prepared_at,
            InputTransitionCommand::TaskResult(command),
        )
    }
    pub(crate) fn timer(
        scope: InputEvidenceScope,
        nonce: String,
        at: chrono::DateTime<Utc>,
        command: PreparedTimerTransition,
    ) -> Result<Self> {
        command.validate(&scope)?;
        Self::prepare(scope, nonce, at, InputTransitionCommand::Timer(command))
    }
    pub(crate) fn initial_task_stop_intent(
        &self,
    ) -> Option<&crate::runtime_db::task_stop::PreparedTaskStop> {
        match self.command.as_ref() {
            InputTransitionCommand::Task(task) => task.stop_intent.as_ref(),
            _ => None,
        }
    }
    pub(crate) fn task_stop_phase_scope(&self) -> Option<&InputEvidenceScope> {
        match self.command.as_ref() {
            InputTransitionCommand::TaskStopProgress(command) => Some(command.scope()),
            InputTransitionCommand::TaskStopContinuation(command) => Some(command.scope()),
            _ => None,
        }
    }
    pub(crate) fn is_task_stop_phase(&self) -> bool {
        matches!(
            self.command.as_ref(),
            InputTransitionCommand::TaskStopProgress(_)
                | InputTransitionCommand::TaskStopContinuation(_)
        )
    }
    pub(crate) fn task_deletion_scope(&self) -> Option<&InputEvidenceScope> {
        match self.command.as_ref() {
            InputTransitionCommand::Task(task) => task.child.as_ref().map(|child| &child.scope),
            _ => None,
        }
    }
    fn task_stop_child_scope(&self) -> Option<&InputEvidenceScope> {
        match self.command.as_ref() {
            InputTransitionCommand::Task(task) => task
                .stop_intent
                .as_ref()
                .and_then(|intent| intent.child.as_ref())
                .map(|child| &child.scope),
            _ => None,
        }
    }
    /// The supervised parent writes its own Task in this original admission.
    pub(crate) fn supervised_parent_scope(&self) -> Option<&InputEvidenceScope> {
        match self.command.as_ref() {
            InputTransitionCommand::Queue(queue) => queue
                .supervised_invocation
                .as_ref()
                .map(|admission| &admission.parent_scope),
            _ => None,
        }
    }
    fn message_wait_scope(&self) -> Option<&InputEvidenceScope> {
        match self.command.as_ref() {
            InputTransitionCommand::Queue(queue) => queue.message_wait_scope.as_ref(),
            _ => None,
        }
    }
    fn prepare(
        scope: InputEvidenceScope,
        command_nonce: String,
        prepared_at: chrono::DateTime<Utc>,
        command: InputTransitionCommand,
    ) -> Result<Self> {
        Self::prepare_with_receipt_policy(scope, command_nonce, prepared_at, command, true)
    }

    fn prepare_with_receipt_policy(
        scope: InputEvidenceScope,
        command_nonce: String,
        prepared_at: chrono::DateTime<Utc>,
        command: InputTransitionCommand,
        persists_receipt: bool,
    ) -> Result<Self> {
        anyhow::ensure!(
            scope.agent_id == command.agent_id(),
            "prepared transition differs from its original scope"
        );
        let digest = if persists_receipt {
            canonical_command_digest(&command)?
        } else {
            RECEIPTLESS_COMMAND_DIGEST.to_owned()
        };
        let descriptor = PreparedInputMutation::new(
            command.family(),
            command_nonce,
            vec![scope.clone()],
            digest,
            prepared_at,
        )?;
        Ok(Self {
            descriptor,
            primary_scope: scope,
            command: Box::new(command),
            persists_receipt,
            memory: None,
            ended_memory: None,
            original_dispatch_claim: None,
            auto_base_descriptor: None,
            task_bases: Vec::new(),
            work_command_lane: None,
            inactive_queue_execution_binding: None,
            priority: crate::runtime_db::write_queue::RuntimeDbWritePriority::Normal,
        })
    }
    pub(crate) fn with_original_dispatch_claim(
        mut self,
        claim: crate::runtime::started_dispatch::OriginalDispatchClaim,
    ) -> Result<Self> {
        anyhow::ensure!(
            matches!(
                self.command.as_ref(),
                InputTransitionCommand::Posture {
                    started_turn: Some(_),
                    ..
                }
            ) && matches!(
                self.memory.as_ref(),
                Some(crate::runtime_db::dispatch_memory::DispatchMemoryIntent::Started { .. })
            ),
            "original claim requires an actual StartedTurn memory command"
        );
        self.original_dispatch_claim = Some(claim);
        Ok(self)
    }
    pub(crate) fn descriptor(&self) -> &PreparedInputMutation {
        &self.descriptor
    }

    pub(crate) fn persists_receipt(&self) -> bool {
        self.persists_receipt
    }

    pub(crate) fn recovery_attempt(
        &self,
    ) -> crate::runtime_db::input_mutation_receipts::OriginalInputMutationAttempt {
        use crate::runtime_db::input_mutation_receipts::{
            OriginalInputMutationAttempt, ReceiptlessRecoveryProbe,
        };
        if self.persists_receipt {
            return OriginalInputMutationAttempt::new(self.descriptor.clone());
        }
        match self.command.as_ref() {
            InputTransitionCommand::Audit { events, .. } => {
                OriginalInputMutationAttempt::new_receiptless(
                    self.descriptor.clone(),
                    ReceiptlessRecoveryProbe::Audit {
                        primary_scope: self.primary_scope.clone(),
                        event_ids: events.iter().map(|event| event.id.clone()).collect(),
                    },
                )
            }
            InputTransitionCommand::Posture { command, .. } => {
                OriginalInputMutationAttempt::new_receiptless(
                    self.descriptor.clone(),
                    ReceiptlessRecoveryProbe::PlainPosture {
                        primary_scope: self.primary_scope.clone(),
                        expected_before: command.agent_state.expected.clone(),
                        target_state: command.agent_state.record.clone(),
                        audit_event_ids: command
                            .audit_events
                            .iter()
                            .map(|event| event.id.clone())
                            .collect(),
                    },
                )
            }
            _ => OriginalInputMutationAttempt::new(self.descriptor.clone()),
        }
    }

    pub(crate) fn is_task_result_defer(&self) -> bool {
        matches!(
            self.command.as_ref(),
            InputTransitionCommand::TaskResult(PreparedTaskResultTransition {
                operation: TaskResultOperation::Defer { .. },
                ..
            })
        )
    }

    #[cfg(test)]
    pub(crate) fn with_task_bases(
        mut self,
        tasks: Vec<std::sync::Arc<crate::runtime::resident_task::ResidentTaskDomain>>,
        _ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
    ) -> Result<Self> {
        self.task_bases = tasks
            .into_iter()
            .map(PreparedTaskBaseline::new)
            .collect::<Result<_>>()?;
        Ok(self)
    }

    fn task_base(&self, scope: &InputEvidenceScope) -> Option<&PreparedTaskBaseline> {
        self.task_bases
            .iter()
            .find(|tasks| tasks.resident.scope() == scope)
    }

    pub(crate) fn dispatch_memory_candidate(&self) -> bool {
        if self.memory.is_some() {
            return false;
        }
        match self.command.as_ref() {
            InputTransitionCommand::Work { .. }
            | InputTransitionCommand::Focus { .. }
            | InputTransitionCommand::Wait { .. }
            | InputTransitionCommand::Terminal(_)
            | InputTransitionCommand::TaskStopContinuation(_) => true,
            // Stop's first ACK has no Work/Wait/State/Result footprint. Its later
            // terminal Result command follows the ordinary memory path.
            InputTransitionCommand::Task(task) => {
                task.stop_intent.is_none()
                    && task
                        .original_command_terminal
                        .as_ref()
                        .is_none_or(|original| !original.intent.no_op)
                    && task
                        .original_child_terminal
                        .as_ref()
                        .is_none_or(|original| !original.intent.no_op)
            }
            InputTransitionCommand::Timer(timer) => timer.new_wake().is_some(),
            InputTransitionCommand::Queue(queue) => {
                !queue.is_stopped_provider_pause_ack()
                    && (queue.command.operation == QueueOperation::Settle
                        || queue.wait_transition.is_some()
                        || queue.wait_registration.is_some()
                        || queue.completion.is_some()
                        || !queue.extra_wait_conditions.is_empty())
            }
            _ => false,
        }
    }
    pub(crate) fn actual_memory_terminal_turn_id(&self) -> Option<&str> {
        match self.command.as_ref() {
            InputTransitionCommand::Terminal(command) => Some(&command.turn_record.turn_id),
            InputTransitionCommand::Queue(queue) => queue
                .command
                .turn_record
                .as_ref()
                .filter(|turn| turn.terminal.is_some())
                .map(|turn| turn.turn_id.as_str()),
            _ => None,
        }
    }

    /// Bootstrap cleared the physical run, not the original dispatch address.
    /// Only its exact retained Dequeued claim may finish that historical seed.
    pub(crate) fn inactive_queue_memory_binding(
        &self,
        state: &AgentState,
    ) -> Option<InactiveQueueExecutionBinding> {
        if state.id != self.primary_scope.agent_id {
            return None;
        }
        let turn_id = self.inactive_queue_memory_turn_id(state)?;
        let binding = state.current_execution_binding.as_ref()?;
        let activation_id = binding.activation_id.as_deref()?;
        Some(InactiveQueueExecutionBinding {
            scope: self.primary_scope.clone(),
            turn_index: state.turn_index,
            turn_id: turn_id.to_owned(),
            source_message_id: binding.source_message_id.clone(),
            activation_id: activation_id.to_owned(),
        })
    }

    /// Bootstrap cleared the physical run, not the original dispatch address.
    /// Only its exact retained Dequeued claim may finish that historical seed.
    pub(crate) fn inactive_queue_memory_turn_id<'a>(
        &self,
        state: &'a AgentState,
    ) -> Option<&'a str> {
        if state.current_run_id.is_some() {
            return None;
        }
        let InputTransitionCommand::Queue(queue) = self.command.as_ref() else {
            return None;
        };
        let QueueMutation::CompareAndSet { expected, record } = &queue.command.mutation else {
            return None;
        };
        let binding = state.current_execution_binding.as_ref()?;
        let activation = binding.activation_id.as_deref()?;
        let interrupts_original = queue.execution_protocol.commands.iter().any(|command| {
            use crate::domain::execution_protocol::ExecutionProtocolCommand as Command;
            match command {
                Command::Interrupt(command) => command.attempt_id == activation,
                Command::Settle(command) => command.outcome.attempt_id == activation,
                _ => false,
            }
        });
        (queue.command.operation == QueueOperation::Settle
            && interrupts_original
            && queue.command.agent_id == state.id
            && expected.agent_id == state.id
            && record.agent_id == state.id
            && expected.status == QueueEntryStatus::Dequeued
            && expected.message_id == binding.source_message_id
            && record.message_id == expected.message_id
            && matches!(
                record.status,
                QueueEntryStatus::Processed
                    | QueueEntryStatus::Interrupted
                    | QueueEntryStatus::Aborted
                    | QueueEntryStatus::Quarantined
            )
            && queue.command.agent_state.is_none()
            && queue.wait_transition.is_none()
            && queue.wait_registration.is_none()
            && queue.completion.is_none()
            && queue.extra_wait_conditions.is_empty()
            && state.current_turn_id.as_deref() == Some(binding.turn_id.as_str()))
        .then_some(binding.turn_id.as_str())
    }

    /// Only failed setup of a claimed source, before any actual StartedTurn.
    /// The caller must still prove the exact live claim and absent Turn in SQL.
    pub(crate) fn claim_only_queue_terminal_source(&self, state: &AgentState) -> Option<&str> {
        if state.current_turn_id.is_some()
            || state.current_execution_binding.is_some()
            || state.current_run_id.is_none()
        {
            return None;
        }
        let InputTransitionCommand::Queue(queue) = self.command.as_ref() else {
            return None;
        };
        let command = &queue.command;
        let turn = command.turn_record.as_ref()?;
        let expected = command.agent_state.as_ref()?.expected.as_deref()?;
        let record = match &command.mutation {
            QueueMutation::Upsert(record)
            | QueueMutation::SettleWithProviderRecovery { record, .. }
            | QueueMutation::CompareAndSet { record, .. }
            | QueueMutation::ParkProviderDispatch { record, .. }
            | QueueMutation::ConsumeSettledTaskResultRecovery { record, .. } => record,
            QueueMutation::Consume(_) => return None,
        };
        (command.operation == QueueOperation::Settle
            && command.agent_id == state.id
            && expected == state
            && turn.agent_id == state.id
            && turn.run_id == state.current_run_id
            && turn.turn_index == state.turn_index
            && turn.terminal.as_ref().is_some_and(|terminal| {
                matches!(
                    terminal.kind,
                    crate::types::TurnTerminalKind::Aborted
                        | crate::types::TurnTerminalKind::Interrupted
                )
            })
            && matches!(
                record.status,
                QueueEntryStatus::Aborted | QueueEntryStatus::Interrupted
            ))
        .then_some(record.message_id.as_str())
    }

    /// Cheap typed classification. This does not discover a seed, grant an
    /// admission, or turn a raw Message hint into an actual dispatch.
    pub(crate) fn dispatch_memory_policy(
        &self,
        binding: &crate::runtime_db::dispatch_memory::DispatchMemoryBinding,
    ) -> crate::runtime_db::dispatch_memory::DispatchMemoryCommandPolicy {
        use crate::runtime_db::dispatch_memory::DispatchMemoryCommandPolicy as Policy;
        if self.memory.is_some() || binding.scope() != self.primary_scope {
            return Policy::None;
        }
        match self.command.as_ref() {
            // Stop owns the producer's terminal state; its Brief/Audit ACK
            // neither finishes that producer nor creates deferred Memory.
            InputTransitionCommand::Queue(queue) if queue.is_stopped_provider_pause_ack() => {
                Policy::None
            }
            InputTransitionCommand::Terminal(command)
                if command.turn_record.turn_id == binding.key().actual_dispatch_turn_id =>
            {
                Policy::Finish
            }
            InputTransitionCommand::Queue(queue)
                if queue.command.operation == QueueOperation::Settle
                    && queue_mutation_record(&queue.command.mutation).message_id
                        == binding.invocation().message_id =>
            {
                Policy::Finish
            }
            InputTransitionCommand::Timer(timer) if timer.new_wake().is_some() => Policy::Deferred,
            InputTransitionCommand::Work { .. }
            | InputTransitionCommand::Focus { .. }
            | InputTransitionCommand::Wait { .. }
            | InputTransitionCommand::Task(_)
            | InputTransitionCommand::TaskStopContinuation(_) => Policy::Deferred,
            InputTransitionCommand::Queue(queue)
                if queue.wait_transition.is_some()
                    || queue.wait_registration.is_some()
                    || queue.completion.is_some()
                    || !queue.extra_wait_conditions.is_empty() =>
            {
                Policy::Deferred
            }
            _ => Policy::None,
        }
    }

    /// Explicit actual-dispatch protocol. Its frozen IDs/time/baseline are part
    /// of this original whole command; None keeps the old digest exactly.
    pub(crate) fn with_dispatch_memory(
        mut self,
        memory: crate::runtime_db::dispatch_memory::DispatchMemoryIntent,
    ) -> Result<Self> {
        use crate::runtime_db::dispatch_memory::DispatchMemoryIntent as Memory;
        anyhow::ensure!(
            self.stopped_provider_pause_ack().is_none(),
            "stopped ACK cannot become an ordinary memory command"
        );
        anyhow::ensure!(
            memory.binding_scope() == self.primary_scope,
            "dispatch memory differs from its original primary scope"
        );
        match (&memory, self.command.as_ref()) {
            (
                Memory::Started { start },
                InputTransitionCommand::Posture {
                    started_turn: Some(turn),
                    ..
                },
            ) => {
                anyhow::ensure!(
                    start.key().actual_dispatch_turn_id == turn.turn_id
                        && start.invocation().turn_index == turn.turn_index,
                    "memory Start differs from actual StartedTurn"
                );
            }
            (
                Memory::Deferred { .. },
                InputTransitionCommand::Work { .. }
                | InputTransitionCommand::Focus { .. }
                | InputTransitionCommand::Wait { .. }
                | InputTransitionCommand::Task(_)
                | InputTransitionCommand::TaskStopContinuation(_)
                | InputTransitionCommand::Timer(_)
                | InputTransitionCommand::Queue(_),
            ) => {}
            (Memory::Finish { binding, .. }, InputTransitionCommand::Terminal(command)) => {
                anyhow::ensure!(
                    command.turn_record.turn_id == binding.key().actual_dispatch_turn_id,
                    "terminal memory finish differs from original actual Turn"
                );
            }
            (Memory::Finish { binding, .. }, InputTransitionCommand::Queue(queue)) => {
                anyhow::ensure!(
                    queue.command.operation == QueueOperation::Settle
                        && queue_mutation_record(&queue.command.mutation).message_id
                            == binding.invocation().message_id,
                    "bound memory finish requires the original Queue settlement"
                );
            }
            _ => anyhow::bail!("dispatch memory intent differs from its typed business command"),
        }
        let digest = canonical_command_digest(&(
            "input_dispatch_memory/v1",
            self.command.as_ref(),
            &memory,
        ))?;
        self.descriptor = PreparedInputMutation::new(
            self.descriptor.family(),
            self.descriptor.command_nonce().to_owned(),
            self.descriptor.scopes().to_vec(),
            digest,
            self.descriptor.prepared_at(),
        )?;
        self.persists_receipt = true;
        self.memory = Some(memory);
        Ok(self)
    }

    /// The business portion repeats only the existing canonical terminal and
    /// fresh State. Its hidden capability permits this original Finish alone.
    pub(crate) fn with_ended_dispatch_memory(
        self,
        memory: crate::runtime_db::dispatch_memory::DispatchMemoryIntent,
        authorization: crate::runtime::ended_dispatch::EndedDispatchAuthorization,
    ) -> Result<Self> {
        anyhow::ensure!(
            matches!(
                &memory,
                crate::runtime_db::dispatch_memory::DispatchMemoryIntent::Finish { .. }
            ),
            "ended dispatch requires its original Finish"
        );
        let InputTransitionCommand::Terminal(command) = self.command.as_ref() else {
            anyhow::bail!("ended dispatch requires an existing terminal no-op");
        };
        anyhow::ensure!(
            command.agent_state.expected.as_deref() == Some(command.agent_state.record.as_ref())
                && command.turn_record.terminal.is_some()
                && command.terminal_tool_executions.is_empty()
                && command.audit_events.is_empty(),
            "ended memory cannot alter business State, terminal or tools"
        );
        let mut result = self.with_dispatch_memory(memory)?;
        let digest = canonical_command_digest(&(
            "input_ended_dispatch_memory/v1",
            result.command.as_ref(),
            &result.memory,
            &authorization,
        ))?;
        result.descriptor = PreparedInputMutation::new(
            result.descriptor.family(),
            result.descriptor.command_nonce().to_owned(),
            result.descriptor.scopes().to_vec(),
            digest,
            result.descriptor.prepared_at(),
        )?;
        result.ended_memory = Some(authorization);
        Ok(result)
    }

    fn validate_memory_ending_tx(&self, tx: &rusqlite::Transaction<'_>) -> Result<()> {
        let Some(crate::runtime_db::dispatch_memory::DispatchMemoryIntent::Finish {
            binding, ..
        }) = &self.memory
        else {
            anyhow::ensure!(
                self.ended_memory.is_none(),
                "ended capability without Finish"
            );
            return Ok(());
        };
        if let Some(authorization) = &self.ended_memory {
            authorization.validate_tx(tx, binding)?;
            let InputTransitionCommand::Terminal(command) = self.command.as_ref() else {
                anyhow::bail!("ended dispatch lost its terminal command");
            };
            let actual = crate::runtime_db::context_inputs::ContextDurableRead::new(
                tx,
                &self.primary_scope.agent_id,
            )
            .turn_by_id(&command.turn_record.turn_id)?
            .context("ended original terminal missing")?;
            anyhow::ensure!(
                actual == command.turn_record,
                "ended memory cannot replace the original terminal"
            );
        } else {
            // An administrative terminal alone cannot grant physical ending.
            let terminal_kind: Option<String> = tx.query_row(
                "SELECT json_extract(payload_json,'$.terminal.kind') FROM turn_records WHERE turn_id=?1",
                [&binding.key().actual_dispatch_turn_id], |row| row.get(0))?;
            anyhow::ensure!(
                terminal_kind.as_deref() != Some("interrupted"),
                "administratively interrupted dispatch requires original ended capability"
            );
        }
        Ok(())
    }

    /// Validate that the canonical execution binding in `agent_states` still
    /// matches the original interrupted attempt captured during preparation.
    /// Runs only on an unseen first commit (after receipt replay check) inside
    /// the commit transaction before any queue or memory write.
    fn validate_inactive_queue_execution_binding_tx(
        &self,
        tx: &Transaction<'_>,
        scope: &InputEvidenceScope,
    ) -> Result<()> {
        let Some(expected) = self.inactive_queue_execution_binding.as_ref() else {
            return Ok(());
        };
        anyhow::ensure!(
            expected.scope == *scope
                && expected.scope == self.primary_scope
                && expected.turn_index > 0
                && expected.turn_index <= i64::MAX as u64
                && !expected.turn_id.trim().is_empty()
                && !expected.source_message_id.trim().is_empty()
                && !expected.activation_id.trim().is_empty(),
            "bootstrap inactive-queue memory expected execution binding is invalid"
        );
        let InputTransitionCommand::Queue(queue) = self.command.as_ref() else {
            anyhow::bail!("bootstrap inactive-queue memory binding requires a Queue command");
        };
        let QueueMutation::CompareAndSet {
            expected: expected_queue,
            record: record_queue,
        } = &queue.command.mutation
        else {
            anyhow::bail!("bootstrap inactive-queue memory binding requires Queue CAS");
        };
        let interrupts_original = queue.execution_protocol.commands.iter().any(|command| {
            use crate::domain::execution_protocol::ExecutionProtocolCommand as Command;
            match command {
                Command::Interrupt(command) => command.attempt_id == expected.activation_id,
                Command::Settle(command) => command.outcome.attempt_id == expected.activation_id,
                _ => false,
            }
        });
        anyhow::ensure!(
            queue.command.operation == QueueOperation::Settle
                && interrupts_original
                && queue.command.agent_id == scope.agent_id
                && expected_queue.agent_id == scope.agent_id
                && record_queue.agent_id == scope.agent_id
                && expected_queue.status == QueueEntryStatus::Dequeued
                && expected_queue.message_id == expected.source_message_id
                && record_queue.message_id == expected.source_message_id
                && matches!(
                    record_queue.status,
                    QueueEntryStatus::Processed
                        | QueueEntryStatus::Interrupted
                        | QueueEntryStatus::Aborted
                        | QueueEntryStatus::Quarantined
                )
                && queue.command.agent_state.is_none()
                && queue.wait_transition.is_none()
                && queue.wait_registration.is_none()
                && queue.completion.is_none()
                && queue.extra_wait_conditions.is_empty(),
            "bootstrap inactive-queue memory command differs from expected execution binding"
        );
        if let Some(memory) = &self.memory {
            let crate::runtime_db::dispatch_memory::DispatchMemoryIntent::Finish {
                binding, ..
            } = memory
            else {
                anyhow::bail!("bootstrap inactive-queue memory binding requires Finish intent");
            };
            anyhow::ensure!(
                binding.scope() == expected.scope
                    && binding.key().actual_dispatch_turn_id == expected.turn_id
                    && binding.invocation().message_id == expected.source_message_id
                    && binding.invocation().turn_index == expected.turn_index,
                "bootstrap inactive-queue memory Finish differs from expected execution binding"
            );
        }
        let identity_row: Option<(String, String)> = tx
            .query_row(
                "SELECT status, payload_json FROM agent_identities WHERE agent_id = ?1",
                [&scope.agent_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let (identity_status, identity_payload) =
            identity_row.context("bootstrap inactive-queue memory identity missing")?;
        let identity: crate::types::AgentIdentityRecord =
            serde_json::from_str(&identity_payload)
                .context("bootstrap inactive-queue memory identity corrupt")?;
        anyhow::ensure!(
            identity.agent_id == scope.agent_id
                && identity.incarnation == scope.identity_incarnation
                && serde_json::to_value(identity.status.clone())?.as_str()
                    == Some(identity_status.as_str())
                && matches!(
                    identity.status,
                    crate::types::AgentRegistryStatus::Active
                        | crate::types::AgentRegistryStatus::Deleting
                ),
            "bootstrap inactive-queue memory original identity retired or replaced"
        );
        let state_row: Option<(String, i64, Option<String>, String)> = tx
            .query_row(
                "SELECT status, turn_index, current_run_id, payload_json FROM agent_states WHERE agent_id = ?1",
                [&scope.agent_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let (col_status, col_turn_index, col_current_run_id, payload_json) =
            state_row.context("bootstrap inactive-queue memory canonical State missing")?;
        let col_turn_index = u64::try_from(col_turn_index)
            .context("bootstrap inactive-queue memory canonical turn_index negative")?;
        let actual: AgentState = serde_json::from_str(&payload_json)
            .context("bootstrap inactive-queue memory canonical State corrupt")?;
        anyhow::ensure!(
            actual.id == scope.agent_id
                && actual.turn_index == col_turn_index
                && actual.current_run_id == col_current_run_id
                && serde_json::to_value(&actual.status)?.as_str() == Some(col_status.as_str()),
            "bootstrap inactive-queue memory canonical State columns and payload disagree"
        );
        anyhow::ensure!(
            actual.turn_index >= expected.turn_index
                && actual.turn_index <= i64::MAX as u64
                && !actual
                    .current_run_id
                    .as_deref()
                    .is_some_and(|id| id.trim().is_empty())
                && !actual
                    .current_turn_id
                    .as_deref()
                    .is_some_and(|id| id.trim().is_empty())
                && (actual.turn_index > 0
                    || (actual.current_turn_id.is_none()
                        && actual.current_execution_binding.is_none())),
            "bootstrap inactive-queue memory canonical execution state is invalid"
        );
        if let Some(binding) = actual.current_execution_binding.as_ref() {
            anyhow::ensure!(
                !binding.turn_id.trim().is_empty()
                    && !binding.source_message_id.trim().is_empty()
                    && !binding
                        .activation_id
                        .as_deref()
                        .is_some_and(|id| id.trim().is_empty())
                    && actual.current_turn_id.as_deref() == Some(binding.turn_id.as_str())
                    && !(actual.current_run_id.is_none()
                        && actual.turn_index == expected.turn_index
                        && binding.activation_id.is_none()),
                "bootstrap inactive-queue memory canonical execution binding is invalid"
            );
        }
        let matches_original = actual.current_run_id.is_none()
            && actual.turn_index == expected.turn_index
            && actual.current_turn_id.as_deref() == Some(expected.turn_id.as_str())
            && actual
                .current_execution_binding
                .as_ref()
                .is_some_and(|binding| {
                    binding.turn_id == expected.turn_id
                        && binding.source_message_id == expected.source_message_id
                        && binding.activation_id.as_deref() == Some(expected.activation_id.as_str())
                });
        if !matches_original {
            return Err(
                crate::runtime_db::RuntimeStateTransitionConflict::concurrent_mutation(
                    BOOTSTRAP_INACTIVE_QUEUE_EXECUTION_BINDING_CONFLICT_RECORD_TYPE,
                    &expected.turn_id,
                )
                .into(),
            );
        }
        Ok(())
    }

    /// Automatic decoration preserves the original plain business descriptor.
    /// Its exact frozen intent is written in the same original transaction.
    pub(crate) fn with_automatic_dispatch_memory(
        self,
        memory: crate::runtime_db::dispatch_memory::DispatchMemoryIntent,
    ) -> Result<Self> {
        anyhow::ensure!(
            self.memory.is_none() && self.auto_base_descriptor.is_none(),
            "automatic memory cannot replace explicit memory intent"
        );
        anyhow::ensure!(
            !matches!(
                &memory,
                crate::runtime_db::dispatch_memory::DispatchMemoryIntent::Started { .. }
            ),
            "actual StartedTurn memory must remain explicit"
        );
        let base = self.descriptor.clone();
        let mut prepared = self.with_dispatch_memory(memory)?;
        prepared.auto_base_descriptor = Some(base);
        Ok(prepared)
    }

    /// Rehash the original typed business body plus the preserved small intent.
    /// A valid stored receipt alone cannot authorize a changed body or intent.
    pub(crate) fn restore_automatic_dispatch_memory(
        self,
        original: crate::runtime_db::dispatch_memory::OriginalAutomaticMemory,
    ) -> Result<Self> {
        let (base, descriptor, memory) = original.into_parts();
        anyhow::ensure!(
            self.descriptor == base,
            crate::runtime_db::input_mutation_receipts::ReceiptError::CommandConflict
        );
        let prepared = self.with_automatic_dispatch_memory(memory)?;
        anyhow::ensure!(
            prepared.descriptor == descriptor,
            crate::runtime_db::input_mutation_receipts::ReceiptError::CommandConflict
        );
        Ok(prepared)
    }

    /// Freeze every owner held for this original transaction into its receipt.
    /// Additional owners have no business delta, except the explicit Task child
    /// whose original deletion result belongs to the same complete receipt and
    /// the supervised parent that binds its own Task to the child admission.
    pub(crate) fn with_scope_group(mut self, scopes: Vec<InputEvidenceScope>) -> Result<Self> {
        anyhow::ensure!(
            self.task_status_metadata_scope().is_none()
                || scopes.as_slice() == std::slice::from_ref(&self.primary_scope),
            "Control metadata group must contain only its original scope"
        );
        anyhow::ensure!(
            self.original_command_terminal().is_none()
                || scopes.as_slice() == std::slice::from_ref(&self.primary_scope),
            "Command producer requires only its original owner"
        );
        anyhow::ensure!(
            self.task_status_metadata_scope().is_none()
                || scopes.as_slice() == std::slice::from_ref(&self.primary_scope),
            "Control metadata group must contain only its original scope"
        );
        anyhow::ensure!(
            !matches!(
                self.command.as_ref(),
                InputTransitionCommand::ExternalTrigger(_)
            ) || scopes.as_slice() == std::slice::from_ref(&self.primary_scope),
            "Trigger producer requires only its original scope"
        );
        anyhow::ensure!(
            !self.is_task_stop_phase()
                || scopes.as_slice() == std::slice::from_ref(&self.primary_scope),
            "Stop phase group must contain only its original parent"
        );
        anyhow::ensure!(
            scopes.contains(&self.primary_scope),
            "prepared transition group omits its original primary scope"
        );
        if let Some(child) = self.task_deletion_scope() {
            anyhow::ensure!(
                scopes.contains(child),
                "Task group omits its original child writer"
            );
            anyhow::ensure!(
                scopes
                    .iter()
                    .filter(|scope| scope.agent_id == child.agent_id)
                    .count()
                    == 1,
                "Task group has conflicting child incarnations"
            );
        }
        if let Some(child) = self.task_stop_child_scope() {
            anyhow::ensure!(
                scopes.contains(child),
                "TaskStop group omits original child witness"
            );
            anyhow::ensure!(
                scopes
                    .iter()
                    .filter(|scope| scope.agent_id == child.agent_id)
                    .count()
                    == 1,
                "TaskStop group has conflicting child incarnations"
            );
        }
        if let InputTransitionCommand::Queue(queue) = self.command.as_ref() {
            if let Some(caller) = &queue.message_wait_scope {
                anyhow::ensure!(
                    scopes.contains(caller)
                        && scopes
                            .iter()
                            .filter(|scope| scope.agent_id == caller.agent_id)
                            .count()
                            == 1,
                    "message wait group omits its original caller writer"
                );
            }
            if let Some(admission) = &queue.supervised_invocation {
                anyhow::ensure!(
                    scopes.contains(&admission.parent_scope)
                        && scopes
                            .iter()
                            .filter(|scope| scope.agent_id == admission.parent_scope.agent_id)
                            .count()
                            == 1,
                    "supervised invocation group omits its original parent writer"
                );
            }
        }
        if let Some(base) = &mut self.auto_base_descriptor {
            *base = PreparedInputMutation::new(
                base.family(),
                base.command_nonce().to_owned(),
                scopes.clone(),
                base.command_digest().to_owned(),
                base.prepared_at(),
            )?;
        }
        self.descriptor = PreparedInputMutation::new(
            self.descriptor.family(),
            self.descriptor.command_nonce().to_owned(),
            scopes,
            self.descriptor.command_digest().to_owned(),
            self.descriptor.prepared_at(),
        )?;
        Ok(self)
    }

    /// The supervised parent is an allowed business writer of this original
    /// admission, not a read-only group expansion. A new admission needs its
    /// Active writer incarnation; an exact accepted receipt stays replayable
    /// while that parent retires.
    fn validate_supervised_parent_writer_scope_tx(
        tx: &rusqlite::Transaction<'_>,
        prepared: &PreparedInputTransition,
        scope: &InputEvidenceScope,
    ) -> Result<()> {
        let InputTransitionCommand::Queue(queue) = prepared.command.as_ref() else {
            anyhow::bail!("supervised invocation requires a queue admission");
        };
        let admission = queue
            .supervised_invocation
            .as_ref()
            .context("supervised invocation omitted its frozen parent admission")?;
        anyhow::ensure!(
            scope == &admission.parent_scope && admission.parent_task.agent_id == scope.agent_id,
            "supervised invocation parent scope differs from its frozen owner"
        );
        if lookup_input_mutation_receipt_tx(tx, &prepared.descriptor)?.is_some() {
            crate::runtime_db::input_evidence_snapshot::require_original_input_recovery_scope(
                tx, scope,
            )?;
            return Ok(());
        }
        crate::runtime_db::input_evidence_writes::validate_input_evidence_scope_tx(
            tx,
            scope,
            &admission.parent_task.agent_id,
        )
    }

    // Extra owners are read-only; the explicit Task child alone has metadata writes.
    fn validate_primary_namespace(&self) -> Result<()> {
        let agent = |actual: &str, target: &str| -> Result<()> {
            anyhow::ensure!(
                actual == self.primary_scope.agent_id,
                "prepared input {target} target differs from primary namespace"
            );
            Ok(())
        };
        let state = |mutation: &AgentStateMutation| -> Result<()> {
            agent(&mutation.record.id, "State record")?;
            if let Some(expected) = &mutation.expected {
                agent(&expected.id, "State expected")?;
            }
            Ok(())
        };
        let indexes = |changes: &[RuntimeIndexChange]| -> Result<()> {
            for change in changes {
                agent(&change.agent_id, "index intent")?;
            }
            Ok(())
        };
        let work_items = |mutations: &[WorkItemMutation]| -> Result<()> {
            for mutation in mutations {
                agent(&mutation.record().agent_id, "WorkItem")?;
            }
            Ok(())
        };
        let waits = |records: &[WaitConditionRecord]| -> Result<()> {
            for record in records {
                agent(&record.agent_id, "WaitCondition")?;
            }
            Ok(())
        };
        agent(self.command.agent_id(), "command")?;
        match self.command.as_ref() {
            InputTransitionCommand::Audit { events, .. } => anyhow::ensure!(
                !events.is_empty() && events.iter().all(|event| !event.id.is_empty()),
                "Audit command has an empty original address"
            ),
            InputTransitionCommand::Timer(command) => command.validate(&self.primary_scope)?,
            InputTransitionCommand::ExternalTrigger(command) => {
                command.validate(&self.primary_scope)?
            }
            InputTransitionCommand::TaskResult(command) => command.validate()?,
            InputTransitionCommand::LiveInputAttachment(command) => {
                live_input::validate_attachment(command, &self.primary_scope)?
            }
            InputTransitionCommand::LiveInputRecovery(command) => {
                live_input::validate_recovery(command, &self.primary_scope)?
            }
            InputTransitionCommand::ContextBudgetStopRecovery { protocol, .. } => {
                self.validate_protocol_namespace(protocol)?
            }
            InputTransitionCommand::ProviderResultHandoff(command) => {
                live_input::validate_handoff(command, &self.primary_scope)?
            }
            InputTransitionCommand::TaskStatusMetadata(command) => anyhow::ensure!(
                command.scope() == &self.primary_scope,
                "Control metadata namespace differs"
            ),
            InputTransitionCommand::TaskStopProgress(command) => anyhow::ensure!(
                command.scope() == &self.primary_scope,
                "Stop phase namespace differs"
            ),
            InputTransitionCommand::TaskStopContinuation(command) => anyhow::ensure!(
                command.scope() == &self.primary_scope,
                "Stop Result namespace differs"
            ),
            InputTransitionCommand::Task(task) => {
                let command = &task.command;
                if let Some(intent) = &task.stop_intent {
                    task_stop::validate_command(task)?;
                    anyhow::ensure!(
                        intent.task.scope == self.primary_scope,
                        "TaskStop intent differs from original primary scope"
                    );
                }
                agent(&command.task.agent_id, "Task")?;
                work_items(&command.work_items)?;
                waits(&command.wait_conditions)?;
                for expected in &command.expected_wait_conditions {
                    agent(&expected.agent_id, "Task Wait expected")?;
                }
                if let Some(mutation) = &command.agent_state {
                    state(mutation)?;
                }
                if let Some(queue) = &command.queue_entry {
                    agent(&queue.agent_id, "Task Queue")?;
                }
                for message in &command.message_evidence {
                    agent(&message.agent_id, "Task Message")?;
                }
                if let Some(settlement) = &command.task_result_settlement {
                    agent(&settlement.agent_id, "Task settlement")?;
                    anyhow::ensure!(
                        settlement.task_id == command.task.id,
                        "Task settlement differs from original Task"
                    );
                }
                if let Some(request) = &command.agent_deletion {
                    let child = task.child.as_ref().context("Task child facts missing")?;
                    anyhow::ensure!(
                        child.scope.agent_id == request.agent_id
                            && child.expected_identity.agent_id == request.agent_id,
                        "Task deletion target differs from original child"
                    );
                    use crate::runtime_db::repositories::AgentDeletionAdmission;
                    match &request.admission {
                        AgentDeletionAdmission::TerminalEphemeralChild {
                            parent_agent_id,
                            task_id,
                        } => {
                            agent(parent_agent_id, "child deletion parent")?;
                            anyhow::ensure!(
                                task_id == &command.task.id,
                                "child deletion belongs to a different parent Task"
                            );
                        }
                        AgentDeletionAdmission::SupervisingParent {
                            parent_agent_id,
                            parent_incarnation,
                            expected_incarnation,
                        } => {
                            agent(parent_agent_id, "child deletion parent")?;
                            anyhow::ensure!(
                                *parent_incarnation == self.primary_scope.identity_incarnation
                                    && *expected_incarnation == child.scope.identity_incarnation,
                                "child deletion admission incarnation differs from original group"
                            );
                        }
                        AgentDeletionAdmission::ExpectedRevision(revision) => anyhow::ensure!(
                            *revision == child.expected_identity.revision,
                            "child deletion expected revision differs from original identity"
                        ),
                        AgentDeletionAdmission::ControlPlaneCleanup {
                            expected_incarnation,
                        } => anyhow::ensure!(
                            *expected_incarnation == child.scope.identity_incarnation,
                            "child deletion admission incarnation differs from original group"
                        ),
                    }
                }
                indexes(&command.index_changes)?;
                self.validate_protocol_namespace(&task.execution_protocol)?;
            }
            InputTransitionCommand::Work {
                command,
                execution_protocol,
                ..
            } => {
                work_items(std::slice::from_ref(&command.mutation))?;
                if let Some(mutation) = &command.agent_state {
                    state(mutation)?;
                }
                for brief in &command.brief_evidence {
                    agent(&brief.agent_id, "Brief")?;
                }
                indexes(&command.index_changes)?;
                self.validate_protocol_namespace(execution_protocol)?;
            }
            InputTransitionCommand::Focus {
                command,
                execution_protocol,
                completion_tool_execution,
                ..
            } => {
                work_items(&command.work_items)?;
                waits(&command.wait_conditions)?;
                state(&command.agent_state)?;
                for frame in command
                    .active_continuation_expectations
                    .iter()
                    .flatten()
                    .chain(&command.continuation_expectations)
                    .chain(&command.continuations)
                {
                    agent(&frame.agent_id, "continuation")?;
                }
                for brief in &command.brief_evidence {
                    agent(&brief.agent_id, "Brief")?;
                }
                if let Some(tool) = completion_tool_execution {
                    agent(&tool.agent_id, "completion Tool")?;
                }
                indexes(&command.index_changes)?;
                self.validate_protocol_namespace(execution_protocol)?;
            }
            InputTransitionCommand::Wait {
                command,
                execution_protocol,
                task_expectation,
            } => {
                work_items(&command.work_items)?;
                waits(&command.wait_conditions)?;
                for expected in &command.expected_wait_conditions {
                    agent(&expected.agent_id, "Wait expected")?;
                }
                if let Some(mutation) = &command.agent_state {
                    state(mutation)?;
                }
                if let Some(expected) = task_expectation {
                    agent(&expected.agent_id, "Task expected")?;
                }
                if let Some(admission) = &command.task_result_admission {
                    agent(&admission.message.agent_id, "Wait Message")?;
                    agent(&admission.record.agent_id, "Wait Queue record")?;
                    if let Some(expected) = &admission.expected {
                        agent(&expected.agent_id, "Wait Queue expected")?;
                    }
                }
                indexes(&command.index_changes)?;
                self.validate_protocol_namespace(execution_protocol)?;
            }
            InputTransitionCommand::Posture {
                command,
                started_turn,
                ..
            } => {
                state(&command.agent_state)?;
                if let Some(turn) = started_turn {
                    agent(&turn.agent_id, "started Turn")?;
                }
            }
            InputTransitionCommand::Terminal(command) => {
                state(&command.agent_state)?;
                agent(&command.turn_record.agent_id, "terminal Turn")?;
                for tool in &command.terminal_tool_executions {
                    agent(&tool.agent_id, "terminal Tool")?;
                }
            }
            InputTransitionCommand::QueueHeadNoProgress { command, .. } => {
                agent(&command.expected.agent_id, "Queue expected")?;
                agent(&command.quarantined.agent_id, "Queue record")?;
                state(&command.agent_state)?;
            }
            InputTransitionCommand::Queue(queue) => {
                let command = &queue.command;
                if let Some(scope) = &queue.message_wait_scope {
                    let caller = queue
                        .delivery
                        .as_ref()
                        .context("message wait scope requires its frozen delivery")?;
                    anyhow::ensure!(
                        caller.caller.caller_agent_id.as_deref() == Some(scope.agent_id.as_str())
                            && scope.identity_incarnation > 0
                            && self.descriptor.scopes().contains(scope)
                            && matches!(&caller.caller.origin, MessageOrigin::Task { task_id }
                                if caller.caller.current_task_id.as_ref() == Some(task_id)),
                        "message wait caller differs from its frozen owner scope"
                    );
                }
                if let Some(admission) = &queue.supervised_invocation {
                    anyhow::ensure!(
                        admission.parent_scope.agent_id == admission.parent_task.agent_id
                            && admission.parent_scope.agent_id != self.primary_scope.agent_id
                            && admission.parent_scope.identity_incarnation > 0
                            && admission.child_incarnation
                                == self.primary_scope.identity_incarnation
                            && !admission.parent_task.id.is_empty()
                            && self.descriptor.scopes().contains(&admission.parent_scope),
                        "supervised invocation differs from its frozen owner scopes"
                    );
                }
                agent(
                    &queue_mutation_record(&command.mutation).agent_id,
                    "Queue record",
                )?;
                if let QueueMutation::CompareAndSet { expected, .. } = &command.mutation {
                    agent(&expected.agent_id, "Queue expected")?;
                }
                if let Some(mutation) = &command.agent_state {
                    state(mutation)?;
                }
                if let Some(expectation) = &command.scheduler_claim_work_item {
                    let record = match expectation {
                        SchedulerClaimWorkItemExpectation::Snapshot(record)
                        | SchedulerClaimWorkItemExpectation::Runnable(record) => record,
                    };
                    agent(&record.agent_id, "scheduler WorkItem")?;
                }
                for message in &command.message_evidence {
                    agent(&message.agent_id, "Message")?;
                }
                for entry in &command.transcript_entries {
                    agent(&entry.agent_id, "Transcript")?;
                }
                for brief in &command.brief_evidence {
                    agent(&brief.agent_id, "Brief")?;
                }
                if let Some(turn) = &command.turn_record {
                    agent(&turn.agent_id, "Turn")?;
                }
                for tool in &queue.terminal_tool_executions {
                    agent(&tool.agent_id, "terminal Tool")?;
                }
                if let Some(protocol) = &queue.execution_protocol.bootstrap {
                    agent(&protocol.agent_id, "execution bootstrap")?;
                }
                for command in &queue.execution_protocol.commands {
                    if let crate::domain::execution_protocol::ExecutionProtocolCommand::Admit(
                        command,
                    ) = command
                    {
                        agent(&command.attempt.agent_id, "execution Attempt")?;
                    }
                }
                if let Some(expectation) = &queue.task_expectation {
                    agent(&expectation.agent_id, "Task expectation")?;
                }
                if let Some(wait) = &queue.wait_transition {
                    agent(&wait.expected.agent_id, "Wait expected")?;
                    agent(&wait.record.agent_id, "WaitCondition")?;
                    if let Some(work) = &wait.work_item {
                        work_items(std::slice::from_ref(work))?;
                    }
                    indexes(&wait.index_changes)?;
                }
                if let Some(wait) = &queue.wait_registration {
                    agent(&wait.agent_id, "Wait registration")?;
                    work_items(&wait.work_items)?;
                    waits(&wait.wait_conditions)?;
                    for expected in &wait.expected_wait_conditions {
                        agent(&expected.agent_id, "Wait expected")?;
                    }
                    if let Some(mutation) = &wait.agent_state {
                        state(mutation)?;
                    }
                    if let Some(admission) = &wait.task_result_admission {
                        agent(&admission.message.agent_id, "Wait Message")?;
                        agent(&admission.record.agent_id, "Wait Queue record")?;
                        if let Some(expected) = &admission.expected {
                            agent(&expected.agent_id, "Wait Queue expected")?;
                        }
                    }
                    indexes(&wait.index_changes)?;
                }
                waits(&queue.extra_wait_conditions)?;
                if let Some(completion) = &queue.completion {
                    work_items(&completion.work_items)?;
                    waits(&completion.wait_conditions)?;
                    for frame in completion
                        .continuation_expectations
                        .iter()
                        .chain(&completion.continuations)
                    {
                        agent(&frame.agent_id, "continuation")?;
                    }
                    agent(&completion.tool_execution.agent_id, "completion Tool")?;
                    indexes(&completion.index_changes)?;
                }
                if let Some(delivery) = &queue.delivery {
                    agent(&delivery.target_agent_id, "delivery")?;
                }
            }
        }
        Ok(())
    }

    fn validate_protocol_namespace(&self, protocol: &ExecutionProtocolTransition) -> Result<()> {
        if let Some(bootstrap) = &protocol.bootstrap {
            anyhow::ensure!(
                bootstrap.agent_id == self.primary_scope.agent_id,
                "execution bootstrap differs from primary namespace"
            );
        }
        for command in &protocol.commands {
            if let crate::domain::execution_protocol::ExecutionProtocolCommand::Admit(command) =
                command
            {
                anyhow::ensure!(
                    command.attempt.agent_id == self.primary_scope.agent_id,
                    "execution Attempt differs from primary namespace"
                );
            }
        }
        Ok(())
    }

    // ID-only mutable targets are checked in the original transaction after
    // receipt replay, so later pruning cannot invalidate an exact original ACK.
    fn validate_primary_targets_tx(&self, tx: &Transaction<'_>) -> Result<()> {
        // These global-ID writers permit owner changes in their original SQL.
        // Check only the finite actual footprint, once per existing target.
        let mut targets = BTreeSet::new();
        if let InputTransitionCommand::Task(task) = self.command.as_ref() {
            let owner: Option<String> = tx
                .query_row(
                    "SELECT owner_agent_id FROM tasks WHERE task_id=?1",
                    [&task.command.task.id],
                    |row| row.get(0),
                )
                .optional()?;
            anyhow::ensure!(
                owner.is_none_or(|owner| owner == self.primary_scope.agent_id),
                "prepared Task stored target differs from primary namespace"
            );
            if let Some(intent) = &task.stop_intent {
                task_stop::validate_child_readonly_tx(tx, intent)?;
            }
            if let Some(child) = &task.child {
                let actual = task_child_identity_tx(tx, &child.scope)?;
                anyhow::ensure!(
                    actual == child.expected_identity,
                    "Task child identity changed before original business SQL"
                );
            }
        }
        match self.command.as_ref() {
            InputTransitionCommand::Task(task) => {
                let command = &task.command;
                if let Some(queue) = &command.queue_entry {
                    targets.insert(("queue_entries", "message_id", queue.message_id.as_str()));
                }
                for work in &command.work_items {
                    targets.insert(("work_items", "work_item_id", work.record().id.as_str()));
                }
                for wait in &command.wait_conditions {
                    targets.insert(("wait_conditions", "wait_condition_id", wait.id.as_str()));
                }
            }
            InputTransitionCommand::Queue(queue) => {
                targets.insert((
                    "queue_entries",
                    "message_id",
                    queue_mutation_record(&queue.command.mutation)
                        .message_id
                        .as_str(),
                ));
                if let QueueMutation::SettleWithProviderRecovery { recovery, .. } =
                    &queue.command.mutation
                {
                    targets.insert(("queue_entries", "message_id", recovery.id.as_str()));
                }
                if let Some(admission) = queue
                    .wait_registration
                    .as_ref()
                    .and_then(|wait| wait.task_result_admission.as_ref())
                {
                    targets.insert((
                        "queue_entries",
                        "message_id",
                        admission.record.message_id.as_str(),
                    ));
                }
                for work in queue
                    .wait_transition
                    .iter()
                    .filter_map(|wait| wait.work_item.as_ref())
                    .chain(
                        queue
                            .wait_registration
                            .iter()
                            .flat_map(|wait| &wait.work_items),
                    )
                    .chain(
                        queue
                            .completion
                            .iter()
                            .flat_map(|completion| &completion.work_items),
                    )
                {
                    targets.insert(("work_items", "work_item_id", work.record().id.as_str()));
                }
                for wait in queue
                    .wait_transition
                    .iter()
                    .map(|wait| &wait.record)
                    .chain(
                        queue
                            .wait_registration
                            .iter()
                            .flat_map(|wait| &wait.wait_conditions),
                    )
                    .chain(queue.extra_wait_conditions.iter())
                    .chain(
                        queue
                            .completion
                            .iter()
                            .flat_map(|completion| &completion.wait_conditions),
                    )
                {
                    targets.insert(("wait_conditions", "wait_condition_id", wait.id.as_str()));
                }
            }
            InputTransitionCommand::QueueHeadNoProgress { command, .. } => {
                targets.insert((
                    "queue_entries",
                    "message_id",
                    command.quarantined.message_id.as_str(),
                ));
            }
            InputTransitionCommand::Work { command, .. } => {
                targets.insert((
                    "work_items",
                    "work_item_id",
                    command.mutation.record().id.as_str(),
                ));
            }
            InputTransitionCommand::Focus { command, .. } => {
                for work in &command.work_items {
                    targets.insert(("work_items", "work_item_id", work.record().id.as_str()));
                }
                for wait in &command.wait_conditions {
                    targets.insert(("wait_conditions", "wait_condition_id", wait.id.as_str()));
                }
            }
            InputTransitionCommand::Wait { command, .. } => {
                for work in &command.work_items {
                    targets.insert(("work_items", "work_item_id", work.record().id.as_str()));
                }
                for wait in &command.wait_conditions {
                    targets.insert(("wait_conditions", "wait_condition_id", wait.id.as_str()));
                }
                if let Some(admission) = &command.task_result_admission {
                    targets.insert((
                        "queue_entries",
                        "message_id",
                        admission.record.message_id.as_str(),
                    ));
                }
                if let Some(claim) = &command.timer_wake {
                    targets.insert(("timers", "timer_id", claim.timer_id.as_str()));
                }
            }
            // Turn, Tool, Continuation and canonical evidence already reject
            // existing foreign owners in their original validators.
            InputTransitionCommand::Audit { .. }
            | InputTransitionCommand::ContextBudgetStopRecovery { .. }
            | InputTransitionCommand::Posture { .. }
            | InputTransitionCommand::Terminal(_)
            | InputTransitionCommand::TaskResult(_)
            | InputTransitionCommand::LiveInputAttachment(_)
            | InputTransitionCommand::LiveInputRecovery(_)
            | InputTransitionCommand::ProviderResultHandoff(_)
            | InputTransitionCommand::TaskStatusMetadata(_)
            | InputTransitionCommand::Timer(_)
            | InputTransitionCommand::ExternalTrigger(_)
            | InputTransitionCommand::TaskStopProgress(_)
            | InputTransitionCommand::TaskStopContinuation(_) => {}
        }
        for (table, column, id) in targets {
            let owner: Option<String> = tx
                .query_row(
                    &format!("SELECT agent_id FROM {table} WHERE {column}=?1"),
                    [id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(owner) = owner {
                anyhow::ensure!(
                    owner == self.primary_scope.agent_id,
                    "prepared input stored {table} target differs from primary namespace"
                );
            }
        }
        let InputTransitionCommand::Queue(queue) = self.command.as_ref() else {
            return Ok(());
        };
        let check = |actual: &str, target: &str| -> Result<()> {
            anyhow::ensure!(
                actual == self.primary_scope.agent_id,
                "prepared input {target} target differs from primary namespace"
            );
            Ok(())
        };
        let record = queue_mutation_record(&queue.command.mutation);
        if let Some(delivery) = delivery_by_message_id_tx(tx, &record.message_id)? {
            check(&delivery.target_agent_id, "stored delivery")?;
        }
        if let Some(candidate) = &queue.delivery {
            if let Some(delivery) =
                crate::runtime_db::agent_message_delivery::delivery_by_idempotency_scope_tx(
                    tx,
                    &candidate.idempotency_scope,
                    &candidate.idempotency_key_digest,
                )?
            {
                check(&delivery.target_agent_id, "stored delivery")?;
            }
        }
        if let Some(claim) = &queue.timer_wake_claim {
            let owner: Option<String> = tx
                .query_row(
                    "SELECT agent_id FROM timers WHERE timer_id=?1",
                    [&claim.timer_id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(owner) = owner {
                check(&owner, "Timer wake")?;
            }
        }
        Ok(())
    }

    /// Potential pending admissions, borrowed from the one frozen command.
    /// Existing queued bodies must be frozen by the caller before preparation;
    /// this method never reads storage or fabricates a SQL-produced body.
    pub(crate) fn pending_messages(&self) -> Result<Vec<&MessageEnvelope>> {
        fn add<'a>(
            primary_scope: &InputEvidenceScope,
            pending: &mut Vec<&'a MessageEnvelope>,
            record: &QueueEntryRecord,
            message: &'a MessageEnvelope,
        ) -> Result<()> {
            anyhow::ensure!(
                record.agent_id == primary_scope.agent_id
                    && message.agent_id == primary_scope.agent_id
                    && record.message_id == message.id,
                "pending admission differs from its original primary scope"
            );
            if let Some(previous) = pending.iter().find(|previous| previous.id == message.id) {
                anyhow::ensure!(
                    *previous == message,
                    "pending admission repeats an ID with a different frozen body"
                );
            } else {
                pending.push(message);
            }
            Ok(())
        }
        let mut pending = Vec::new();
        if let InputTransitionCommand::Timer(timer) = self.command.as_ref() {
            if let Some((message, queue)) = timer.new_wake() {
                add(&self.primary_scope, &mut pending, queue, message)?;
            }
            return Ok(pending);
        }
        if let InputTransitionCommand::TaskStopContinuation(command) = self.command.as_ref() {
            anyhow::ensure!(
                command.message().agent_id == self.primary_scope.agent_id,
                "Stop Result pending scope differs"
            );
            pending.push(command.message());
            return Ok(pending);
        }
        if let InputTransitionCommand::Task(task) = self.command.as_ref() {
            if let Some(queue) = &task.command.queue_entry {
                let [message] = task.command.message_evidence.as_slice() else {
                    anyhow::bail!("Task queue admission requires exactly one frozen Message");
                };
                if matches!(
                    queue.status,
                    QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
                ) {
                    add(&self.primary_scope, &mut pending, queue, message)?;
                }
            }
            return Ok(pending);
        }
        if let InputTransitionCommand::Wait { command, .. } = self.command.as_ref() {
            if let Some(admission) = &command.task_result_admission {
                if matches!(
                    admission.record.status,
                    QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
                ) {
                    add(
                        &self.primary_scope,
                        &mut pending,
                        &admission.record,
                        &admission.message,
                    )?;
                }
            }
            return Ok(pending);
        }
        let InputTransitionCommand::Queue(queue) = self.command.as_ref() else {
            return Ok(pending);
        };
        let record = queue_mutation_record(&queue.command.mutation);
        if matches!(
            record.status,
            QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
        ) {
            let mut matching = queue
                .command
                .message_evidence
                .iter()
                .filter(|message| message.id == record.message_id);
            let message = matching
                .next()
                .context("pending queue mutation requires its frozen message body")?;
            add(&self.primary_scope, &mut pending, record, message)?;
            for duplicate in matching {
                add(&self.primary_scope, &mut pending, record, duplicate)?;
            }
        }
        if let Some(admission) = queue
            .wait_registration
            .as_ref()
            .and_then(|wait| wait.task_result_admission.as_ref())
        {
            anyhow::ensure!(
                queue
                    .wait_registration
                    .as_ref()
                    .is_some_and(|wait| wait.agent_id == self.primary_scope.agent_id),
                "pending wait registration differs from its original primary scope"
            );
            if matches!(
                admission.record.status,
                QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
            ) {
                add(
                    &self.primary_scope,
                    &mut pending,
                    &admission.record,
                    &admission.message,
                )?;
            }
        }
        Ok(pending)
    }
}

/// Business no-op is still Committed: receipt insertion is a real transaction.
/// Replayed never contains an earlier candidate, State, queue, or input delta.
#[derive(Debug)]
pub(crate) enum InputMutationExecution<T> {
    Committed {
        value: T,
        receipt: InputMutationReceipt,
    },
    Replayed {
        receipt: InputMutationReceipt,
    },
}

// Keep all original proofs alive through receipt finalization,
// without retaining preflight's temporary construction frames during business SQL.
struct PreparedTransitionContext<'tx, 'connection, 'command> {
    memory_budget: Option<crate::runtime_db::dispatch_memory::DispatchMemoryTransactionBudget>,
    scope_read: crate::runtime_db::context_inputs::ContextScopeRead<'tx>,
    scheduling_transaction: Option<timer_writes::SchedulingTransaction<'tx, 'connection>>,
    supervised_parent_transaction: Option<task_writes::TaskTransaction<'tx, 'connection, 'command>>,
    task_transaction: Option<task_writes::TaskTransaction<'tx, 'connection, 'command>>,
    unchanged_live_task: Option<live_task::UnchangedLiveTask>,
    stop_proof: Option<crate::runtime_db::task_stop::TaskStopWriteProof<'tx, 'connection>>,
    work_proof: Option<crate::runtime_db::work_snapshot::WorkWriteProof>,
    _producer_input: Option<
        crate::runtime_db::command_task_terminal::OriginalCommandTaskInputView<
            'tx,
            'connection,
            'command,
        >,
    >,
    cleanup: Option<crate::runtime_db::input_evidence_snapshot::ExistingAdmissionInputProof>,
    detached_memory:
        Option<crate::runtime_db::dispatch_memory::ValidatedDetachedMemory<'tx, 'connection>>,
    finish_memory:
        Option<crate::runtime_db::dispatch_memory::ValidatedDispatchMemoryFinish<'tx, 'connection>>,
    native_input: Option<
        crate::runtime_db::input_evidence_snapshot::native_birth::NativeInputWriteProof<
            'tx,
            'connection,
        >,
    >,
    original_current:
        Option<crate::runtime_db::current_read_writes::OriginalCurrentWrites<'tx, 'connection>>,
}

struct PreparedTransitionValidationContext<'tx> {
    memory_budget: Option<crate::runtime_db::dispatch_memory::DispatchMemoryTransactionBudget>,
    scope_read: crate::runtime_db::context_inputs::ContextScopeRead<'tx>,
    deleting: bool,
}

enum PreparedTransitionValidation<'tx> {
    Ready(PreparedTransitionValidationContext<'tx>),
    Replayed { receipt: Box<InputMutationReceipt> },
}

enum PreparedTransitionPreflight<'tx, 'connection, 'command> {
    Ready(Box<PreparedTransitionContext<'tx, 'connection, 'command>>),
    Replayed { receipt: Box<InputMutationReceipt> },
}

impl RuntimeTransitionRepository<'_> {
    // Mutually exclusive business phases must not share their large effect temporaries.
    #[inline(never)]
    fn commit_prepared_audit_tx(
        tx: &Transaction<'_>,
        agent_id: &str,
        events: &[AuditEvent],
        fault: Option<TransitionFaultPoint>,
    ) -> Result<(TransitionCommit, InputMutationResult)> {
        inject_fault(fault, TransitionFaultPoint::AfterValidation)?;
        let mut audit_events = Vec::with_capacity(events.len());
        for event in events {
            let (actual, _) =
                crate::runtime_db::evidence::append_audit_event_ack_tx(tx, Some(agent_id), event)?;
            audit_events.push(actual);
        }
        inject_fault(fault, TransitionFaultPoint::AfterAuditWrites)?;
        Ok((
            TransitionCommit {
                applied: true,
                effects: Box::new(PostCommitEffects {
                    audit_events,
                    fault,
                    ..Default::default()
                }),
                ..Default::default()
            },
            InputMutationResult::Transition,
        ))
    }

    #[inline(never)]
    fn commit_prepared_terminal_tx(
        &self,
        tx: &Transaction<'_>,
        command: &TurnTerminalTransitionCommand,
        ended_memory: bool,
    ) -> Result<TransitionCommit> {
        if !ended_memory {
            return self.commit_turn_terminal_tx(tx, command);
        }
        validate_agent_state_mutation_tx(tx, Some(&command.agent_state))?;
        inject_fault(command.fault, TransitionFaultPoint::AfterValidation)?;
        Ok(TransitionCommit {
            effects: Box::new(PostCommitEffects {
                fault: command.fault,
                ..Default::default()
            }),
            ..Default::default()
        })
    }

    #[inline(never)]
    fn commit_prepared_task_result_tx(
        tasks: &mut task_writes::TaskTransaction<'_, '_, '_>,
    ) -> Result<(TransitionCommit, InputMutationResult)> {
        let ack = tasks.execute_result()?;
        let mut effects = PostCommitEffects::default();
        effects
            .task_write_keys
            .extend(ack.actual_result_ids.iter().map(|id| {
                crate::runtime::resident_task::TaskKey::new(
                    crate::runtime::resident_task::TaskFamily::ResultSettlement,
                    id,
                )
            }));
        Ok((
            TransitionCommit {
                applied: !ack.actual_result_ids.is_empty(),
                effects: Box::new(effects),
                ..Default::default()
            },
            InputMutationResult::TaskResult {
                outcome: Box::new(ack.outcome),
            },
        ))
    }

    #[inline(never)]
    fn commit_prepared_stopped_pause_tx(
        &self,
        tx: &Transaction<'_>,
        scope: &InputEvidenceScope,
        queue: &PreparedQueueTransition,
    ) -> Result<TransitionCommit> {
        let mut writer =
            crate::runtime_db::scoped_input_writes::ScopedInputWriter::new(tx, Some(scope), None);
        for brief in &queue.command.brief_evidence {
            writer.insert_brief_evidence(tx, brief)?;
        }
        super::finish_transition_with_writer_tx(
            tx,
            &mut writer,
            true,
            &queue.command.agent_id,
            &queue.command.audit_events,
            &[],
            queue.command.fault,
            super::PostCommitEffects {
                briefs: queue.command.brief_evidence.clone(),
                ..Default::default()
            },
        )
    }

    #[cfg(test)]
    pub(crate) fn commit_prepared_transition(
        &self,
        prepared: &PreparedInputTransition,
    ) -> Result<InputMutationExecution<TransitionCommit>> {
        let scope = self
            .input_scope
            .as_ref()
            .context("prepared input transition requires an explicit reserved scope")?;
        anyhow::ensure!(
            prepared.primary_scope == *scope
                && prepared.descriptor.scopes().contains(scope)
                && prepared.command.agent_id() == scope.agent_id,
            "prepared input transition scope differs from its repository"
        );
        self.commit_prepared_transition_with_work_request(
            prepared,
            &crate::runtime_db::work_snapshot::WorkDomainLoadRequest {
                capture: crate::runtime::resident_work::WorkCaptureRequest::current(),
                record_limit: 65_536,
                byte_limit: 64 * 1024 * 1024,
            },
        )
    }

    #[cfg(test)]
    pub(crate) fn commit_prepared_transition_with_work_request(
        &self,
        prepared: &PreparedInputTransition,
        work_request: &crate::runtime_db::work_snapshot::WorkDomainLoadRequest,
    ) -> Result<InputMutationExecution<TransitionCommit>> {
        let ledger = std::sync::Arc::new(
            crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger::new(
                crate::config::StateMemoryLimits::default(),
            )?,
        );
        self.commit_prepared_transition_with_work_request_and_memory_budget(
            prepared,
            work_request,
            &ledger,
            &crate::runtime_db::task_snapshot::TaskDomainLoadRequest {
                recovery_at: None,
                query: Default::default(),
                capture: crate::runtime::resident_task::TaskCaptureRequest::current(),
                record_limit: work_request.record_limit,
                byte_limit: work_request.byte_limit,
            },
        )
    }

    /// Real Host ledger observes transaction-owned memory. Candidate observation
    /// does not consume History limits; this TX uses one combined acquisition cap.
    pub(crate) fn commit_prepared_transition_with_work_request_and_memory_budget(
        &self,
        prepared: &PreparedInputTransition,
        work_request: &crate::runtime_db::work_snapshot::WorkDomainLoadRequest,
        memory_ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        task_request: &crate::runtime_db::task_snapshot::TaskDomainLoadRequest,
    ) -> Result<InputMutationExecution<TransitionCommit>> {
        self.commit_prepared_transition_with_domain_requests(
            prepared,
            work_request,
            memory_ledger,
            task_request,
            &timer_writes::default_request(work_request),
        )
    }

    /// The original owner keeps its witness and frozen capsule across named
    /// Task preparation. This never retries OCC or an uncertain business write.
    pub(crate) fn commit_prepared_transition_with_task_preparation(
        &self,
        prepared: &PreparedInputTransition,
        work_request: &crate::runtime_db::work_snapshot::WorkDomainLoadRequest,
        memory_ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        task_request: &crate::runtime_db::task_snapshot::TaskDomainLoadRequest,
        task_bases: &mut PreparedTaskBaselines,
    ) -> Result<InputMutationExecution<TransitionCommit>> {
        self.commit_prepared_transition_with_task_domains_and_preparation(
            prepared,
            work_request,
            memory_ledger,
            task_request,
            &timer_writes::default_request(work_request),
            task_bases,
        )
    }
    pub(crate) fn commit_prepared_transition_with_domain_requests(
        &self,
        prepared: &PreparedInputTransition,
        work_request: &crate::runtime_db::work_snapshot::WorkDomainLoadRequest,
        memory_ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        task_request: &crate::runtime_db::task_snapshot::TaskDomainLoadRequest,
        scheduling_request: &crate::runtime_db::scheduling_snapshot::SchedulingDomainLoadRequest,
    ) -> Result<InputMutationExecution<TransitionCommit>> {
        let mut task_bases = PreparedTaskBaselines::default();
        self.commit_prepared_transition_with_task_domains_and_preparation(
            prepared,
            work_request,
            memory_ledger,
            task_request,
            scheduling_request,
            &mut task_bases,
        )
    }

    fn commit_prepared_transition_with_task_domains_and_preparation(
        &self,
        prepared: &PreparedInputTransition,
        work_request: &crate::runtime_db::work_snapshot::WorkDomainLoadRequest,
        memory_ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        task_request: &crate::runtime_db::task_snapshot::TaskDomainLoadRequest,
        scheduling_request: &crate::runtime_db::scheduling_snapshot::SchedulingDomainLoadRequest,
        task_bases: &mut PreparedTaskBaselines,
    ) -> Result<InputMutationExecution<TransitionCommit>> {
        let attempts = prepared.descriptor.scopes().len().saturating_mul(3).max(3);
        for attempt in 0..attempts {
            let result = self.commit_prepared_transition_with_domains_and_input_query(
                prepared,
                work_request,
                memory_ledger,
                task_request,
                scheduling_request,
                None,
                None,
                Some(task_bases),
            );
            let error = match result {
                Ok(execution) => return Ok(execution),
                Err(error) => error,
            };
            let Some(stale) =
                error.downcast_ref::<crate::runtime_db::task_snapshot::TaskWriteBaselineStale>()
            else {
                return Err(error);
            };
            if attempt + 1 == attempts {
                tracing::warn!(
                    target: "holon::runtime_db::transitions::prepared_input",
                    reader_reprepare_exhausted = true,
                    attempts,
                    agent_id = %stale.scope.agent_id,
                    command_nonce = %prepared.descriptor.command_nonce(),
                    "Task write baseline reprepare attempts exhausted"
                );
                return Err(error);
            }
            if let Err(preparation) = task_bases.reprepare(self.db, stale, memory_ledger) {
                tracing::warn!(
                    target: "holon::runtime_db::transitions::prepared_input",
                    reader_reprepare_failed = true,
                    attempts = attempt + 1,
                    agent_id = %stale.scope.agent_id,
                    error = %preparation,
                    "Task write baseline reprepare failed"
                );
                // The failed business preflight is still definitely uncommitted;
                // a qualification attempt cannot change its original certainty.
                return Err(
                    error.context(format!("Task baseline preparation failed: {preparation:#}"))
                );
            }
        }
        unreachable!("bounded Task preparation returns its last original attempt")
    }

    #[cfg(test)]
    pub(crate) fn commit_prepared_transition_with_input_query(
        &self,
        prepared: &PreparedInputTransition,
        work_request: &crate::runtime_db::work_snapshot::WorkDomainLoadRequest,
        memory_ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        task_request: &crate::runtime_db::task_snapshot::TaskDomainLoadRequest,
        input_query_source: Option<
            &crate::runtime::resident_input_evidence::OriginalInputQuerySource,
        >,
        current_query_source: Option<
            &std::sync::Arc<crate::runtime_db::current_query::CurrentQuerySource>,
        >,
    ) -> Result<InputMutationExecution<TransitionCommit>> {
        self.commit_prepared_transition_with_domains_and_input_query(
            prepared,
            work_request,
            memory_ledger,
            task_request,
            &timer_writes::default_request(work_request),
            input_query_source,
            current_query_source,
            None,
        )
    }

    pub(crate) fn commit_prepared_transition_with_input_query_and_task_bases(
        &self,
        prepared: &PreparedInputTransition,
        work_request: &crate::runtime_db::work_snapshot::WorkDomainLoadRequest,
        memory_ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        task_request: &crate::runtime_db::task_snapshot::TaskDomainLoadRequest,
        input_query_source: Option<
            &crate::runtime::resident_input_evidence::OriginalInputQuerySource,
        >,
        current_query_source: Option<
            &std::sync::Arc<crate::runtime_db::current_query::CurrentQuerySource>,
        >,
        task_bases: &PreparedTaskBaselines,
    ) -> Result<InputMutationExecution<TransitionCommit>> {
        self.commit_prepared_transition_with_domains_and_input_query(
            prepared,
            work_request,
            memory_ledger,
            task_request,
            &timer_writes::default_request(work_request),
            input_query_source,
            current_query_source,
            Some(task_bases),
        )
    }

    #[inline(never)]
    fn preflight_validate_tx<'tx, 'connection>(
        tx: &'tx Transaction<'connection>,
        prepared: &PreparedInputTransition,
        scope: &'tx InputEvidenceScope,
        work_request: &crate::runtime_db::work_snapshot::WorkDomainLoadRequest,
        memory_ledger: &'tx crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
    ) -> Result<PreparedTransitionValidation<'tx>> {
        if prepared.original_child_terminal().is_some() {
            child_terminal::preflight_current_entry_tx(prepared)?;
        } else if prepared.original_child_monitor_binding().is_some() {
            child_binding::preflight_current_entry_tx(tx, prepared)?;
        } else if prepared.original_child_running().is_some() {
            child_running::preflight_current_entry_tx(tx, prepared)?;
        }
        // Current authorization precedes replay; OCC and canonical aliases
        // follow it. A later current version never invalidates exact replay.
        for reserved_scope in prepared.descriptor.scopes() {
            // An already accepted exact receipt may be replayed during
            // retirement. A missing receipt still needs typed admission.
            if reserved_scope == scope {
                crate::runtime_db::input_evidence_snapshot::require_original_input_recovery_scope(
                    tx,
                    reserved_scope,
                )?;
            } else if prepared.task_stop_child_scope() == Some(reserved_scope) {
                let InputTransitionCommand::Task(task) = prepared.command.as_ref() else {
                    unreachable!()
                };
                task_stop::validate_child_readonly_tx(
                    tx,
                    task.stop_intent.as_ref().expect("Stop child scope"),
                )?;
            } else if prepared.task_deletion_scope() == Some(reserved_scope) {
                // Same original child may already be Deleted at exact replay;
                // no new write is allowed without its frozen pre-State below.
                let _ = task_child_identity_tx(tx, reserved_scope)?;
            } else if prepared.original_child_terminal().is_some() {
                child_terminal::validate_reserved_scope(prepared, reserved_scope)?;
            } else if prepared.supervised_parent_scope() == Some(reserved_scope) {
                PreparedInputTransition::validate_supervised_parent_writer_scope_tx(
                    tx,
                    prepared,
                    reserved_scope,
                )?;
            } else if prepared.message_wait_scope() == Some(reserved_scope) {
                if prepared.persists_receipt
                    && lookup_input_mutation_receipt_tx(tx, &prepared.descriptor)?.is_some()
                {
                    crate::runtime_db::input_evidence_snapshot::require_original_input_recovery_scope(tx, reserved_scope)?;
                } else {
                    crate::runtime_db::input_evidence_writes::validate_input_evidence_scope_tx(
                        tx,
                        reserved_scope,
                        &reserved_scope.agent_id,
                    )?;
                }
            } else {
                crate::runtime_db::input_evidence_writes::validate_readonly_input_reservation_tx(
                    tx,
                    reserved_scope,
                )?;
            }
        }
        prepared.validate_primary_namespace()?;
        if prepared.persists_receipt {
            if let Some(receipt) = lookup_input_mutation_receipt_tx(tx, &prepared.descriptor)? {
                return Ok(PreparedTransitionValidation::Replayed {
                    receipt: Box::new(receipt),
                });
            }
        }
        prepared.validate_inactive_queue_execution_binding_tx(tx, scope)?;
        if let InputTransitionCommand::Queue(queue) = prepared.command.as_ref() {
            if let Some(fence) = queue.terminal_settlement_fence.as_deref() {
                fence.validate_tx(tx, scope, &queue.command)?;
            }
        }
        // Exact replay above is legal after later dispatches. A new claim
        // or StartedTurn must first finish the prior actual phase.
        if matches!(prepared.command.as_ref(),InputTransitionCommand::Queue(queue)
            if queue.command.operation == QueueOperation::Claim)
            || matches!(
                prepared.command.as_ref(),
                InputTransitionCommand::Posture {
                    started_turn: Some(_),
                    ..
                }
            )
        {
            crate::runtime_db::dispatch_memory::validate_new_dispatch_tx(tx, scope)?;
        }
        if let InputTransitionCommand::Posture {
            started_turn: Some(turn),
            ..
        } = prepared.command.as_ref()
        {
            if let Some(source) = turn
                .trigger
                .as_ref()
                .and_then(|trigger| trigger.message_id.as_deref())
            {
                let assignment: Option<(bool,bool)> = rusqlite::OptionalExtension::optional(tx.query_row(
                    "SELECT COALESCE(t.agent_id=?1 AND json_extract(t.payload_json,'$.agent_id')=?1,0),t.turn_id IS NOT ?3 AND json_type(t.payload_json,'$.terminal') IS NOT 'object' FROM conversation_input_assignments a LEFT JOIN turn_records t ON t.turn_id=a.turn_id WHERE a.agent_id=?1 AND a.message_id=?2",
                    rusqlite::params![scope.agent_id,source,turn.turn_id],|r|Ok((r.get(0)?,r.get(1)?)),
                ))?;
                if let Some((owned, historical_open)) = assignment {
                    anyhow::ensure!(owned, "historical assignment Turn owner differs");
                    anyhow::ensure!(
                        !historical_open || prepared.original_dispatch_claim.is_some(),
                        crate::runtime::started_dispatch::StartedDispatchConflict(
                            "historical assignment requires an original live dispatch claim"
                        )
                    );
                }
            }
        }
        prepared.validate_primary_targets_tx(tx)?;
        let memory_budget = prepared
            .memory
            .as_ref()
            .map(|memory| {
                crate::runtime_db::dispatch_memory::DispatchMemoryTransactionBudget::prepare_tx(
                    tx,
                    memory,
                    work_request,
                    memory_ledger,
                )
            })
            .transpose()?;
        if let Some(claim) = &prepared.original_dispatch_claim {
            let InputTransitionCommand::Posture {
                command,
                started_turn: Some(turn),
                ..
            } = prepared.command.as_ref()
            else {
                anyhow::bail!("original claim has another business command");
            };
            claim.validate_posture_tx(tx, command, turn)?;
        }
        prepared.validate_memory_ending_tx(tx)?;
        let scope_read =
            crate::runtime_db::context_inputs::ContextDurableRead::new(tx, &scope.agent_id)
                .scope_read()?;
        let facts = scope_read.facts();
        let deleting = facts
            .identity
            .as_ref()
            .is_some_and(|identity| identity.status == crate::types::AgentRegistryStatus::Deleting);
        if matches!(prepared.command.as_ref(), InputTransitionCommand::Task(task) if task.stop_intent.is_some())
        {
            anyhow::ensure!(
                facts.identity.as_ref().is_some_and(
                    |identity| identity.status == crate::types::AgentRegistryStatus::Active
                ),
                "new TaskStop requires original Active identity"
            );
        }
        Ok(PreparedTransitionValidation::Ready(
            PreparedTransitionValidationContext {
                memory_budget,
                scope_read,
                deleting,
            },
        ))
    }

    #[inline(never)]
    fn preflight_task_products_tx<'tx, 'connection, 'command: 'tx>(
        tx: &'tx Transaction<'connection>,
        prepared: &'command PreparedInputTransition,
        scope: &'tx InputEvidenceScope,
        work_request: &crate::runtime_db::work_snapshot::WorkDomainLoadRequest,
        memory_ledger: &'tx crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        task_request: &'tx crate::runtime_db::task_snapshot::TaskDomainLoadRequest,
        scheduling_request: &crate::runtime_db::scheduling_snapshot::SchedulingDomainLoadRequest,
        deleting: bool,
        context: &mut PreparedTransitionContext<'tx, 'connection, 'command>,
        task_bases: Option<&PreparedTaskBaselines>,
    ) -> Result<()> {
        let PreparedTransitionContext {
            memory_budget,
            scheduling_transaction,
            supervised_parent_transaction,
            task_transaction,
            unchanged_live_task,
            stop_proof,
            work_proof,
            _producer_input: producer_input,
            cleanup,
            ..
        } = context;
        *scheduling_transaction = timer_writes::prepare_tx(
            tx,
            prepared,
            scope,
            scheduling_request,
            memory_ledger,
            memory_budget.as_mut(),
        )?;
        *supervised_parent_transaction = task_writes::prepare_supervised_parent_transaction_tx(
            tx,
            prepared,
            task_request,
            task_bases,
        )?;
        *unchanged_live_task = live_task::UnchangedLiveTask::prepare_tx(
            tx,
            prepared,
            scope,
            task_request,
            task_bases,
        )?;
        *task_transaction = if unchanged_live_task.is_some() {
            None
        } else {
            task_writes::prepare_task_transaction_tx(
                tx,
                prepared,
                scope,
                deleting,
                task_request,
                memory_ledger,
                task_bases,
            )?
        };
        if prepared.original_command_terminal().is_some() {
            let InputTransitionCommand::Task(command) = prepared.command.as_ref() else {
                unreachable!()
            };
            let tasks = task_transaction
                .as_ref()
                .context("Command terminal omitted W1 proof")?;
            tasks.validate_original_terminal_tx(tx, &command.command)?;
            command_terminal::validate_current_task_proof(prepared, tasks.task_write_proof())?;
        }
        if prepared.original_child_terminal().is_some() {
            let InputTransitionCommand::Task(command) = prepared.command.as_ref() else {
                unreachable!()
            };
            let tasks = task_transaction
                .as_ref()
                .context("child terminal omitted W1 proof")?;
            tasks.validate_original_terminal_tx(tx, &command.command)?;
            child_terminal::validate_current_task_proof(prepared, tasks.task_write_proof())?;
        }
        if prepared.original_child_monitor_binding().is_some() {
            child_binding::validate_task_proof(
                prepared,
                task_transaction
                    .as_ref()
                    .context("child binding omitted original Task proof")?
                    .task_write_proof(),
            )?;
        }
        if prepared.original_child_running().is_some() {
            child_running::validate_task_proof(
                prepared,
                task_transaction
                    .as_ref()
                    .context("Running omitted exact Task proof")?
                    .task_write_proof(),
            )?;
        }
        *stop_proof = if let InputTransitionCommand::Task(task) = prepared.command.as_ref() {
            if let Some(intent) = &task.stop_intent {
                let tasks = task_transaction
                    .as_ref()
                    .context("TaskStop omitted original Task proof")?;
                Some(crate::runtime_db::task_stop::prepare_task_stop_tx(
                    tx,
                    &prepared.descriptor,
                    intent,
                    tasks.task_write_proof(),
                )?)
            } else {
                None
            }
        } else {
            None
        };
        *work_proof = prepared.prepare_work_proof_tx(
            tx,
            scope,
            deleting,
            work_request,
            memory_budget.as_mut(),
            scheduling_transaction.as_ref(),
        )?;
        *producer_input = match child_terminal::prepare_input_view_tx(
            tx,
            prepared,
            task_transaction
                .as_ref()
                .map(|task| task.task_write_proof()),
        )? {
            Some(view) => Some(view),
            None => command_terminal::prepare_input_view_tx(
                tx,
                prepared,
                task_transaction
                    .as_ref()
                    .map(|task| task.task_write_proof()),
            )?,
        };
        *cleanup = if deleting && prepared.original_child_running().is_some() {
            Some(child_running::existing_input_projection_tx(
                tx,
                prepared,
                scope,
                task_transaction
                    .as_ref()
                    .context("Running omitted exact Input/Task proof")?
                    .task_write_proof(),
            )?)
        } else if deleting {
            Some(prepared.cleanup_proof_tx(
                tx,
                scope,
                work_proof.as_ref(),
                task_transaction.as_ref().and_then(|task| task.cleanup()),
                producer_input.as_ref(),
            )?)
        } else {
            None
        };
        Ok(())
    }

    #[inline(never)]
    fn preflight_memory_and_current_tx<'tx, 'connection, 'command: 'tx>(
        tx: &'tx Transaction<'connection>,
        prepared: &'command PreparedInputTransition,
        scope: &'tx InputEvidenceScope,
        memory_ledger: &'tx crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        input_query_source: Option<
            &'tx crate::runtime::resident_input_evidence::OriginalInputQuerySource,
        >,
        current_query_source: Option<
            &'tx std::sync::Arc<crate::runtime_db::current_query::CurrentQuerySource>,
        >,
        context: &mut PreparedTransitionContext<'tx, 'connection, 'command>,
    ) -> Result<()> {
        let PreparedTransitionContext {
            scope_read,
            work_proof,
            detached_memory,
            finish_memory,
            native_input,
            original_current,
            ..
        } = context;
        // Freeze the original memory baseline before any business write.
        // Its own phase cannot substitute for this whole command's receipt.
        *detached_memory = match &prepared.memory {
            Some(crate::runtime_db::dispatch_memory::DispatchMemoryIntent::Deferred {
                binding,
                frozen,
            }) => {
                let proof = work_proof
                    .as_ref()
                    .context("detached memory omitted Work preflight proof")?;
                let token = crate::runtime_db::dispatch_memory::prepare_detached_memory_tx(
                    tx,
                    proof,
                    &prepared.descriptor,
                    frozen,
                )?
                .context("detached memory has no actual StartedTurn")?;
                crate::runtime_db::dispatch_memory::validate_detached_binding(&token, binding)?;
                Some(token)
            }
            _ => None,
        };
        *finish_memory = match &prepared.memory {
            Some(crate::runtime_db::dispatch_memory::DispatchMemoryIntent::Finish {
                binding,
                frozen,
            }) => Some(
                crate::runtime_db::dispatch_memory::prepare_dispatch_memory_finish_tx(
                    tx, binding, frozen,
                )?,
            ),
            _ => None,
        };
        // Source may write Input before the main command; observe absence
        // before either phase, not after the first canonical writer.
        *native_input =
            crate::runtime_db::input_evidence_snapshot::native_birth::NativeInputWriteProof::prepare_with_scope_read_tx(
                tx,
                scope,
                Some(scope_read),
                |visit| native_input::visit_original(tx, prepared, visit),
            )?;
        if let Some(native) = native_input.as_mut() {
            native.bind_query_source(input_query_source, memory_ledger)?;
        }
        *original_current = if matches!(
            prepared.command.as_ref(),
            InputTransitionCommand::TaskResult(_)
        ) && prepared.memory.is_none()
        {
            // Task-result recovery without an attached memory write owns no
            // Current addresses. Do not read the Event log to make an empty ACK.
            None
        } else if native_input.is_some() {
            let mut current =
                crate::runtime_db::current_read_writes::OriginalCurrentWrites::prepare(
                    tx,
                    scope,
                    memory_ledger,
                    |visit| current_writes::visit_original(prepared, finish_memory.as_ref(), visit),
                )?;
            if let Some(current) = &mut current {
                current.bind_query_source(current_query_source)?;
                current_writes::prepare_generated(prepared, current)?;
            }
            current
        } else {
            None
        };
        Ok(())
    }

    #[inline(never)]
    fn materialize_transition_context<'tx, 'connection, 'command>(
        memory_budget: Option<crate::runtime_db::dispatch_memory::DispatchMemoryTransactionBudget>,
        scope_read: crate::runtime_db::context_inputs::ContextScopeRead<'tx>,
    ) -> Box<PreparedTransitionContext<'tx, 'connection, 'command>> {
        // Retire the boxed context's construction frame before preparing products.
        Box::new(PreparedTransitionContext {
            memory_budget,
            scope_read,
            scheduling_transaction: None,
            supervised_parent_transaction: None,
            task_transaction: None,
            unchanged_live_task: None,
            stop_proof: None,
            work_proof: None,
            _producer_input: None,
            cleanup: None,
            detached_memory: None,
            finish_memory: None,
            native_input: None,
            original_current: None,
        })
    }

    #[inline(never)]
    fn prepare_transition_preflight_tx<'tx, 'connection, 'command: 'tx>(
        tx: &'tx Transaction<'connection>,
        prepared: &'command PreparedInputTransition,
        scope: &'tx InputEvidenceScope,
        work_request: &crate::runtime_db::work_snapshot::WorkDomainLoadRequest,
        memory_ledger: &'tx crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        task_request: &'tx crate::runtime_db::task_snapshot::TaskDomainLoadRequest,
        scheduling_request: &crate::runtime_db::scheduling_snapshot::SchedulingDomainLoadRequest,
        input_query_source: Option<
            &'tx crate::runtime::resident_input_evidence::OriginalInputQuerySource,
        >,
        current_query_source: Option<
            &'tx std::sync::Arc<crate::runtime_db::current_query::CurrentQuerySource>,
        >,
        task_bases: Option<&PreparedTaskBaselines>,
    ) -> Result<PreparedTransitionPreflight<'tx, 'connection, 'command>> {
        let validation =
            Self::preflight_validate_tx(tx, prepared, scope, work_request, memory_ledger)?;
        let PreparedTransitionValidationContext {
            memory_budget,
            scope_read,
            deleting,
        } = match validation {
            PreparedTransitionValidation::Ready(context) => context,
            PreparedTransitionValidation::Replayed { receipt } => {
                return Ok(PreparedTransitionPreflight::Replayed { receipt });
            }
        };
        // Each construction stage releases its temporaries before the next one;
        // the original proofs themselves stay in this one heap-owned context.
        let mut context = Self::materialize_transition_context(memory_budget, scope_read);
        Self::preflight_task_products_tx(
            tx,
            prepared,
            scope,
            work_request,
            memory_ledger,
            task_request,
            scheduling_request,
            deleting,
            context.as_mut(),
            task_bases,
        )?;
        Self::preflight_memory_and_current_tx(
            tx,
            prepared,
            scope,
            memory_ledger,
            input_query_source,
            current_query_source,
            context.as_mut(),
        )?;
        Ok(PreparedTransitionPreflight::Ready(context))
    }

    // Keep the full State clone off the transaction callback's stack frame.
    // That frame is also live during the deep recovery preflight.
    #[inline(never)]
    fn project_final_work_pending(
        state: &AgentState,
        queue_pending: Option<usize>,
    ) -> Result<Option<Box<AgentState>>> {
        let Some(pending) = queue_pending.filter(|pending| *pending != state.pending) else {
            return Ok(None);
        };
        Ok(Some(Box::new(AgentState {
            pending,
            ..state.clone()
        })))
    }

    // Keep business writes and finalization off the stack while Task preflight decodes State.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn commit_preflighted_transition_tx<'tx, 'connection, 'command: 'tx>(
        &self,
        tx: &'tx Transaction<'connection>,
        prepared: &'command PreparedInputTransition,
        scope: &'tx InputEvidenceScope,
        mut preflight: Box<PreparedTransitionContext<'tx, 'connection, 'command>>,
        work_request: &crate::runtime_db::work_snapshot::WorkDomainLoadRequest,
        memory_ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        task_request: &crate::runtime_db::task_snapshot::TaskDomainLoadRequest,
        scheduling_request: &crate::runtime_db::scheduling_snapshot::SchedulingDomainLoadRequest,
        phases: Option<&WriteCallbackPhases>,
        measure_defer: bool,
        queue: Option<&PreparedQueueTransition>,
    ) -> Result<InputMutationExecution<TransitionCommit>> {
        let measure_queue = queue.is_some();
        if let Some(lane) = &prepared.work_command_lane {
            lane.validate(tx, &scope.agent_id)?;
        }
        let mark_write_upgrade = || {
            if let Some(phases) = phases {
                phases.mark_write_upgrade();
            }
        };
        let facts = preflight.scope_read.facts();
        let mut supervised_parent_applied = false;
        let mut inserted_stop = None;
        let child_source_phase = if prepared.original_child_terminal().is_some() {
            mark_write_upgrade();
            Some(
                preflight
                    .task_transaction
                    .as_mut()
                    .context("child Source omitted enclosing Task proof")?
                    .apply_original_child_source_tx(tx, prepared)?,
            )
        } else {
            None
        };
        let repository = RuntimeTransitionRepository {
            db: self.db,
            input_scope: Some(scope.clone()),
            cleanup_input: preflight.cleanup.as_ref(),
        };
        let business_dispatch_stage =
            measure_queue.then(|| attribution::QUEUE_INPUT_BUSINESS_DISPATCH.start());
        let (mut value, mut result) = match prepared.command.as_ref() {
            InputTransitionCommand::Audit {
                agent_id,
                events,
                fault,
            } => Self::commit_prepared_audit_tx(tx, agent_id, events, *fault)?,
            InputTransitionCommand::ExternalTrigger(_)
            | InputTransitionCommand::TaskStatusMetadata(_)
            | InputTransitionCommand::TaskStopProgress(_)
            | InputTransitionCommand::TaskStopContinuation(_) => {
                unreachable!("focused metadata phase dispatched above")
            }
            InputTransitionCommand::Posture {
                command,
                started_turn,
                abort_intent,
            } => {
                if let Some(intent) = abort_intent {
                    super::super::current_run_abort::persist_intent_tx(
                        tx,
                        intent,
                        &command.agent_state,
                    )?;
                }
                (
                    repository.commit_agent_posture_tx(tx, command, started_turn.as_ref())?,
                    InputMutationResult::Transition,
                )
            }
            InputTransitionCommand::Terminal(command) => (
                repository.commit_prepared_terminal_tx(
                    tx,
                    command,
                    prepared.ended_memory.is_some(),
                )?,
                InputMutationResult::Transition,
            ),
            InputTransitionCommand::Timer(timer) => timer.execute_tx(
                tx,
                self.db,
                preflight
                    .scheduling_transaction
                    .as_ref()
                    .context("Timer omitted its Scheduling transaction")?,
                scope,
                work_request,
                task_request,
                memory_ledger,
                preflight.memory_budget.as_mut(),
            )?,
            InputTransitionCommand::LiveInputAttachment(command) => {
                let allowed = preflight
                    .task_transaction
                    .as_ref()
                    .map(|tasks| tasks.allowed_keys())
                    .or_else(|| {
                        preflight
                            .unchanged_live_task
                            .as_ref()
                            .map(|proof| proof.allowed_keys())
                    })
                    .context("live attachment omitted Task proof")?;
                (
                    repository.commit_live_input_attachment_tx(
                        tx,
                        Some(scope),
                        command,
                        Some(allowed),
                        Some(memory_ledger),
                    )?,
                    InputMutationResult::Transition,
                )
            }
            InputTransitionCommand::LiveInputRecovery(command) => {
                let allowed = preflight
                    .task_transaction
                    .as_ref()
                    .map(|tasks| tasks.allowed_keys())
                    .or_else(|| {
                        preflight
                            .unchanged_live_task
                            .as_ref()
                            .map(|proof| proof.allowed_keys())
                    })
                    .context("live recovery omitted Task proof")?;
                (
                    repository.commit_live_input_recovery_tx(
                        tx,
                        Some(scope),
                        &command.expected_attempt,
                        &command.expected_turn,
                        &command.predecessor,
                        &command.audit_event_id,
                        command.fault,
                        Some(allowed),
                    )?,
                    InputMutationResult::Transition,
                )
            }
            InputTransitionCommand::ContextBudgetStopRecovery {
                agent_id,
                protocol,
                audit_events,
            } => {
                let (value, outcome) = repository.commit_execution_protocol_recovery_plan_tx(
                    tx,
                    agent_id,
                    Some(scope),
                    &protocol.commands,
                    audit_events,
                    None,
                )?;
                (
                    value,
                    InputMutationResult::ContextBudgetStopRecovery { outcome },
                )
            }
            InputTransitionCommand::ProviderResultHandoff(command) => {
                let allowed = preflight
                    .task_transaction
                    .as_ref()
                    .map(|tasks| tasks.allowed_keys())
                    .or_else(|| {
                        preflight
                            .unchanged_live_task
                            .as_ref()
                            .map(|proof| proof.allowed_keys())
                    })
                    .context("provider handoff omitted Task proof")?;
                (
                    repository.commit_provider_result_handoff_tx(
                        tx,
                        Some(scope),
                        &command.expected_attempt,
                        &command.expected_turn,
                        command.at,
                        &command.audit_event_id,
                        command.fault,
                        Some(allowed),
                    )?,
                    InputMutationResult::Transition,
                )
            }
            InputTransitionCommand::TaskResult(_) => {
                let mut timer =
                    measure_defer.then(|| attribution::TASK_RESULT_DEFER_RESULT.start());
                let (value, result) = Self::commit_prepared_task_result_tx(
                    preflight
                        .task_transaction
                        .as_mut()
                        .context("TaskResult omitted its original proof")?,
                )?;
                if let Some(timer) = &mut timer {
                    timer.rows(value.effects.task_write_keys.len());
                }
                (value, result)
            }
            InputTransitionCommand::Task(task) => {
                let pending = preflight
                    .task_transaction
                    .as_mut()
                    .and_then(|tasks| tasks.take_result());
                if let Some(creation) = &task.original_command_creation {
                    anyhow::ensure!(creation.scope() == scope, "Command creation scope changed");
                    creation.write_tx(tx)?;
                }
                let existing_binding = prepared
                    .original_child_monitor_binding()
                    .map(|_| {
                        child_binding::existing_write_proof_tx(
                            tx,
                            prepared,
                            preflight
                                .task_transaction
                                .as_ref()
                                .context("child binding omitted Task proof")?
                                .task_write_proof(),
                        )
                    })
                    .transpose()?;
                let existing_running = prepared
                    .original_child_running()
                    .map(|_| {
                        child_running::existing_write_proof_tx(
                            tx,
                            prepared,
                            preflight
                                .task_transaction
                                .as_ref()
                                .context("Running omitted Task proof")?
                                .task_write_proof(),
                        )
                    })
                    .transpose()?;
                let child_write = match (&existing_binding, &existing_running) {
                    (Some(proof), None) => Some(OriginalChildTaskWriteProof::Binding(proof)),
                    (None, Some(proof)) => Some(OriginalChildTaskWriteProof::Running(proof)),
                    (None, None) => None,
                    _ => anyhow::bail!("Task combined independent original producer proofs"),
                };
                let (mut value, deletion) = repository.commit_task_at_with_task_results_tx(
                    tx,
                    &task.command,
                    &task.execution_protocol,
                    task.synchronize_execution_protocol,
                    prepared.descriptor.prepared_at(),
                    task.child.as_ref().map(|child| child.deletion_id.as_str()),
                    pending,
                    preflight
                        .task_transaction
                        .as_ref()
                        .and_then(|tasks| tasks.cleanup()),
                    preflight.stop_proof.as_ref(),
                    child_write,
                )?;
                if let Some(deletion) = &deletion {
                    let child = task
                        .child
                        .as_ref()
                        .context("Task deletion omitted original scope")?;
                    let actual_identity = task_child_identity_tx(tx, &child.scope)?;
                    let payload: String = tx.query_row(
                        "SELECT payload_json FROM agent_deletion_jobs WHERE agent_id=?1",
                        [&child.scope.agent_id],
                        |row| row.get(0),
                    )?;
                    let actual_job: crate::types::AgentDeletionJob =
                        serde_json::from_str(&payload)?;
                    anyhow::ensure!(
                        actual_identity == deletion.identity && actual_job == deletion.job,
                        "Task deletion ACK differs from actual canonical metadata"
                    );
                }
                let stop = if let Some(proof) = &preflight.stop_proof {
                    let (record, observation) =
                        crate::runtime_db::task_stop::insert_task_stop_with_observation_ack_tx(
                            proof,
                            &task.command.task,
                        )?;
                    value.applied = true;
                    inserted_stop = Some(observation);
                    Some(record.receipt_binding())
                } else {
                    None
                };
                let result = if let Some(original) = &task.original_command_terminal {
                    anyhow::ensure!(
                        deletion.is_none() && stop.is_none(),
                        "Command producer combined another lifecycle facet"
                    );
                    command_terminal::current_ack(original, &value)?
                } else {
                    InputMutationResult::Task {
                        task_id: task.command.task.id.clone(),
                        deletion: deletion.map(Box::new),
                        stop,
                    }
                };
                (value, result)
            }
            InputTransitionCommand::Work {
                command,
                execution_protocol,
                synchronize_execution_protocol,
            } => (
                repository.commit_work_item_tx(
                    tx,
                    command,
                    execution_protocol,
                    *synchronize_execution_protocol,
                )?,
                InputMutationResult::Transition,
            ),
            InputTransitionCommand::Focus {
                command,
                execution_protocol,
                synchronize_execution_protocol,
                completion_tool_execution,
            } => (
                repository.commit_work_item_focus_tx(
                    tx,
                    command,
                    execution_protocol,
                    *synchronize_execution_protocol,
                    completion_tool_execution.as_ref(),
                )?,
                InputMutationResult::Transition,
            ),
            InputTransitionCommand::Wait {
                command,
                execution_protocol,
                task_expectation,
            } => (
                repository.commit_wait_tx(
                    tx,
                    command,
                    execution_protocol,
                    task_expectation.as_ref(),
                )?,
                InputMutationResult::Transition,
            ),
            InputTransitionCommand::Queue(queue) => {
                if let Some(source) = &queue.claim_source {
                    let QueueMutation::Consume(record) = &queue.command.mutation else {
                        anyhow::bail!("prepared claim source requires queue consumption");
                    };
                    anyhow::ensure!(
                        queue.command.operation == QueueOperation::Claim
                            || (queue.command.operation == QueueOperation::Interject
                                && source.selection.plain_delivery_reason.is_none()
                                && source.selection.prior_plain_delivery.is_none()
                                && holon_scheduler::activation::is_operator_interjection_message(
                                    &source.message,
                                )),
                        "prepared source does not authorize this queue operation",
                    );
                    source.validate_tx(tx, scope, record)?;
                }
                let apply = if let Some(admission) = &queue.supervised_invocation {
                    match super::supervised_invocation::prepare_admission_tx(
                        tx,
                        &queue.command,
                        &admission.parent_task,
                        admission.child_incarnation,
                    )? {
                        Some(task) => {
                            mark_write_upgrade();
                            let _business = WriteCallbackPhase::QueueBusiness.start(phases);
                            upsert_task_tx(tx, &task)?;
                            supervised_parent_applied = true;
                            true
                        }
                        None => false,
                    }
                } else {
                    true
                };
                let mut stopped_pause_ack = None;
                if let Some(frozen) = &queue.stopped_provider_pause {
                    frozen.require_original_ack_shape_tx(tx, queue)?;
                    mark_write_upgrade();
                    let _business = WriteCallbackPhase::QueueBusiness.start(phases);
                    acknowledge_frozen_stopped_provider_pause_tx(tx, frozen)?;
                    // The frozen ACK never enters the generic queue writer:
                    // repeating the Stop-owned terminal Upsert is Idempotent
                    // there and would drop the frozen Brief/Audit evidence.
                    // Only that original Brief/Audit commits; the Stop-owned
                    // Queue, Turn, attempt and AgentState stay untouched.
                    stopped_pause_ack =
                        Some(repository.commit_prepared_stopped_pause_tx(tx, scope, queue)?);
                }
                let value = if let Some(ack) = stopped_pause_ack {
                    ack
                } else if apply {
                    let message_wait_budget = match queue.delivery.as_ref() {
                        Some(_) => Some(
                            crate::runtime_db::agent_message_delivery::MessageWaitTaskWriteBudget {
                                owner_scope: queue.message_wait_scope.clone(),
                                request: task_request,
                                ledger: memory_ledger,
                                memory: preflight.memory_budget.as_mut(),
                            },
                        ),
                        None => None,
                    };
                    repository.commit_queue_transaction_full_with_task_results_tx(
                        tx,
                        &queue.command,
                        &queue.execution_protocol,
                        queue.wait_transition.as_ref(),
                        queue.task_expectation.as_ref(),
                        queue.completion.as_ref(),
                        queue.wait_registration.as_ref(),
                        &queue.terminal_tool_executions,
                        &queue.extra_wait_conditions,
                        queue.delivery.as_ref(),
                        DeliverySynchronization::Required,
                        queue.timer_wake_claim.as_ref(),
                        queue.task_result_settlement.as_ref(),
                        preflight
                            .task_transaction
                            .as_mut()
                            .and_then(|tasks| tasks.take_result()),
                        message_wait_budget,
                        queue.claim_source.as_deref(),
                        phases,
                    )?
                } else {
                    TransitionCommit::default()
                };
                let result = if let Some(admission) = &queue.supervised_invocation {
                    let [message] = queue.command.message_evidence.as_slice() else {
                        anyhow::bail!("supervised invocation omitted its original source");
                    };
                    InputMutationResult::SupervisedInvocationAdmission {
                        ack: Box::new(
                            super::super::input_mutation_receipts::SupervisedInvocationAdmissionAck {
                                parent_scope: admission.parent_scope.clone(),
                                parent_task_id: admission.parent_task.id.clone(),
                                child_scope: scope.clone(),
                                source_message_id: message.id.clone(),
                                source_turn_id: message.turn_id.clone(),
                            },
                        ),
                    }
                } else {
                    InputMutationResult::Transition
                };
                (value, result)
            }
            InputTransitionCommand::QueueHeadNoProgress {
                command,
                prepared_at,
                audit_event_id,
            } => {
                let original = repository.commit_queue_head_no_progress_tx(
                    tx,
                    command,
                    *prepared_at,
                    audit_event_id,
                )?;
                match original {
                    Some(original) => (
                        original.commit,
                        InputMutationResult::QueueHeadNoProgress {
                            outcome: Some(original.outcome),
                        },
                    ),
                    None => (
                        TransitionCommit::default(),
                        InputMutationResult::QueueHeadNoProgress { outcome: None },
                    ),
                }
            }
        };
        drop(business_dispatch_stage);
        let _settle_finalization = WriteCallbackPhase::QueueFinalize.start(phases);
        let _queue_finalization =
            measure_queue.then(|| attribution::QUEUE_INPUT_FINALIZATION.start());
        // A State candidate owns control changes. Project pending from the
        // Queue after the complete business transition, before finalizers
        // validate the result and the owner receives its ACK.
        let queue_pending = {
            let _phase = WriteCallbackPhase::QueueFinalizePending.start(phases);
            (value.effects.changes_queue() || value.effects.agent_state.is_some())
                .then(|| crate::runtime_db::current_query::pending_queue_count(tx, &scope.agent_id))
                .transpose()?
        };
        if let (Some(state), Some(pending)) = (&mut value.effects.agent_state, queue_pending) {
            state.record.pending = pending;
        }

        // Business SQL and its exact count/State epilogue are complete.
        // Qualify only the actual final Work/Wait/Frame footprint and actual
        // D3 Result writes, once, before the whole-transaction receipt.
        let actual_work = prepared.actual_work_keys(&value.effects);
        if let Some(budget) = &mut preflight.memory_budget {
            let _phase = WriteCallbackPhase::QueueFinalizeMemoryBudget.start(phases);
            let _stage = measure_queue.then(|| attribution::QUEUE_FINALIZER_MEMORY_BUDGET.start());
            budget.before_finalizer_tx(tx)?;
        }
        let final_request = preflight
            .memory_budget
            .as_ref()
            .map(|budget| budget.work_request(work_request))
            .transpose()?
            .unwrap_or_else(|| work_request.clone());
        let projected_work_state;
        let mut final_memory_work = None;
        if let Some(proof) = &preflight.work_proof {
            let _phase = WriteCallbackPhase::QueueFinalizeWork.start(phases);
            let actual = &actual_work;
            let result_briefs = value
                .effects
                .briefs
                .iter()
                .filter(|brief| brief.kind == crate::types::BriefKind::Result)
                .map(|brief| brief.id.clone())
                .collect();
            // The Work finalizer checks this ACK against canonical SQL in
            // the same transaction. Without a State write, reuse the
            // original observation instead of decoding it a second time.
            let final_state = value
                .effects
                .agent_state
                .as_ref()
                .map(|state| state.record.as_ref())
                .or(facts.state.as_deref())
                .context("Work finalizer requires actual final State")?;
            projected_work_state = Self::project_final_work_pending(final_state, queue_pending)?;
            let final_state = projected_work_state.as_deref().unwrap_or(final_state);
            mark_write_upgrade();
            let work = if preflight.finish_memory.is_some() {
                let (facts, view) = {
                    let _stage =
                        measure_queue.then(|| attribution::WORK_FINALIZER_REGISTER.start());
                    crate::runtime_db::work_snapshot::register_work_writes_with_view_tx(
                        tx,
                        proof,
                        actual,
                        &result_briefs,
                        final_state,
                        &final_request,
                    )?
                };
                // The Work finalizer compared this exact State to canonical
                // SQL. Neither memory membership branch writes State.
                final_memory_work = Some((view, final_state));
                facts
            } else {
                {
                    let _stage =
                        measure_queue.then(|| attribution::WORK_FINALIZER_REGISTER.start());
                    crate::runtime_db::work_snapshot::register_work_writes_tx(
                        tx,
                        proof,
                        actual,
                        &result_briefs,
                        final_state,
                        &final_request,
                    )?
                }
            };
            value.effects.work_input_preparation = Some(WorkInputPreparation {
                scope: scope.clone(),
                work_revision: work.delta.revision,
                owning_roots: work.owning_input_roots,
                completion_heads: work
                    .delta
                    .coverage
                    .latest_results
                    .iter()
                    .filter_map(|(id, head)| head.clone().map(|head| (id.clone(), head)))
                    .collect(),
            });
            value.effects.work_delta = Some(work.delta);
        }
        let mut memory_refs = BTreeSet::new();
        let _dispatch_memory_phase = (prepared.memory.is_some()
            || preflight.detached_memory.is_some()
            || preflight.finish_memory.is_some())
        .then(|| WriteCallbackPhase::QueueFinalizeDispatchMemory.start(phases));
        if let Some(crate::runtime_db::dispatch_memory::DispatchMemoryIntent::Started { start }) =
            &prepared.memory
        {
            mark_write_upgrade();
            crate::runtime_db::dispatch_memory::install_dispatch_memory_start_tx(
                tx,
                start,
                &prepared.descriptor,
            )?;
            memory_refs.extend(start.input_roots());
        }
        if let Some(token) = preflight.detached_memory {
            // A business no-op needs no new deferred responsibility, but its
            // original whole receipt is still committed below.
            if !actual_work.is_empty() {
                let mut refs = prepared
                    .memory
                    .as_ref()
                    .expect("prepared memory")
                    .input_roots();
                if let Some(p) = &value.effects.work_input_preparation {
                    refs.extend(p.owning_roots.iter().cloned());
                }
                use crate::runtime::resident_input_evidence::{
                    InputEvidenceFamily as Family, InputEvidenceKey as Key,
                };
                refs.extend(
                    value
                        .effects
                        .messages
                        .iter()
                        .map(|v| Key::new(Family::Message, &v.id)),
                );
                refs.extend(
                    value
                        .effects
                        .turns
                        .iter()
                        .map(|v| Key::new(Family::Turn, &v.turn_id)),
                );
                refs.extend(
                    value
                        .effects
                        .tool_executions
                        .iter()
                        .map(|v| Key::new(Family::ToolExecution, &v.id)),
                );
                refs.extend(
                    value
                        .effects
                        .briefs
                        .iter()
                        .map(|v| Key::new(Family::Brief, &v.id)),
                );
                refs.extend(
                    value
                        .effects
                        .transcript_entries
                        .iter()
                        .map(|v| Key::new(Family::Transcript, &v.id)),
                );
                if let Some(budget) = &mut preflight.memory_budget {
                    budget.detached_member(&actual_work, &refs, &prepared.descriptor)?;
                }
                mark_write_upgrade();
                let record = crate::runtime_db::dispatch_memory::record_detached_memory_tx(
                    token,
                    actual_work,
                    refs,
                )?;
                memory_refs.extend(record.input_roots());
            }
        }
        if let Some(token) = preflight.finish_memory {
            let (work, state) = final_memory_work
                .context("memory finish omitted exact final Work view and State")?;
            let final_work = preflight
                .memory_budget
                .as_mut()
                .context("memory finish omitted original transaction budget")?
                .capture_final_work(tx, &work, state)?;
            mark_write_upgrade();
            let memory = crate::runtime_db::dispatch_memory::finish_dispatch_memory_tx(
                token,
                state,
                final_work,
                work_request,
                queue.and(value.effects.execution_protocol.as_ref()),
            )?;
            if let Some(final_state) = memory.effects.agent_state {
                if let Some(outer_state) = &mut value.effects.agent_state {
                    outer_state.record = final_state.record;
                } else {
                    value.effects.agent_state = Some(final_state);
                }
            }
            value
                .effects
                .context_episodes
                .extend(memory.effects.context_episodes);
            value
                .effects
                .audit_events
                .extend(memory.effects.audit_events);
            value.effects.notify_memory_index |= memory.effects.notify_memory_index;
            value.effects.notify_scheduler |= memory.effects.notify_scheduler;
            value.applied |= memory.applied;
        }
        drop(_dispatch_memory_phase);
        let _ = task_request;
        if let Some(unchanged) = preflight.unchanged_live_task.take() {
            unchanged.finish(&mut value)?;
        }
        if let Some(tasks) = preflight.task_transaction {
            let _phase = WriteCallbackPhase::QueueFinalizeTask.start(phases);
            mark_write_upgrade();
            let _defer_finalization =
                measure_defer.then(|| attribution::TASK_RESULT_DEFER_FINALIZATION.start());
            if prepared.original_child_terminal().is_some() {
                tasks.finish_original_child(tx, &mut value, memory_ledger)?;
            } else {
                match inserted_stop.as_ref() {
                    Some(observation) => tasks.finish_with_stop_observation(
                        tx,
                        &mut value,
                        memory_ledger,
                        observation,
                    )?,
                    None => tasks.finish(tx, &mut value, memory_ledger)?,
                }
            }
        }
        if let Some(phase) = child_source_phase {
            let deletion = match result {
                InputMutationResult::Task { deletion, .. } => deletion,
                _ => anyhow::bail!("child Task ACK placeholder changed"),
            };
            result = child_terminal::finish_related_tx(tx, prepared, phase, &mut value, deletion)?;
            // The original Task may be a no-op while this compound phase
            // still writes its source, related heads and mandatory receipt.
            let InputTransitionCommand::Task(task) = prepared.command.as_ref() else {
                unreachable!()
            };
            value.effects.fault = task.command.fault;
        }
        if let Some(scheduling) = preflight.scheduling_transaction {
            let _phase = WriteCallbackPhase::QueueFinalizeScheduling.start(phases);
            mark_write_upgrade();
            scheduling.finish(
                tx,
                &mut value,
                queue_pending,
                scheduling_request,
                preflight.memory_budget.as_mut(),
            )?;
        }
        if let Some(current) = preflight.original_current {
            let _phase = WriteCallbackPhase::QueueFinalizeCurrent.start(phases);
            value.effects.current_read_writes = Some(
                current
                    .finish_with_audit_acks(&value.effects.audit_events, |visit| {
                        crate::runtime_db::current_read_writes::visit_effects(
                            &value.effects,
                            visit,
                        )?;
                        // Source audits stay durable-only notifications, but
                        // their Current facts belong to this original ACK.
                        if prepared.original_child_terminal().is_some() {
                            child_terminal::visit_source_audits(prepared, visit)?;
                        }
                        Ok(())
                    })
                    .with_context(|| {
                        format!(
                            "Current {:?} publication, original audit kinds={:?}",
                            prepared.command.family(),
                            value
                                .effects
                                .audit_events
                                .iter()
                                .map(|event| event.kind.as_str())
                                .collect::<Vec<_>>()
                        )
                    })?,
            );
        }
        if let Some(native) = preflight.native_input {
            let _phase = WriteCallbackPhase::QueueFinalizeNative.start(phases);
            mark_write_upgrade();
            native.finish_delta_tx(tx, &mut value.effects.input_evidence_delta)?;
        }
        if let Some(tasks) = preflight.supervised_parent_transaction {
            if supervised_parent_applied {
                anyhow::ensure!(
                    value.applied,
                    "supervised parent binding omitted child admission"
                );
                task_writes::finish_supervised_parent_tx(tx, tasks, &mut value, memory_ledger)?;
            }
        }

        let receipt = if prepared.persists_receipt {
            // The original body has already materialized SQL sequences, linked
            // Brief events, persisted index intent, exact count and aliases.
            let mut install_keys =
                super::super::input_recovery_install::InputMutationInstallKeys::from_effects(
                    scope,
                    &value.effects,
                )?;
            install_keys
                .wait_conditions
                .extend(value.effects.wait_condition_writes.wait_ids.iter().cloned());
            install_keys
                .continuations
                .extend(prepared.explicit_frame_ids());
            if let Some(preparation) = &value.effects.work_input_preparation {
                anyhow::ensure!(
                    preparation.scope == *scope
                        && value
                            .effects
                            .work_delta
                            .as_ref()
                            .is_some_and(|delta| delta.scope == preparation.scope
                                && delta.revision == preparation.work_revision),
                    "Work input preparation differs from its committed scope/revision"
                );
                install_keys
                    .input_roots
                    .extend(preparation.owning_roots.iter().cloned());
                // Head selection is not an ordinary mandatory-body lookup.
                // Fresh recovery follows the current Work head and proves its
                // optional edges separately from independent owning roots.
                install_keys.completion_brief_ids.extend(
                    preparation
                        .completion_heads
                        .values()
                        .map(|head| head.brief_id.clone()),
                );
            }
            install_keys.input_roots.extend(memory_refs);
            install_keys.validate()?;
            let mut receipt_events =
                super::AuditEventAck::clone_batch(&value.effects.audit_events)?;
            let outcome = InputMutationOutcome {
                result,
                applied: value.applied,
                delivery_receipt: value.delivery_receipt.clone(),
                scopes: prepared
                    .descriptor
                    .scopes()
                    .iter()
                    .map(|reserved_scope| {
                        let primary = reserved_scope == scope;
                        InputMutationScopeOutcome {
                            install_keys: if primary {
                                install_keys.clone()
                            } else if prepared.original_child_terminal().is_some() {
                                child_terminal::related_install_keys(prepared,reserved_scope)
                            } else if let InputTransitionCommand::Queue(queue) = prepared.command.as_ref() {
                                let mut keys = super::super::input_recovery_install::InputMutationInstallKeys::default();
                                // An idempotent no-op binding writes no parent Task,
                                // so it must not publish a parent current receipt.
                                if supervised_parent_applied {
                                    if let Some(admission) = &queue.supervised_invocation {
                                        if &admission.parent_scope == reserved_scope {
                                            keys.tasks.insert(admission.parent_task.id.clone());
                                        }
                                    }
                                }
                                if queue.message_wait_scope.as_ref() == Some(reserved_scope)
                                    && value.effects.related_task_deltas.iter()
                                        .any(|delta| &delta.scope == reserved_scope)
                                {
                                    let task_id = queue.delivery.as_ref()
                                        .and_then(|delivery| delivery.caller.current_task_id.as_ref())
                                        .expect("validated message wait Task owner");
                                    keys.tasks.insert(task_id.clone());
                                }
                                keys
                            } else {
                                Default::default()
                            },
                            scope: reserved_scope.clone(),
                            audit_events: if primary {
                                std::mem::take(&mut receipt_events)
                            } else {
                                Vec::new()
                            },
                            notify_memory_index: primary && value.effects.notify_memory_index,
                            notify_scheduler: primary && value.effects.notify_scheduler,
                        }
                    })
                    .collect(),
            };
            if let Some(base) = &prepared.auto_base_descriptor {
                mark_write_upgrade();
                crate::runtime_db::dispatch_memory::insert_original_auto_memory_tx(
                    tx,
                    base,
                    &prepared.descriptor,
                    prepared
                        .memory
                        .as_ref()
                        .context("automatic memory omitted intent")?,
                )?;
            }
            let _defer_receipt =
                measure_defer.then(|| attribution::TASK_RESULT_DEFER_RECEIPT.start());
            let _settle_receipt = WriteCallbackPhase::QueueReceiptPersist.start(phases);
            mark_write_upgrade();
            insert_input_mutation_receipt_tx(tx, &prepared.descriptor, &outcome, Utc::now())?
        } else {
            anyhow::ensure!(
                prepared.auto_base_descriptor.is_none(),
                "receiptless transition cannot carry automatic dispatch memory"
            );
            InputMutationReceipt {
                prepared: prepared.descriptor.clone(),
                outcome: InputMutationOutcome {
                    result,
                    applied: value.applied,
                    delivery_receipt: value.delivery_receipt.clone(),
                    scopes: Vec::new(),
                },
                committed_at: Utc::now(),
            }
        };
        // A successful no-op still wrote its receipt in this transaction.
        if let InputTransitionCommand::Audit { fault, .. } = prepared.command.as_ref() {
            inject_fault(*fault, TransitionFaultPoint::BeforeCommit)?;
        }
        if prepared.original_child_terminal().is_some() {
            let InputTransitionCommand::Task(task) = prepared.command.as_ref() else {
                unreachable!()
            };
            #[cfg(test)]
            child_terminal::inject_original_terminal_conflict_tx(tx, prepared)?;
            inject_fault(task.command.fault, TransitionFaultPoint::BeforeCommit)?;
        }
        if prepared.original_child_running().is_some() {
            let InputTransitionCommand::Task(task) = prepared.command.as_ref() else {
                unreachable!()
            };
            inject_fault(task.command.fault, TransitionFaultPoint::BeforeCommit)?;
        }
        if let InputTransitionCommand::QueueHeadNoProgress { command, .. } =
            prepared.command.as_ref()
        {
            inject_fault(command.fault, TransitionFaultPoint::BeforeCommit)?;
        }
        if let InputTransitionCommand::Terminal(command) = prepared.command.as_ref() {
            if prepared.ended_memory.is_some() {
                inject_fault(command.fault, TransitionFaultPoint::BeforeCommit)?;
            }
        }
        if let InputTransitionCommand::Timer(timer) = prepared.command.as_ref() {
            inject_fault(timer.fault(), TransitionFaultPoint::BeforeCommit)?;
        }
        Ok(InputMutationExecution::Committed { value, receipt })
    }

    fn commit_prepared_transition_with_domains_and_input_query(
        &self,
        prepared: &PreparedInputTransition,
        work_request: &crate::runtime_db::work_snapshot::WorkDomainLoadRequest,
        memory_ledger: &crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger,
        task_request: &crate::runtime_db::task_snapshot::TaskDomainLoadRequest,
        scheduling_request: &crate::runtime_db::scheduling_snapshot::SchedulingDomainLoadRequest,
        input_query_source: Option<
            &crate::runtime::resident_input_evidence::OriginalInputQuerySource,
        >,
        current_query_source: Option<
            &std::sync::Arc<crate::runtime_db::current_query::CurrentQuerySource>,
        >,
        task_bases: Option<&PreparedTaskBaselines>,
    ) -> Result<InputMutationExecution<TransitionCommit>> {
        let scope = self
            .input_scope
            .as_ref()
            .context("prepared input transition requires an explicit reserved scope")?;
        anyhow::ensure!(
            prepared.primary_scope == *scope
                && prepared.descriptor.scopes().contains(scope)
                && prepared.command.agent_id() == scope.agent_id,
            "prepared input transition scope differs from its repository"
        );
        let measure_defer = prepared.is_task_result_defer();
        let write_context = prepared
            .command
            .write_context()
            .with_priority(prepared.priority)
            .with_agent_id(scope.agent_id.as_str());
        let queue = match prepared.command.as_ref() {
            InputTransitionCommand::Queue(queue)
                if matches!(
                    queue.command.operation,
                    QueueOperation::Admit | QueueOperation::Claim | QueueOperation::Settle
                ) =>
            {
                Some(queue)
            }
            _ => None,
        };
        let queue_phases = queue.map(|_| WriteCallbackPhases::default());
        let phases = queue_phases.as_ref();
        let runtime_retries_settlement = queue.is_some_and(|queue| {
            use crate::types::TurnTerminalKind;
            let command = &queue.command;
            let (QueueMutation::Upsert(record) | QueueMutation::CompareAndSet { record, .. }) =
                &command.mutation
            else {
                return false;
            };
            command.operation == QueueOperation::Settle
                && command
                    .turn_record
                    .as_ref()
                    .and_then(|turn| turn.terminal.as_ref())
                    .is_some_and(|terminal| {
                        (record.status == QueueEntryStatus::Processed
                            && terminal.kind == TurnTerminalKind::Completed)
                            || (record.status == QueueEntryStatus::Aborted
                                && terminal.kind == TurnTerminalKind::Aborted
                                && terminal.reason.as_deref() == Some("operator_aborted"))
                    })
        });
        let _queue_span = queue.map(|queue| {
            let message_id = match &queue.command.mutation {
                QueueMutation::Consume(record) | QueueMutation::Upsert(record) => {
                    Some(record.message_id.as_str())
                }
                _ => None,
            };
            tracing::trace_span!(
                "prepared_queue",
                operation = write_context.operation(),
                agent_id = %scope.agent_id,
                message_id,
            )
            .entered()
        });
        let measure_queue = queue.is_some();
        let commit = |tx: &Transaction<'_>| {
            #[cfg(all(test, holon_lib_test_shard = "a"))]
            let _lane = crate::runtime_db::task_snapshot::test_probe::enter(
                crate::runtime_db::task_snapshot::test_probe::LoadLane::Writer,
            );
            let _task_writer = tracing::trace_span!("prepared_task_writer").entered();
            if let InputTransitionCommand::ExternalTrigger(command) = prepared.command.as_ref() {
                return trigger_writes::commit_tx(
                    tx,
                    prepared,
                    command,
                    scheduling_request,
                    memory_ledger,
                );
            }
            if let InputTransitionCommand::TaskStatusMetadata(command) = prepared.command.as_ref() {
                return task_status_metadata::commit_tx(
                    tx,
                    prepared,
                    command,
                    task_request,
                    memory_ledger,
                );
            }
            if prepared.original_child_monitor_binding().is_some() {
                if let Some(execution) = child_binding::replay_tx(tx, prepared)? {
                    return Ok(execution);
                }
            }
            if prepared.original_child_running().is_some() {
                if let Some(execution) = child_running::replay_tx(tx, prepared)? {
                    return Ok(execution);
                }
            }
            if prepared.original_child_terminal().is_some() {
                if let Some(execution) = child_terminal::replay_or_sparse_tx(tx, prepared)? {
                    return Ok(execution);
                }
            }
            if prepared.original_command_terminal().is_some() {
                if let Some(execution) = command_terminal::replay_or_sparse_tx(tx, prepared)? {
                    return Ok(execution);
                }
            }
            if let InputTransitionCommand::TaskStopProgress(command) = prepared.command.as_ref() {
                return task_stop_phase::commit_progress_tx(
                    tx,
                    prepared,
                    command,
                    task_request,
                    memory_ledger,
                );
            }
            if let InputTransitionCommand::TaskStopContinuation(command) = prepared.command.as_ref()
            {
                return task_stop_result::commit_result_tx(
                    tx,
                    prepared,
                    command,
                    work_request,
                    task_request,
                    memory_ledger,
                    input_query_source,
                    current_query_source,
                );
            }
            let defer_preflight =
                measure_defer.then(|| attribution::TASK_RESULT_DEFER_PREFLIGHT.start());
            let queue_preflight = measure_queue.then(|| attribution::QUEUE_INPUT_PREFLIGHT.start());
            let settle_preflight = WriteCallbackPhase::QueuePreflight.start(phases);
            let preflight = Self::prepare_transition_preflight_tx(
                tx,
                prepared,
                scope,
                work_request,
                memory_ledger,
                task_request,
                scheduling_request,
                input_query_source,
                current_query_source,
                task_bases,
            );
            drop((settle_preflight, defer_preflight, queue_preflight));
            let preflight = match preflight? {
                PreparedTransitionPreflight::Ready(context) => context,
                PreparedTransitionPreflight::Replayed { receipt } => {
                    return Ok(InputMutationExecution::Replayed { receipt: *receipt });
                }
            };
            self.commit_preflighted_transition_tx(
                tx,
                prepared,
                scope,
                preflight,
                work_request,
                memory_ledger,
                task_request,
                scheduling_request,
                phases,
                measure_defer,
                queue,
            )
        };
        let operation_name = write_context.operation();
        let recorded_attempt_error = std::cell::Cell::new(false);
        let tracked_commit = |tx: &Transaction<'_>| {
            recorded_attempt_error.set(false);
            let result = commit(tx);
            if let Err(ref error) = result {
                if let Some(failure) =
                    crate::runtime_db::input_evidence_snapshot::InputPreparationFailure::from_storage_write_error(
                        error,
                        Some(operation_name),
                        Utc::now(),
                    )
                {
                    recorded_attempt_error.set(true);
                    self.db.record_input_preparation_failure(scope, failure);
                }
            }
            result
        };
        let execution_result = if prepared.original_child_terminal().is_some()
            || prepared.original_child_running().is_some()
        {
            // The original producer owns the bounded OCC retry policy. Do not
            // invisibly consume extra attempts inside the generic write queue.
            self.db
                .transaction_once_with_context(write_context, tracked_commit)
        } else if let Some(phases) = phases.filter(|_| runtime_retries_settlement) {
            self.db.transaction_for_runtime_retried_settlement(
                write_context,
                phases,
                tracked_commit,
            )
        } else {
            // Queue admit/claim/settle callbacks start with a history-sensitive
            // read-only preflight. Run the attempt DEFERRED so those reads hold
            // no SQLite write lock and the first write statement upgrades it.
            // A competing writer can reject that upgrade with plain
            // SQLITE_BUSY (5) or SQLITE_BUSY_SNAPSHOT (517); the attempt is
            // rolled back definitely-not-committed and retried on the
            // immediate path, which owns the bounded busy retry policy.
            self.db.transaction_deferred_first_with_callback_phases(
                write_context,
                phases,
                tracked_commit,
            )
        };
        let execution = match execution_result {
            Ok(execution) => {
                self.db.clear_input_preparation_write_failure(scope);
                execution
            }
            Err(error) => {
                if !recorded_attempt_error.get() {
                    if let Some(failure) =
                        crate::runtime_db::input_evidence_snapshot::InputPreparationFailure::from_storage_write_error(
                            &error,
                            Some(operation_name),
                            Utc::now(),
                        )
                    {
                        self.db.record_input_preparation_failure(scope, failure);
                    }
                }
                return Err(error);
            }
        };
        if let InputMutationResult::Task {
            deletion: Some(deletion),
            ..
        } = match &execution {
            InputMutationExecution::Committed { receipt, .. }
            | InputMutationExecution::Replayed { receipt } => &receipt.outcome.result,
        } {
            self.db.evidence_cache().evict_agent(&deletion.job.agent_id);
            self.db
                .clear_input_preparation_failures_for_agent(&deletion.job.agent_id);
        }
        Ok(execution)
    }
}

#[cfg(test)]
#[path = "prepared_input_tests.rs"]
mod tests;

impl PreparedInputTransition {
    fn cleanup_proof_tx(
        &self,
        tx: &Transaction<'_>,
        scope: &InputEvidenceScope,
        work_proof: Option<&crate::runtime_db::work_snapshot::WorkWriteProof>,
        task_cleanup: Option<
            &crate::runtime_db::task_snapshot::OriginalTaskResultCleanupProof<'_, '_, '_>,
        >,
        producer_input: Option<
            &crate::runtime_db::command_task_terminal::OriginalCommandTaskInputView<'_, '_, '_>,
        >,
    ) -> Result<crate::runtime_db::input_evidence_snapshot::ExistingAdmissionInputProof> {
        if matches!(
            self.command.as_ref(),
            InputTransitionCommand::ContextBudgetStopRecovery { .. }
                | InputTransitionCommand::Timer(_)
                | InputTransitionCommand::LiveInputAttachment(_)
                | InputTransitionCommand::LiveInputRecovery(_)
                | InputTransitionCommand::ProviderResultHandoff(_)
        ) {
            anyhow::bail!("new Timer/live input command requires Active identity");
        }
        if let Some(proof) =
            self.work_cleanup_proof_tx(tx, scope, work_proof, task_cleanup, producer_input)?
        {
            return Ok(proof);
        }
        if matches!(self.command.as_ref(), InputTransitionCommand::TaskResult(_)) {
            return crate::runtime_db::input_evidence_snapshot::ExistingAdmissionInputProof::prepare_tx(
                tx, scope, BTreeSet::new(), BTreeSet::new());
        }
        use crate::domain::execution_protocol::ExecutionProtocolCommand as Command;
        use crate::runtime::resident_input_evidence::{
            InputEvidenceFamily as Family, InputEvidenceKey as Key,
        };
        let mut roots = BTreeSet::new();
        let mut derived = BTreeSet::new();
        let mut source_ids = BTreeSet::new();
        let mut turn_ids = BTreeSet::new();
        let mut interrupted_return = false;
        let validate_state = |mutation: &AgentStateMutation| -> Result<()> {
            anyhow::ensure!(
                mutation.expected.is_some(),
                "cleanup State requires its original OCC baseline"
            );
            validate_agent_state_mutation_tx(tx, Some(mutation))
        };
        let (transcript, briefs, tools) = match self.command.as_ref() {
            InputTransitionCommand::Audit { .. }
            | InputTransitionCommand::ContextBudgetStopRecovery { .. } => {
                bail!("Deleting identity cannot begin an independent Audit/recovery command");
            }
            InputTransitionCommand::Work { .. }
            | InputTransitionCommand::Focus { .. }
            | InputTransitionCommand::Wait { .. }
            | InputTransitionCommand::Task(_)
            | InputTransitionCommand::TaskResult(_)
            | InputTransitionCommand::TaskStatusMetadata(_)
            | InputTransitionCommand::TaskStopProgress(_)
            | InputTransitionCommand::TaskStopContinuation(_)
            | InputTransitionCommand::Timer(_)
            | InputTransitionCommand::ExternalTrigger(_) => {
                unreachable!("handled by original Work cleanup proof")
            }
            InputTransitionCommand::LiveInputAttachment(_)
            | InputTransitionCommand::LiveInputRecovery(_)
            | InputTransitionCommand::ProviderResultHandoff(_) => {
                unreachable!("new live input requires Active identity")
            }
            InputTransitionCommand::QueueHeadNoProgress { .. } => {
                bail!("Deleting identity cannot begin a queue-head progress attempt");
            }
            InputTransitionCommand::Posture {
                command,
                started_turn,
                abort_intent,
            } => {
                anyhow::ensure!(
                    started_turn.is_none() && abort_intent.is_none(),
                    "Deleting identity cannot start a Turn or request an abort"
                );
                validate_state(&command.agent_state)?;
                let expected = command
                    .agent_state
                    .expected
                    .as_deref()
                    .context("cleanup State baseline missing")?;
                let next = command.agent_state.record.as_ref();
                anyhow::ensure!(
                    next.turn_index == expected.turn_index
                        && (next.current_run_id.is_none()
                            || next.current_run_id == expected.current_run_id)
                        && (next.current_turn_id.is_none()
                            || next.current_turn_id == expected.current_turn_id)
                        && !matches!(next.status, crate::types::AgentStatus::AwakeRunning)
                        && next.pending <= expected.pending,
                    "Deleting posture cannot create a run, Turn or pending admission"
                );
                return crate::runtime_db::input_evidence_snapshot::ExistingAdmissionInputProof::prepare_tx(tx, scope, roots, derived);
            }
            InputTransitionCommand::Terminal(command) => {
                validate_state(&command.agent_state)?;
                extend_cleanup_turn_tx(
                    tx,
                    scope,
                    &command.turn_record,
                    &mut roots,
                    &mut source_ids,
                    &mut turn_ids,
                )?;
                anyhow::ensure!(
                    !source_ids.is_empty(),
                    "cleanup terminal Turn has no canonical admission source"
                );
                (
                    &[][..],
                    &[][..],
                    command.terminal_tool_executions.as_slice(),
                )
            }
            InputTransitionCommand::Queue(queue) => {
                anyhow::ensure!(
                    matches!(
                        queue.command.operation,
                        QueueOperation::Settle
                            | QueueOperation::Discard
                            | QueueOperation::RepairDrop
                    ),
                    "Deleting identity cannot admit, claim, interject or requeue work"
                );
                anyhow::ensure!(
                    queue.delivery.is_none()
                        && queue.timer_wake_claim.is_none()
                        && queue.command.scheduler_claim_work_item.is_none()
                        && queue
                            .wait_registration
                            .as_ref()
                            .is_none_or(|wait| wait.task_result_admission.is_none()),
                    "cleanup cannot admit a new delivery, claim or task result"
                );
                if let Some(state) = queue.command.agent_state.as_ref() {
                    validate_state(state)?;
                }
                let record = queue_mutation_record(&queue.command.mutation);
                anyhow::ensure!(
                    record.status != QueueEntryStatus::Queued,
                    "cleanup cannot requeue an admission"
                );
                let old: QueueEntryRecord = committed_input_payload_tx(
                    tx,
                    "queue_entries",
                    "message_id",
                    &record.message_id,
                    &scope.agent_id,
                )?;
                anyhow::ensure!(
                    old.agent_id == scope.agent_id,
                    "cleanup queue admission belongs to another agent"
                );
                interrupted_return = record.status == QueueEntryStatus::Interrupted
                    && old.status == QueueEntryStatus::Dequeued;
                source_ids.insert(record.message_id.clone());
                if let Some(turn) = queue.command.turn_record.as_ref() {
                    extend_cleanup_turn_tx(
                        tx,
                        scope,
                        turn,
                        &mut roots,
                        &mut source_ids,
                        &mut turn_ids,
                    )?;
                }
                anyhow::ensure!(
                    queue.command.turn_record.is_none()
                        || source_ids.contains(&record.message_id)
                            && queue.command.turn_record.as_ref().is_some_and(|turn| {
                                turn.input_message_ids.contains(&record.message_id)
                                    || turn.trigger.as_ref().is_some_and(|trigger| {
                                        trigger.message_id.as_deref()
                                            == Some(record.message_id.as_str())
                                    })
                            }),
                    "cleanup terminal Turn differs from its queue admission"
                );
                for message in &queue.command.message_evidence {
                    anyhow::ensure!(
                        message.id == record.message_id && message.agent_id == scope.agent_id,
                        "cleanup cannot append a new Message"
                    );
                }
                for command in &queue.execution_protocol.commands {
                    let attempt_and_outcome = match command {
                        Command::Settle(settle) => {
                            Some((&settle.outcome.attempt_id, Some(&settle.outcome.outcome_id)))
                        }
                        Command::Interrupt(interrupt) => {
                            Some((&interrupt.attempt_id, Some(&interrupt.outcome_id)))
                        }
                        Command::FinalizeInterrupted(finalize) => {
                            Some((&finalize.attempt_id, None))
                        }
                        Command::RegisterWorkItem(_)
                        | Command::Admit(_)
                        | Command::AdvanceWorkItemSourceRevision(_)
                        | Command::ReconcileWorkItemSourceRevision(_)
                        | Command::RecheckContextBudgetStop(_)
                        | Command::RecoverInterruptedTaskResultClaim(_)
                        | Command::RecoverUnadvancedTaskResultClaim(_) => {
                            anyhow::bail!(
                                "cleanup cannot create or recover an execution admission"
                            );
                        }
                        Command::SetWorkItemReadiness(command) => {
                            roots.insert(Key::new(Family::WorkExecution, &command.work_item_id));
                            None
                        }
                        Command::SuspendWorkItemContinuation(command) => {
                            roots.insert(Key::new(Family::WorkExecution, &command.work_item_id));
                            None
                        }
                        Command::ResumeWorkItemContinuation(command) => {
                            roots.insert(Key::new(Family::WorkExecution, &command.work_item_id));
                            None
                        }
                        Command::ReconcileWorkItemContinuationYield(command) => {
                            roots.insert(Key::new(Family::WorkExecution, &command.work_item_id));
                            None
                        }
                        Command::SetWorkItemWaiting(command) => {
                            roots.insert(Key::new(Family::WorkExecution, &command.work_item_id));
                            None
                        }
                        Command::CompleteWorkItem(command) => {
                            roots.insert(Key::new(Family::WorkExecution, &command.work_item_id));
                            None
                        }
                    };
                    if let Some((attempt_id, outcome_id)) = attempt_and_outcome {
                        let attempt: crate::domain::execution_protocol::ExecutionAttempt =
                            committed_input_payload_tx(
                                tx,
                                "execution_protocol_attempts",
                                "attempt_id",
                                attempt_id,
                                &scope.agent_id,
                            )?;
                        let source = attempt.source_message_id.as_deref().or_else(|| {
                            use crate::domain::execution_protocol::ExecutionSourceIdentity as Source;
                            match &attempt.source.identity {
                                Source::QueueMessage { message_id } | Source::InternalFollowup { message_id } => Some(message_id.as_str()),
                                Source::TaskResult { result_message_id, .. } | Source::ChildResult { result_message_id, .. } => Some(result_message_id.as_str()),
                                Source::TriggeredWait { trigger_message_id, .. } => Some(trigger_message_id.as_str()),
                                _ => None,
                            }
                        });
                        anyhow::ensure!(
                            source == Some(record.message_id.as_str()),
                            "cleanup Attempt differs from its original queue admission"
                        );
                        roots.insert(Key::new(Family::Attempt, attempt_id));
                        if let Some(work_item_id) = attempt.binding.work_item_id() {
                            roots.insert(Key::new(Family::WorkExecution, work_item_id));
                        }
                        if let Some(outcome_id) = outcome_id {
                            derived.insert(Key::new(Family::Outcome, outcome_id));
                        }
                    }
                }
                if let Some(completion) = queue.completion.as_ref() {
                    anyhow::ensure!(
                        completion
                            .tool_execution
                            .turn_id
                            .as_ref()
                            .is_some_and(|id| turn_ids.contains(id)),
                        "cleanup completion Tool differs from its terminal Turn"
                    );
                    derived.insert(Key::new(
                        Family::ToolExecution,
                        &completion.tool_execution.id,
                    ));
                }
                (
                    queue.command.transcript_entries.as_slice(),
                    queue.command.brief_evidence.as_slice(),
                    queue.terminal_tool_executions.as_slice(),
                )
            }
        };
        let mutation = match self.command.as_ref() {
            InputTransitionCommand::ContextBudgetStopRecovery { .. } => unreachable!(),
            InputTransitionCommand::Terminal(command) => Some(&command.agent_state),
            InputTransitionCommand::Queue(queue) => queue.command.agent_state.as_ref(),
            InputTransitionCommand::LiveInputAttachment(_)
            | InputTransitionCommand::LiveInputRecovery(_)
            | InputTransitionCommand::ProviderResultHandoff(_) => unreachable!(),
            InputTransitionCommand::QueueHeadNoProgress { .. } => {
                anyhow::bail!("new queue progress cannot use an existing admission cleanup proof")
            }
            InputTransitionCommand::Audit { .. }
            | InputTransitionCommand::Posture { .. }
            | InputTransitionCommand::Work { .. }
            | InputTransitionCommand::Focus { .. }
            | InputTransitionCommand::Wait { .. }
            | InputTransitionCommand::Task(_)
            | InputTransitionCommand::TaskResult(_)
            | InputTransitionCommand::TaskStatusMetadata(_)
            | InputTransitionCommand::TaskStopProgress(_)
            | InputTransitionCommand::TaskStopContinuation(_)
            | InputTransitionCommand::Timer(_)
            | InputTransitionCommand::ExternalTrigger(_) => unreachable!(),
        };
        if let Some(mutation) = mutation {
            let old = mutation
                .expected
                .as_deref()
                .context("cleanup State baseline missing")?;
            let next = mutation.record.as_ref();
            anyhow::ensure!(
                next.turn_index == old.turn_index
                    && (next.current_run_id.is_none() || next.current_run_id == old.current_run_id)
                    && (next.current_turn_id.is_none()
                        || next.current_turn_id == old.current_turn_id
                        || next
                            .current_turn_id
                            .as_ref()
                            .is_some_and(|id| turn_ids.contains(id))),
                "cleanup cannot create a run or a new Turn"
            );
            anyhow::ensure!(
                next.pending <= old.pending.saturating_add(usize::from(interrupted_return)),
                "cleanup cannot add an unrelated pending admission"
            );
        }
        // Root IDs come from the already stored Turn/queue, never a Message's
        // preallocated turn hint or caller-provided arbitrary source refs.
        roots.extend(source_ids.iter().map(|id| Key::new(Family::Message, id)));
        for entry in transcript {
            anyhow::ensure!(
                entry.agent_id == scope.agent_id
                    && entry
                        .related_message_id
                        .as_ref()
                        .is_some_and(|id| source_ids.contains(id)),
                "cleanup Transcript is unrelated to its original admission"
            );
            derived.insert(Key::new(Family::Transcript, &entry.id));
        }
        for brief in briefs {
            anyhow::ensure!(
                brief.agent_id == scope.agent_id
                    && (brief
                        .related_message_id
                        .as_ref()
                        .is_some_and(|id| source_ids.contains(id))
                        || brief
                            .turn_id
                            .as_ref()
                            .is_some_and(|id| turn_ids.contains(id))),
                "cleanup Brief is unrelated to its original admission"
            );
            derived.insert(Key::new(Family::Brief, &brief.id));
        }
        for tool in tools {
            anyhow::ensure!(
                tool.agent_id == scope.agent_id
                    && tool
                        .turn_id
                        .as_ref()
                        .is_some_and(|id| turn_ids.contains(id)),
                "cleanup Tool is unrelated to its original terminal Turn"
            );
            derived.insert(Key::new(Family::ToolExecution, &tool.id));
        }
        let terminal = match self.command.as_ref() {
            InputTransitionCommand::ContextBudgetStopRecovery { .. } => None,
            InputTransitionCommand::Terminal(command) => Some(&command.turn_record),
            InputTransitionCommand::Queue(queue) => queue.command.turn_record.as_ref(),
            InputTransitionCommand::LiveInputAttachment(_)
            | InputTransitionCommand::LiveInputRecovery(_)
            | InputTransitionCommand::ProviderResultHandoff(_) => None,
            InputTransitionCommand::QueueHeadNoProgress { .. } => {
                anyhow::bail!("new queue progress cannot use an existing admission cleanup proof")
            }
            InputTransitionCommand::Audit { .. }
            | InputTransitionCommand::Posture { .. }
            | InputTransitionCommand::Work { .. }
            | InputTransitionCommand::Focus { .. }
            | InputTransitionCommand::Wait { .. }
            | InputTransitionCommand::Task(_)
            | InputTransitionCommand::TaskResult(_)
            | InputTransitionCommand::TaskStatusMetadata(_)
            | InputTransitionCommand::TaskStopProgress(_)
            | InputTransitionCommand::TaskStopContinuation(_)
            | InputTransitionCommand::Timer(_)
            | InputTransitionCommand::ExternalTrigger(_) => None,
        };
        if let Some(turn) = terminal {
            for id in &turn.tool_execution_ids {
                let key = Key::new(Family::ToolExecution, id);
                if !derived.contains(&key) {
                    roots.insert(key);
                }
            }
            for id in &turn.produced_brief_ids {
                let key = Key::new(Family::Brief, id);
                if !derived.contains(&key) {
                    roots.insert(key);
                }
            }
        }
        crate::runtime_db::input_evidence_snapshot::ExistingAdmissionInputProof::prepare_tx(
            tx, scope, roots, derived,
        )
    }
}
fn extend_cleanup_turn_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    turn: &TurnRecord,
    roots: &mut BTreeSet<crate::runtime::resident_input_evidence::InputEvidenceKey>,
    source_ids: &mut BTreeSet<String>,
    turn_ids: &mut BTreeSet<String>,
) -> Result<()> {
    use crate::runtime::resident_input_evidence::{
        InputEvidenceFamily as Family, InputEvidenceKey as Key,
    };
    anyhow::ensure!(
        turn.terminal.is_some(),
        "cleanup cannot start or extend an unfinished Turn"
    );
    let old: TurnRecord = committed_input_payload_tx(
        tx,
        "turn_records",
        "turn_id",
        &turn.turn_id,
        &scope.agent_id,
    )?;
    for message_id in &turn.input_message_ids {
        if !old.input_message_ids.contains(message_id) {
            let assigned: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM conversation_input_assignments WHERE agent_id=?1 AND message_id=?2 AND turn_id=?3)",
                params![scope.agent_id, message_id, old.turn_id], |row| row.get(0))?;
            anyhow::ensure!(
                assigned,
                "cleanup cannot introduce a new Turn input assignment"
            );
            source_ids.insert(message_id.clone());
        }
    }
    roots.insert(Key::new(Family::Turn, &old.turn_id));
    turn_ids.insert(old.turn_id.clone());
    source_ids.extend(old.input_message_ids.iter().cloned());
    source_ids.extend(
        old.trigger
            .as_ref()
            .and_then(|trigger| trigger.message_id.clone()),
    );
    let mut statement = tx.prepare("SELECT evidence_id FROM tool_executions WHERE agent_id=?1 AND turn_id=?2 AND json_extract(payload_json,'$.status') IN ('deferred','pending') ORDER BY evidence_id")?;
    let ids = statement
        .query_map(params![scope.agent_id, old.turn_id], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    roots.extend(
        ids.into_iter()
            .map(|id| Key::new(Family::ToolExecution, id)),
    );
    Ok(())
}

impl PreparedInputTransition {
    /// Observe every explicit Work/wait/frame target and implicit Wait owner
    /// cancellation before the original reducer writes any canonical row.
    fn prepare_work_proof_tx(
        &self,
        tx: &Transaction<'_>,
        scope: &InputEvidenceScope,
        cleanup: bool,
        request: &crate::runtime_db::work_snapshot::WorkDomainLoadRequest,
        memory_budget: Option<
            &mut crate::runtime_db::dispatch_memory::DispatchMemoryTransactionBudget,
        >,
        scheduling: Option<&timer_writes::SchedulingTransaction<'_, '_>>,
    ) -> Result<Option<crate::runtime_db::work_snapshot::WorkWriteProof>> {
        use crate::runtime::resident_work::{WorkFamily, WorkKey};
        let mut keys = BTreeSet::new();
        let mut waits = Vec::new();
        match self.command.as_ref() {
            InputTransitionCommand::ExternalTrigger(_) => return Ok(None),
            InputTransitionCommand::ContextBudgetStopRecovery { protocol, .. } => {
                let [crate::domain::execution_protocol::ExecutionProtocolCommand::RecheckContextBudgetStop(command)] =
                    protocol.commands.as_slice()
                else {
                    anyhow::bail!("context budget recovery requires its original single recheck");
                };
                keys.insert(WorkKey::new(WorkFamily::Work, &command.work_item_id));
            }
            InputTransitionCommand::Timer(timer) => {
                if let Some(cancelled_waits) = timer.cancellation_waits_tx(tx)? {
                    keys.extend(cancelled_waits.iter().filter_map(|wait| {
                        wait.work_item_id
                            .as_ref()
                            .map(|id| WorkKey::new(WorkFamily::Work, id))
                    }));
                    waits.extend(cancelled_waits);
                } else if scheduling.is_some_and(|plan| plan.fires_wake()) {
                    let (message, queue) = timer
                        .new_wake()
                        .context("Timer plan has another pending branch")?;
                    waits.extend(predicted_trigger_wait_tx(tx, scope, message, queue)?);
                } else if self.memory.is_none() {
                    return Ok(None);
                }
            }
            InputTransitionCommand::Task(task) => {
                keys.extend(
                    task.command
                        .work_items
                        .iter()
                        .map(|work| WorkKey::new(WorkFamily::Work, &work.record().id)),
                );
                waits.extend(task.command.wait_conditions.iter().cloned());
                if let Some(queue) = &task.command.queue_entry {
                    let [message] = task.command.message_evidence.as_slice() else {
                        anyhow::bail!("Task trigger requires exactly one frozen Message");
                    };
                    waits.extend(predicted_trigger_wait_tx(tx, scope, message, queue)?);
                }
            }
            InputTransitionCommand::Work { command, .. } => {
                keys.insert(WorkKey::new(
                    WorkFamily::Work,
                    &command.mutation.record().id,
                ));
            }
            InputTransitionCommand::Focus { command, .. } => {
                keys.extend(
                    command
                        .work_items
                        .iter()
                        .map(|work| WorkKey::new(WorkFamily::Work, &work.record().id)),
                );
                keys.extend(
                    command
                        .continuations
                        .iter()
                        .map(|frame| WorkKey::new(WorkFamily::Frame, &frame.id)),
                );
                // Focus validates the whole active topology. Observe its old
                // qualified members before the reducer replaces any frame.
                if command.active_continuation_expectations.is_some() {
                    let mut query = tx.prepare("SELECT continuation_id FROM work_item_continuations WHERE agent_id=?1 AND state='active' ORDER BY continuation_id")?;
                    for id in query.query_map([&scope.agent_id], |row| row.get::<_, String>(0))? {
                        keys.insert(WorkKey::new(WorkFamily::Frame, id?));
                    }
                }
                waits.extend(command.wait_conditions.iter().cloned());
            }
            InputTransitionCommand::Wait { command, .. } => {
                keys.extend(
                    command
                        .work_items
                        .iter()
                        .map(|work| WorkKey::new(WorkFamily::Work, &work.record().id)),
                );
                waits.extend(command.wait_conditions.iter().cloned());
            }
            InputTransitionCommand::Queue(queue) => {
                if let Some(wait) = &queue.wait_transition {
                    waits.push(wait.record.clone());
                    keys.extend(
                        wait.work_item
                            .iter()
                            .map(|work| WorkKey::new(WorkFamily::Work, &work.record().id)),
                    );
                }
                if let Some(wait) = &queue.wait_registration {
                    keys.extend(
                        wait.work_items
                            .iter()
                            .map(|work| WorkKey::new(WorkFamily::Work, &work.record().id)),
                    );
                    waits.extend(wait.wait_conditions.iter().cloned());
                }
                if let Some(completion) = &queue.completion {
                    keys.extend(
                        completion
                            .work_items
                            .iter()
                            .map(|work| WorkKey::new(WorkFamily::Work, &work.record().id)),
                    );
                    keys.extend(
                        completion
                            .continuations
                            .iter()
                            .map(|frame| WorkKey::new(WorkFamily::Frame, &frame.id)),
                    );
                    waits.extend(completion.wait_conditions.iter().cloned());
                }
                waits.extend(queue.extra_wait_conditions.iter().cloned());
                if queue.command.operation == QueueOperation::Admit
                    && !queue.command.message_evidence.is_empty()
                {
                    let [message] = queue.command.message_evidence.as_slice() else {
                        anyhow::bail!(
                            "TriggerWaitAndEnqueue requires exactly one admitted message"
                        );
                    };
                    waits.extend(predicted_trigger_wait_tx(
                        tx,
                        scope,
                        message,
                        queue_mutation_record(&queue.command.mutation),
                    )?);
                }
            }
            InputTransitionCommand::Terminal(_)
                if matches!(
                    self.memory,
                    Some(crate::runtime_db::dispatch_memory::DispatchMemoryIntent::Finish { .. })
                ) => {}
            _ => return Ok(None),
        }
        keys.extend(crate::runtime_db::work_snapshot::work_wait_write_keys_tx(
            tx, &waits,
        )?);
        let proof = if cleanup {
            crate::runtime_db::work_snapshot::prepare_original_work_write_tx(tx, scope, &keys)?
        } else {
            crate::runtime_db::work_snapshot::prepare_work_write_tx(tx, scope, &keys)?
        };
        let proof_request = memory_budget
            .as_ref()
            .map(|budget| budget.work_request(request))
            .transpose()?
            .unwrap_or_else(|| request.clone());
        crate::runtime_db::work_snapshot::preflight_work_write_snapshot_tx(
            tx,
            &proof,
            &proof_request,
        )?
        .require_current()?;
        Ok(Some(proof))
    }

    fn explicit_frame_ids(&self) -> BTreeSet<String> {
        match self.command.as_ref() {
            InputTransitionCommand::Focus { command, .. } => command
                .continuations
                .iter()
                .map(|frame| frame.id.clone())
                .collect(),
            InputTransitionCommand::Queue(queue) => queue
                .completion
                .iter()
                .flat_map(|completion| {
                    completion
                        .continuations
                        .iter()
                        .map(|frame| frame.id.clone())
                })
                .collect(),
            _ => BTreeSet::new(),
        }
    }

    fn actual_work_keys(
        &self,
        effects: &PostCommitEffects,
    ) -> BTreeSet<crate::runtime::resident_work::WorkKey> {
        use crate::runtime::resident_work::{WorkFamily, WorkKey};
        let mut keys: BTreeSet<_> = effects
            .work_items
            .iter()
            .map(|work| WorkKey::new(WorkFamily::Work, &work.id))
            .collect();
        keys.extend(
            effects
                .wait_condition_writes
                .wait_ids
                .iter()
                .map(|id| WorkKey::new(WorkFamily::Wait, id)),
        );
        // Equal frame upserts are finite actual targets too; finalizer compares
        // the pre-SQL body and will not manufacture a revision for equality.
        keys.extend(
            self.explicit_frame_ids()
                .into_iter()
                .map(|id| WorkKey::new(WorkFamily::Frame, id)),
        );
        keys
    }

    fn work_cleanup_proof_tx(
        &self,
        tx: &Transaction<'_>,
        scope: &InputEvidenceScope,
        work_proof: Option<&crate::runtime_db::work_snapshot::WorkWriteProof>,
        task_cleanup: Option<
            &crate::runtime_db::task_snapshot::OriginalTaskResultCleanupProof<'_, '_, '_>,
        >,
        producer_input: Option<
            &crate::runtime_db::command_task_terminal::OriginalCommandTaskInputView<'_, '_, '_>,
        >,
    ) -> Result<Option<crate::runtime_db::input_evidence_snapshot::ExistingAdmissionInputProof>>
    {
        use crate::domain::execution_protocol::ExecutionProtocolCommand as Command;
        use crate::runtime::resident_input_evidence::{
            InputEvidenceFamily as Family, InputEvidenceKey as Key,
        };
        if self.original_child_monitor_binding().is_some() {
            return child_binding::existing_input_projection_tx(tx, self, scope).map(Some);
        }
        let (works, waits, state, briefs, protocol, completion_tool) = match self.command.as_ref() {
            InputTransitionCommand::Task(task) => {
                let command = &task.command;
                let payload: String = tx.query_row(
                    "SELECT payload_json FROM tasks WHERE task_id=?1 AND owner_agent_id=?2",
                    params![command.task.id, scope.agent_id],
                    |row| row.get(0),
                )?;
                let old: TaskRecord = serde_json::from_str(&payload)?;
                anyhow::ensure!(
                    old.agent_id == scope.agent_id
                        && repositories::is_terminal_task_status(&command.task.status),
                    "Deleting Task cleanup cannot create an active Task"
                );
                if let Some(cap) = task_cleanup {
                    let (cap_scope, descriptor, message, result) =
                        cap.original_task_input_tx(tx)?;
                    anyhow::ensure!(
                        cap_scope == scope
                            && descriptor == self.descriptor()
                            && command.task_result_settlement.as_ref() == Some(result)
                            && command.message_evidence.as_slice() == std::slice::from_ref(message),
                        "Task cleanup Message/Result differs from original command"
                    );
                    let body_exists: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM messages WHERE evidence_id=?1)",
                        [&message.id],
                        |row| row.get(0),
                    )?;
                    if let Some(queue) = &command.queue_entry {
                        anyhow::ensure!(
                            queue.message_id == message.id
                                && queue.agent_id == scope.agent_id
                                && queue.priority == message.priority
                                && queue.status == QueueEntryStatus::Queued,
                            "Task cleanup queue differs from its original Message"
                        );
                        let previous: Option<String> = tx
                            .query_row(
                                "SELECT status FROM queue_entries WHERE message_id=?1",
                                [&message.id],
                                |row| row.get(0),
                            )
                            .optional()?;
                        anyhow::ensure!(
                            previous
                                .as_deref()
                                .is_none_or(|status| matches!(status, "queued" | "interrupted")),
                            "Task cleanup cannot requeue a claimed or terminal input"
                        );
                    } else {
                        anyhow::ensure!(
                            body_exists,
                            "first Task Result Message requires its original queue responsibility"
                        );
                    }
                } else if let Some(view) = producer_input {
                    view.validate_tx(tx)?;
                    anyhow::ensure!(
                        view.scope() == scope
                            && command.task_result_settlement.is_none()
                            && command.message_evidence.as_slice()
                                == std::slice::from_ref(view.message())
                            && command.task == *view.task(),
                        "Command cleanup differs from original accepted producer"
                    );
                    let message = view.message();
                    if let Some(queue) = &command.queue_entry {
                        anyhow::ensure!(
                            queue.message_id == message.id
                                && queue.agent_id == scope.agent_id
                                && queue.priority == message.priority
                                && queue.status == QueueEntryStatus::Queued,
                            "Command cleanup Queue differs from original Message"
                        );
                        let old: Option<String> = tx
                            .query_row(
                                "SELECT status FROM queue_entries WHERE message_id=?1",
                                [&message.id],
                                |r| r.get(0),
                            )
                            .optional()?;
                        anyhow::ensure!(
                            old.as_deref()
                                .is_none_or(|status| matches!(status, "queued" | "interrupted")),
                            "Command cleanup cannot requeue claimed or terminal source"
                        );
                    } else {
                        let exists: bool = tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM messages WHERE evidence_id=?1)",
                            [&message.id],
                            |r| r.get(0),
                        )?;
                        anyhow::ensure!(
                            exists,
                            "first Command terminal Message requires original queue responsibility"
                        );
                    }
                } else {
                    anyhow::ensure!(
                        command.queue_entry.is_none() && command.task_result_settlement.is_none(),
                        "Deleting Task cleanup requires its original Result capability"
                    );
                }
                (
                    command.work_items.as_slice(),
                    command.wait_conditions.as_slice(),
                    command.agent_state.as_ref(),
                    &[][..],
                    &task.execution_protocol,
                    None,
                )
            }
            InputTransitionCommand::Work {
                command,
                execution_protocol,
                ..
            } => (
                std::slice::from_ref(&command.mutation),
                &[][..],
                command.agent_state.as_ref(),
                command.brief_evidence.as_slice(),
                execution_protocol,
                None,
            ),
            InputTransitionCommand::Focus {
                command,
                execution_protocol,
                completion_tool_execution,
                ..
            } => (
                command.work_items.as_slice(),
                command.wait_conditions.as_slice(),
                Some(&command.agent_state),
                command.brief_evidence.as_slice(),
                execution_protocol,
                completion_tool_execution.as_ref(),
            ),
            InputTransitionCommand::Wait {
                command,
                execution_protocol,
                ..
            } => {
                anyhow::ensure!(
                    command.task_result_admission.is_none() && command.timer_wake.is_none(),
                    "Deleting Wait cleanup cannot admit a task result or claim a timer wake"
                );
                (
                    command.work_items.as_slice(),
                    command.wait_conditions.as_slice(),
                    command.agent_state.as_ref(),
                    &[][..],
                    execution_protocol,
                    None,
                )
            }
            _ => return Ok(None),
        };
        let proof = work_proof.context("Work cleanup omitted its pre-SQL qualification proof")?;
        let mut original_work_ids = BTreeSet::new();
        for mutation in works {
            let WorkItemMutation::Update {
                record,
                expected_revision,
            } = mutation
            else {
                anyhow::bail!("Deleting cleanup cannot insert new Work");
            };
            let old: WorkItemRecord = committed_input_payload_tx(
                tx,
                "work_items",
                "work_item_id",
                &record.id,
                &scope.agent_id,
            )?;
            anyhow::ensure!(
                old.revision == *expected_revision
                    && (old.state == WorkItemState::Open || record.state != WorkItemState::Open),
                "Deleting cleanup cannot revive completed Work"
            );
            original_work_ids.insert(record.id.clone());
        }
        for wait in waits {
            anyhow::ensure!(
                matches!(
                    wait.status,
                    WaitConditionStatus::Resolved | WaitConditionStatus::Cancelled
                ),
                "Deleting cleanup cannot create or trigger a Wait"
            );
            let old: WaitConditionRecord = committed_input_payload_tx(
                tx,
                "wait_conditions",
                "wait_condition_id",
                &wait.id,
                &scope.agent_id,
            )?;
            anyhow::ensure!(
                old.work_item_id == wait.work_item_id && old.kind == wait.kind,
                "Deleting cleanup cannot rebind an existing Wait"
            );
        }
        if let InputTransitionCommand::Task(task) = self.command.as_ref() {
            if (task_cleanup.is_some() || producer_input.is_some())
                && task.command.queue_entry.is_some()
                && state.is_none()
            {
                let queue = task.command.queue_entry.as_ref().unwrap();
                let existing:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM queue_entries WHERE agent_id=?1 AND message_id=?2 AND status IN ('queued','interrupted'))",params![scope.agent_id,queue.message_id],|row|row.get(0))?;
                anyhow::ensure!(
                    existing,
                    "Task cleanup queue requires original State pending accounting"
                );
            }
        }
        if let Some(state) = state {
            let old = state
                .expected
                .as_deref()
                .context("Work cleanup State requires its original OCC baseline")?;
            validate_agent_state_mutation_tx(tx, Some(state))?;
            let next = state.record.as_ref();
            if task_cleanup.is_some() || producer_input.is_some() {
                anyhow::ensure!(
                    (next.current_turn_work_item_id.is_none()
                        || next.current_turn_work_item_id == old.current_turn_work_item_id)
                        && (next.current_turn_operator_binding_id.is_none()
                            || next.current_turn_operator_binding_id
                                == old.current_turn_operator_binding_id)
                        && (next.current_turn_operator_reply_route_id.is_none()
                            || next.current_turn_operator_reply_route_id
                                == old.current_turn_operator_reply_route_id)
                        && (next.status != crate::types::AgentStatus::AwakeRunning
                            || next.status == old.status),
                    "Deleting Task cleanup cannot create execution or operator bindings"
                );
            }
            let task_queue = match self.command.as_ref() {
                InputTransitionCommand::Task(task)
                    if task_cleanup.is_some() || producer_input.is_some() =>
                {
                    task.command.queue_entry.as_ref()
                }
                _ => None,
            };
            let pending_limit = if let Some(queue) = task_queue {
                let (count,already_pending):(usize,bool)=tx.query_row(
                    "SELECT (SELECT COUNT(*) FROM queue_entries WHERE agent_id=?1 AND status IN ('queued','interrupted')),EXISTS(SELECT 1 FROM queue_entries WHERE agent_id=?1 AND message_id=?2 AND status IN ('queued','interrupted'))",
                    params![scope.agent_id,queue.message_id],|row|Ok((row.get(0)?,row.get(1)?)))?;
                let expected = count
                    .checked_add(usize::from(!already_pending))
                    .context("Task queue count overflow")?;
                anyhow::ensure!(
                    old.pending == count && next.pending == expected,
                    "Task cleanup pending differs from its one actual queue membership"
                );
                expected
            } else {
                old.pending
            };
            anyhow::ensure!(
                next.turn_index == old.turn_index
                    && (next.current_run_id.is_none() || next.current_run_id == old.current_run_id)
                    && (next.current_turn_id.is_none()
                        || next.current_turn_id == old.current_turn_id)
                    && (next.current_work_item_id.is_none()
                        || next.current_work_item_id == old.current_work_item_id)
                    && (!matches!(self.command.as_ref(), InputTransitionCommand::Task(_))
                        || next.current_execution_binding.is_none()
                        || next.current_execution_binding == old.current_execution_binding)
                    && next.pending <= pending_limit,
                "Deleting Work cleanup cannot start a run, Turn, focus or admission"
            );
        }
        if let InputTransitionCommand::Focus { command, .. } = self.command.as_ref() {
            for frame in &command.continuations {
                let old: WorkItemContinuationFrame = committed_input_payload_tx(
                    tx,
                    "work_item_continuations",
                    "continuation_id",
                    &frame.id,
                    &scope.agent_id,
                )?;
                anyhow::ensure!(
                    frame.state != WorkItemContinuationState::Active || *frame == old,
                    "Deleting cleanup cannot activate a continuation"
                );
            }
        }
        let mut roots = BTreeSet::new();
        if let InputTransitionCommand::Task(task) = self.command.as_ref() {
            if task_cleanup.is_none() && producer_input.is_none() {
                roots.extend(
                    task.command
                        .message_evidence
                        .iter()
                        .map(|message| Key::new(Family::Message, &message.id)),
                );
            }
        }
        anyhow::ensure!(
            protocol.bootstrap.is_none(),
            "Deleting cleanup cannot bootstrap execution admission"
        );
        for command in &protocol.commands {
            let work_id = match command {
                Command::SetWorkItemReadiness(x) => &x.work_item_id,
                Command::SuspendWorkItemContinuation(x) => &x.work_item_id,
                Command::ResumeWorkItemContinuation(x) => &x.work_item_id,
                Command::ReconcileWorkItemContinuationYield(x) => &x.work_item_id,
                Command::SetWorkItemWaiting(x) => &x.work_item_id,
                Command::CompleteWorkItem(x) => &x.work_item_id,
                // Queue's original cleanup proof owns terminal Attempt/outcome
                // derivation. It is never silently delegated to a Work proof.
                _ => anyhow::bail!(
                    "Deleting Work cleanup requires an existing Work execution command"
                ),
            };
            roots.insert(Key::new(Family::WorkExecution, work_id));
        }
        let mut derived = BTreeMap::new();
        for brief in briefs {
            let work = brief
                .work_item_id
                .as_ref()
                .context("Work cleanup Brief has no original Work binding")?;
            anyhow::ensure!(
                original_work_ids.contains(work),
                "Work cleanup Brief is outside the original Work footprint"
            );
            derived.insert(Key::new(Family::Brief, &brief.id), work.clone());
        }
        if let Some(tool) = completion_tool {
            let work = tool
                .work_item_id
                .as_ref()
                .context("Work cleanup Tool has no original Work binding")?;
            anyhow::ensure!(
                original_work_ids.contains(work),
                "Work cleanup Tool is outside the original Work footprint"
            );
            derived.insert(Key::new(Family::ToolExecution, &tool.id), work.clone());
        }
        let input_proof = if derived.is_empty() {
            crate::runtime_db::input_evidence_snapshot::ExistingAdmissionInputProof::prepare_tx(
                tx,
                scope,
                roots,
                BTreeSet::new(),
            )?
        } else {
            crate::runtime_db::input_evidence_snapshot::ExistingAdmissionInputProof::prepare_from_work_tx(
                tx, proof, roots, derived,
            )?
        };
        Ok(Some(if let Some(cap) = task_cleanup {
            crate::runtime_db::input_evidence_snapshot::ExistingAdmissionInputProof::prepare_from_task_result_cleanup_tx(tx,input_proof,cap)?
        } else if let Some(view) = producer_input {
            crate::runtime_db::input_evidence_snapshot::ExistingAdmissionInputProof::prepare_from_original_command_message_tx(tx,input_proof,view)?
        } else {
            input_proof
        }))
    }
}

/// Read-only possible-write footprint of the original TriggerWaitAndEnqueue
/// reducer. Original generation/delivery predicates remain authoritative; this
/// never triggers, qualifies or grants a new Wait.
pub(in crate::runtime_db) fn predicted_trigger_wait_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    message: &MessageEnvelope,
    queue: &QueueEntryRecord,
) -> Result<Option<WaitConditionRecord>> {
    anyhow::ensure!(
        message.id == queue.message_id
            && message.agent_id == queue.agent_id
            && message.agent_id == scope.agent_id
            && queue.status == QueueEntryStatus::Queued,
        "TriggerWaitAndEnqueue admission identity differs"
    );
    let existing: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM messages WHERE message_id=?1) OR EXISTS(SELECT 1 FROM queue_entries WHERE message_id=?1)", [&message.id], |row| row.get(0))?;
    if existing {
        return Ok(None);
    }
    let conditions = trigger_wait_conditions_tx(tx, &message.agent_id, None)?;
    let crate::wake_contract::WaitTriggerSelection::Match { condition, .. } =
        crate::wake_contract::select_wait_to_trigger(message, &conditions)?
    else {
        return Ok(None);
    };
    if condition.status != WaitConditionStatus::Active
        || !wait_generation_matches_tx(tx, message, condition)?
    {
        return Ok(None);
    }
    let trigger_id = agent_message_reply_trigger_tx(tx, message)?.unwrap_or(&message.id);
    let claimed: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM wait_conditions WHERE agent_id=?1 AND trigger_message_id=?2 AND wait_condition_id!=?3)", params![message.agent_id,trigger_id,condition.id], |row| row.get(0))?;
    if claimed {
        return Ok(None);
    }
    let mut triggered = condition.clone();
    triggered.mark_triggered(trigger_id, queue.updated_at);
    Ok(Some(triggered))
}

/// Read one exact child identity in this original view. This does not activate
/// it, load a successor State or grant the parent a cross-agent evidence scope.
fn task_child_identity_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
) -> Result<crate::types::AgentIdentityRecord> {
    let (status, payload): (String, String) = tx.query_row(
        "SELECT status,payload_json FROM agent_identities WHERE agent_id=?1",
        [&scope.agent_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let identity: crate::types::AgentIdentityRecord = serde_json::from_str(&payload)?;
    anyhow::ensure!(
        identity.agent_id == scope.agent_id
            && identity.incarnation == scope.identity_incarnation
            && identity.incarnation > 0
            && serde_json::to_value(&identity.status)?.as_str() == Some(status.as_str()),
        "Task child identity differs from its original current scope"
    );
    Ok(identity)
}
