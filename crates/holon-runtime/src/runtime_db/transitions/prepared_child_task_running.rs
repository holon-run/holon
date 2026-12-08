//! The original monitor's Running Task and Input are one independently qualified ACK.
use super::*;
use crate::runtime::{FrozenChildTaskRunning, OriginalChildTaskProducer};
use crate::runtime_db::{command_task_terminal as owner, task_snapshot as tasks};
use crate::types::TaskStatus;
use std::sync::{Arc, Weak};

#[derive(Debug, serde::Serialize)]
pub(crate) struct OriginalChildRunningIntent {
    pub(crate) original: crate::runtime_db::child_task_terminal::OriginalChildTaskAddress,
    before: owner::OriginalCommandTaskBefore,
    task_digest: String,
    message_digest: String,
}
#[derive(serde::Serialize)]
pub(super) struct PreparedOriginalChildRunning {
    intent: OriginalChildRunningIntent,
    #[serde(skip)]
    source: Weak<OriginalChildTaskProducer>,
    #[serde(skip)]
    frozen: Arc<FrozenChildTaskRunning>,
}
impl std::fmt::Debug for PreparedOriginalChildRunning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedOriginalChildRunning")
            .field("intent", &self.intent)
            .finish()
    }
}
impl PreparedInputTransition {
    pub(crate) fn original_child_running(&self) -> Option<&OriginalChildRunningIntent> {
        let InputTransitionCommand::Task(task) = self.command.as_ref() else {
            return None;
        };
        task.original_child_running
            .as_ref()
            .map(|running| &running.intent)
    }
    pub(crate) fn prepare_original_child_running_tx(
        tx: &Transaction<'_>,
        source: &Arc<OriginalChildTaskProducer>,
    ) -> Result<Self> {
        source.validate_original_running_source()?;
        let frozen = source
            .frozen_running()?
            .context("original Running body absent")?;
        source.validate_frozen_running(&frozen)?;
        let scope = &source.address().scope;
        let observation = owner::observe_original_owner_tx(tx, scope)?;
        anyhow::ensure!(
            observation.mode == owner::CommandTaskTerminalInstallMode::Current,
            "Running owner has no current State"
        );
        let target = source.original_monitor_binding_target()?;
        let fresh = crate::runtime_db::child_task_terminal::bind_original_child_target_tx(
            tx,
            source,
            target.target_id(),
            target.binding_delivery_id(),
            target.binding_turn_baseline(),
        )?;
        anyhow::ensure!(
            target.same_target(&fresh),
            "Running target incarnation/association changed"
        );
        let key = &source.address().admitted.key;
        let keys = BTreeSet::from([key.clone()]);
        let proof = tasks::prepare_existing_task_maintenance_tx(tx, scope, &keys)?;
        let current = proof.qualified_task_before(&key.id)?;
        anyhow::ensure!(
            current == &frozen.before,
            "Running exact Task baseline changed"
        );
        let actual = tasks::prepare_task_sql_readback_tx(tx, scope, &key.id)?;
        anyhow::ensure!(&actual.task == current, "Running Task readback changed");
        let before = owner::OriginalCommandTaskBefore {
            content_digest: actual.content_digest,
            projection_digest: actual.projection_digest,
        };
        let changed = repositories::task_transition(current, &frozen.task)?
            == repositories::StateTransitionOutcome::Applied;
        let (command, requested) =
            super::task_terminal_business::project_original_terminal_business_tx(
                tx,
                scope,
                frozen.task.clone(),
                Some(&frozen.message),
                frozen.at,
                None,
                owner::CommandTaskTerminalInstallMode::Current,
                false,
                changed,
                "task_status_updated",
            )?;
        #[cfg(test)]
        let command = TaskTransitionCommand {
            fault: source.take_running_fault_for_test(),
            ..command
        };
        anyhow::ensure!(
            command.task_result_settlement.is_none()
                && command.queue_entry.is_some()
                && command.agent_state.is_some()
                && requested.as_ref().map(|request| &request.1)
                    == Some(&canonical_command_digest(&frozen.message)?),
            "Running projection changed frozen Message or created a terminal settlement"
        );
        let intent = OriginalChildRunningIntent {
            original: source.address().clone(),
            before,
            task_digest: canonical_command_digest(&command.task)?,
            message_digest: canonical_command_digest(&frozen.message)?,
        };
        let mut task = PreparedTaskTransition::new(command, Default::default(), false, None, None)?;
        task.original_child_running = Some(PreparedOriginalChildRunning {
            intent,
            source: Arc::downgrade(source),
            frozen: frozen.clone(),
        });
        Self::task(scope.clone(), frozen.nonce.clone(), frozen.at, task)
    }
    pub(crate) fn validate_original_child_running(
        &self,
        source: &Arc<OriginalChildTaskProducer>,
    ) -> Result<()> {
        let running = running(self)?;
        let original = running
            .source
            .upgrade()
            .context("Running source unavailable")?;
        anyhow::ensure!(
            Arc::ptr_eq(&original, source)
                && &running.intent.original == source.address()
                && self.descriptor().scopes() == std::slice::from_ref(&source.address().scope)
                && self.descriptor().command_nonce() == running.frozen.nonce
                && self.descriptor().prepared_at() == running.frozen.at,
            "Running witness changed original scope/source/nonce"
        );
        source.validate_frozen_running(&running.frozen)
    }
}
fn running(prepared: &PreparedInputTransition) -> Result<&PreparedOriginalChildRunning> {
    let InputTransitionCommand::Task(task) = prepared.command.as_ref() else {
        anyhow::bail!("Running omitted Task facade")
    };
    anyhow::ensure!(
        task.original_child_binding.is_none()
            && task.original_child_terminal.is_none()
            && task.original_command_terminal.is_none()
            && task.original_command_creation.is_none()
            && task.stop_intent.is_none()
            && task.child.is_none()
            && !task.synchronize_execution_protocol
            && task.command.agent_deletion.is_none()
            && task.command.task_result_settlement.is_none()
            && task.command.work_items.is_empty()
            && task.command.wait_conditions.is_empty()
            && task.command.expected_wait_conditions.is_empty(),
        "Running combined another lifecycle facet"
    );
    task.original_child_running
        .as_ref()
        .context("original Running facet absent")
}
pub(super) fn validate_task_proof(
    prepared: &PreparedInputTransition,
    proof: &tasks::TaskWriteProof,
) -> Result<()> {
    let running = running(prepared)?;
    let source = running
        .source
        .upgrade()
        .context("Running source unavailable")?;
    prepared.validate_original_child_running(&source)?;
    source.validate_original_running_source()?;
    proof.validate_original_producer_before(
        &running.intent.original.scope,
        &running.intent.original.admitted.key.id,
        &running.intent.before.content_digest,
        &running.intent.before.projection_digest,
    )?;
    let before = proof.task_before(&running.intent.original.admitted.key.id)?;
    let InputTransitionCommand::Task(task) = prepared.command.as_ref() else {
        unreachable!()
    };
    anyhow::ensure!(
        before == &running.frozen.before
            && task.command.task == running.frozen.task
            && canonical_command_digest(&task.command.task)? == running.intent.task_digest
            && task.command.message_evidence.as_slice()
                == std::slice::from_ref(&running.frozen.message)
            && canonical_command_digest(&running.frozen.message)? == running.intent.message_digest,
        "Running exact Task/Message proof changed"
    );
    Ok(())
}
/// Unlike Binding, this proof authorizes exactly one existing Task's Running
/// update plus its sealed Message, and is tied to this actual SQL transaction.
pub(in crate::runtime_db) struct ExistingOriginalChildRunningWriteProof<'a, 'tx, 'conn> {
    tx: &'tx Transaction<'conn>,
    before: &'a TaskRecord,
    task: &'a TaskRecord,
    message: &'a MessageEnvelope,
}
impl ExistingOriginalChildRunningWriteProof<'_, '_, '_> {
    pub(in crate::runtime_db) fn validate_transaction(&self, tx: &Transaction<'_>) -> Result<()> {
        anyhow::ensure!(
            std::ptr::eq(self.tx, tx),
            "Running proof crossed transaction"
        );
        Ok(())
    }
    pub(in crate::runtime_db) fn validate_existing(
        &self,
        tx: &Transaction<'_>,
        before: &TaskRecord,
        after: &TaskRecord,
    ) -> Result<()> {
        self.validate_transaction(tx)?;
        anyhow::ensure!(
            before == self.before && after == self.task,
            "Running exact update changed"
        );
        Ok(())
    }
    pub(in crate::runtime_db) fn task(&self) -> &TaskRecord {
        self.task
    }
    pub(in crate::runtime_db) fn message(&self) -> &MessageEnvelope {
        self.message
    }
}
pub(super) fn existing_write_proof_tx<'a, 'tx, 'conn>(
    tx: &'tx Transaction<'conn>,
    prepared: &'a PreparedInputTransition,
    proof: &'a tasks::TaskWriteProof,
) -> Result<ExistingOriginalChildRunningWriteProof<'a, 'tx, 'conn>> {
    validate_task_proof(prepared, proof)?;
    let frozen = &running(prepared)?.frozen;
    anyhow::ensure!(
        matches!(
            frozen.before.status,
            TaskStatus::Queued | TaskStatus::Running
        ) && frozen.task.status == TaskStatus::Running
            && frozen.task.detail == frozen.before.detail
            && frozen.task.recovery == frozen.before.recovery
            && frozen.task.work_item_id == frozen.before.work_item_id
            && frozen.task.updated_at >= frozen.before.updated_at,
        "Running cannot replace protected original Task fields"
    );
    Ok(ExistingOriginalChildRunningWriteProof {
        tx,
        before: &frozen.before,
        task: &frozen.task,
        message: &frozen.message,
    })
}
pub(super) fn existing_input_projection_tx(
    tx: &Transaction<'_>,
    prepared: &PreparedInputTransition,
    scope: &InputEvidenceScope,
    proof: &tasks::TaskWriteProof,
) -> Result<crate::runtime_db::input_evidence_snapshot::ExistingAdmissionInputProof> {
    let running = running(prepared)?;
    anyhow::ensure!(
        &running.intent.original.scope == scope,
        "Running input scope changed"
    );
    let exact = existing_write_proof_tx(tx, prepared, proof)?;
    let InputTransitionCommand::Task(task) = prepared.command.as_ref() else {
        unreachable!()
    };
    let command = &task.command;
    let queue = command
        .queue_entry
        .as_ref()
        .context("Running lost original Queue responsibility")?;
    let state = command
        .agent_state
        .as_ref()
        .context("Running lost original State accounting")?;
    validate_agent_state_mutation_tx(tx, Some(state))?;
    let old = state
        .expected
        .as_deref()
        .context("Running State omitted exact baseline")?;
    let mut expected = old.clone();
    if expected.current_run_id.is_none()
        && !matches!(
            expected.status,
            crate::types::AgentStatus::Asleep | crate::types::AgentStatus::Stopped
        )
    {
        expected.status = crate::types::AgentStatus::AwakeIdle;
    }
    let (pending, queued): (usize, bool) = tx.query_row(
        "SELECT (SELECT COUNT(*) FROM queue_entries WHERE agent_id=?1 AND status IN ('queued','interrupted')),
                EXISTS(SELECT 1 FROM queue_entries WHERE agent_id=?1 AND message_id=?2 AND status IN ('queued','dequeued','interrupted'))",
        params![scope.agent_id, exact.message().id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    expected.pending = pending
        .checked_add(usize::from(!queued))
        .context("Running pending overflow")?;
    expected.last_wake_reason = Some("TaskStatus".into());
    crate::runtime::original_task_message_wake_projection(&mut expected);
    anyhow::ensure!(
        queue.message_id == exact.message().id
            && queue.agent_id == scope.agent_id
            && queue.priority == exact.message().priority
            && queue.status == QueueEntryStatus::Queued
            && state.record.as_ref() == &expected
            && task.execution_protocol.bootstrap.is_none()
            && task.execution_protocol.commands.is_empty(),
        "Running Input changed its exact Queue/State footprint"
    );
    let input =
        crate::runtime_db::input_evidence_snapshot::ExistingAdmissionInputProof::prepare_tx(
            tx,
            scope,
            BTreeSet::new(),
            BTreeSet::new(),
        )?;
    crate::runtime_db::input_evidence_snapshot::ExistingAdmissionInputProof::
        prepare_from_original_child_running_tx(tx, input, &exact)
}
pub(super) fn preflight_current_entry_tx(
    tx: &Transaction<'_>,
    prepared: &PreparedInputTransition,
) -> Result<()> {
    let running = running(prepared)?;
    let source = running
        .source
        .upgrade()
        .context("Running source unavailable")?;
    source.validate_original_running_source()?;
    let scope = &running.intent.original.scope;
    let owner = owner::observe_original_owner_tx(tx, scope)?;
    anyhow::ensure!(
        owner.mode == owner::CommandTaskTerminalInstallMode::Current,
        "Running Current owner/State unavailable"
    );
    let target = source.original_monitor_binding_target()?;
    let fresh = crate::runtime_db::child_task_terminal::bind_original_child_target_tx(
        tx,
        &source,
        target.target_id(),
        target.binding_delivery_id(),
        target.binding_turn_baseline(),
    )?;
    anyhow::ensure!(target.same_target(&fresh), "Running Current target changed");
    Ok(())
}
pub(super) fn replay_tx(
    tx: &Transaction<'_>,
    prepared: &PreparedInputTransition,
) -> Result<Option<InputMutationExecution<TransitionCommit>>> {
    let running = running(prepared)?;
    let source = running
        .source
        .upgrade()
        .context("Running replay source unavailable")?;
    prepared.validate_original_child_running(&source)?;
    let Some(receipt) = lookup_input_mutation_receipt_tx(tx, prepared.descriptor())? else {
        return Ok(None);
    };
    anyhow::ensure!(
        matches!(&receipt.outcome.result, InputMutationResult::Task {task_id,deletion:None,stop:None}
            if task_id == &running.intent.original.admitted.key.id),
        "Running replay returned another whole outcome"
    );
    Ok(Some(InputMutationExecution::Replayed { receipt }))
}
