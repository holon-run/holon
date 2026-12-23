//! An authentic monitor may persist its exact recovery parameters before Running.
use super::*;
use crate::runtime::OriginalChildTaskProducer;
use crate::runtime_db::{command_task_terminal as owner, task_snapshot as tasks};
use std::sync::{Arc, Weak};

#[derive(Debug, serde::Serialize)]
pub(crate) struct OriginalChildMonitorBindingIntent {
    pub(crate) original: crate::runtime_db::child_task_terminal::OriginalChildTaskAddress,
    before: owner::OriginalCommandTaskBefore,
    task_digest: String,
}
#[derive(Debug, serde::Serialize)]
pub(super) struct PreparedOriginalChildMonitorBinding {
    intent: OriginalChildMonitorBindingIntent,
    #[serde(skip)]
    source: Weak<OriginalChildTaskProducer>,
}
impl PreparedInputTransition {
    pub(crate) fn original_child_monitor_binding(
        &self,
    ) -> Option<&OriginalChildMonitorBindingIntent> {
        let InputTransitionCommand::Task(task) = self.command.as_ref() else {
            return None;
        };
        task.original_child_binding
            .as_ref()
            .map(|binding| &binding.intent)
    }
    pub(crate) fn prepare_original_child_monitor_binding_tx(
        tx: &Transaction<'_>,
        source: &Arc<OriginalChildTaskProducer>,
        at: chrono::DateTime<chrono::Utc>,
    ) -> Result<Option<Self>> {
        let scope = &source.address().scope;
        let observed = owner::observe_original_owner_tx(tx, scope)?;
        if observed.mode != owner::CommandTaskTerminalInstallMode::Current {
            return Ok(None);
        }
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
            "binding changed actual target incarnation/association"
        );
        let key = &source.address().admitted.key;
        let keys = std::collections::BTreeSet::from([key.clone()]);
        let proof = tasks::prepare_existing_task_maintenance_tx(tx, scope, &keys)?;
        let current = proof.qualified_task_before(&key.id)?;
        if !source.validate_monitor_binding_current(current)? {
            return Ok(None);
        }
        let actual = tasks::prepare_task_sql_readback_tx(tx, scope, &key.id)?;
        anyhow::ensure!(
            &actual.task == current,
            "binding qualified Task readback differs"
        );
        let task = source.project_original_monitor_binding(current, at)?;
        let command = TaskTransitionCommand {
            agent_id: scope.agent_id.clone(),
            expected_owner_incarnation: scope.identity_incarnation,
            task,
            agent_deletion: None,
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
            commit_on_idempotent: true,
            fault: None,
        };
        let task_digest = canonical_command_digest(&command.task)?;
        let before = owner::OriginalCommandTaskBefore {
            content_digest: actual.content_digest,
            projection_digest: actual.projection_digest,
        };
        let mut prepared_task =
            PreparedTaskTransition::new(command, Default::default(), false, None, None)?;
        prepared_task.original_child_binding = Some(PreparedOriginalChildMonitorBinding {
            intent: OriginalChildMonitorBindingIntent {
                original: source.address().clone(),
                before,
                task_digest,
            },
            source: Arc::downgrade(source),
        });
        Ok(Some(Self::task(
            scope.clone(),
            format!("child-binding:{}", source.address().lease_id),
            at,
            prepared_task,
        )?))
    }
}
fn binding(prepared: &PreparedInputTransition) -> Result<&PreparedOriginalChildMonitorBinding> {
    let InputTransitionCommand::Task(task) = prepared.command.as_ref() else {
        anyhow::bail!("binding omitted Task facade")
    };
    anyhow::ensure!(
        task.stop_intent.is_none()
            && task.original_child_running.is_none()
            && task.original_child_terminal.is_none()
            && task.original_command_terminal.is_none()
            && task.child.is_none()
            && !task.synchronize_execution_protocol,
        "binding combined a lifecycle or execution facet"
    );
    let command = &task.command;
    anyhow::ensure!(
        command.agent_deletion.is_none()
            && command.task_result_settlement.is_none()
            && command.queue_entry.is_none()
            && command.work_items.is_empty()
            && command.expected_wait_conditions.is_empty()
            && command.wait_conditions.is_empty()
            && command.agent_state.is_none()
            && command.message_evidence.is_empty()
            && command.audit_events.is_empty()
            && command.index_changes.is_empty()
            && !command.notify_scheduler,
        "binding combined another business write"
    );
    task.original_child_binding
        .as_ref()
        .context("original monitor binding facet absent")
}
pub(super) fn validate_task_proof(
    prepared: &PreparedInputTransition,
    proof: &tasks::TaskWriteProof,
) -> Result<()> {
    let binding = binding(prepared)?;
    let source = binding
        .source
        .upgrade()
        .context("original binding source unavailable")?;
    anyhow::ensure!(
        source.address() == &binding.intent.original,
        "binding changed original source"
    );
    proof.validate_original_producer_before(
        &binding.intent.original.scope,
        &binding.intent.original.admitted.key.id,
        &binding.intent.before.content_digest,
        &binding.intent.before.projection_digest,
    )?;
    let before = proof.task_before(&binding.intent.original.admitted.key.id)?;
    anyhow::ensure!(
        source.validate_monitor_binding_current(before)?,
        "binding current Task/target unavailable"
    );
    let InputTransitionCommand::Task(task) = prepared.command.as_ref() else {
        unreachable!()
    };
    anyhow::ensure!(
        canonical_command_digest(&task.command.task)? == binding.intent.task_digest,
        "binding desired Task body changed"
    );
    source
        .source_view()?
        .validate_generation(&task.command.task)?;
    Ok(())
}
pub(super) fn preflight_current_entry_tx(
    tx: &Transaction<'_>,
    prepared: &PreparedInputTransition,
) -> Result<()> {
    let binding = binding(prepared)?;
    let source = binding
        .source
        .upgrade()
        .context("original binding source unavailable")?;
    anyhow::ensure!(
        source.address() == &binding.intent.original,
        "binding Current source differs"
    );
    let scope = &binding.intent.original.scope;
    let owner = owner::observe_original_owner_tx(tx, scope)?;
    anyhow::ensure!(
        owner.mode == owner::CommandTaskTerminalInstallMode::Current,
        "original monitor binding owner is unavailable"
    );
    let target = source.original_monitor_binding_target()?;
    let fresh = crate::runtime_db::child_task_terminal::bind_original_child_target_tx(
        tx,
        &source,
        target.target_id(),
        target.binding_delivery_id(),
        target.binding_turn_baseline(),
    )?;
    anyhow::ensure!(
        target.same_target(&fresh),
        "binding Current target incarnation/association changed"
    );
    Ok(())
}

pub(super) fn replay_tx(
    tx: &Transaction<'_>,
    prepared: &PreparedInputTransition,
) -> Result<Option<InputMutationExecution<TransitionCommit>>> {
    let binding = binding(prepared)?;
    let source = binding
        .source
        .upgrade()
        .context("original binding source unavailable")?;
    anyhow::ensure!(
        &binding.intent.original == source.address(),
        "binding replay changed original source"
    );
    let Some(receipt) = lookup_input_mutation_receipt_tx(tx, prepared.descriptor())? else {
        return Ok(None);
    };
    anyhow::ensure!(
        matches!(&receipt.outcome.result,InputMutationResult::Task{task_id,deletion:None,stop:None}
        if task_id==&binding.intent.original.admitted.key.id),
        "binding replay returned another outcome"
    );
    Ok(Some(InputMutationExecution::Replayed { receipt }))
}

/// Metadata for an already accepted physical monitor. This proof neither
/// inserts a Task nor admits Message/Queue work across a cleanup fence.
pub(in crate::runtime_db) struct ExistingOriginalChildBindingWriteProof<'a, 'tx, 'conn> {
    tx: &'tx Transaction<'conn>,
    before: &'a crate::types::TaskRecord,
    after: &'a crate::types::TaskRecord,
}
impl ExistingOriginalChildBindingWriteProof<'_, '_, '_> {
    pub(in crate::runtime_db) fn validate_transaction(&self, tx: &Transaction<'_>) -> Result<()> {
        anyhow::ensure!(
            std::ptr::eq(self.tx, tx),
            "child binding write crossed actual transaction"
        );
        Ok(())
    }
    pub(in crate::runtime_db) fn validate_existing(
        &self,
        tx: &Transaction<'_>,
        before: &crate::types::TaskRecord,
        after: &crate::types::TaskRecord,
    ) -> Result<()> {
        self.validate_transaction(tx)?;
        anyhow::ensure!(
            self.before == before && self.after == after,
            "child binding write changed exact before/after"
        );
        Ok(())
    }
}
pub(super) fn existing_write_proof_tx<'a, 'tx, 'conn>(
    tx: &'tx Transaction<'conn>,
    prepared: &'a PreparedInputTransition,
    proof: &'a tasks::TaskWriteProof,
) -> Result<ExistingOriginalChildBindingWriteProof<'a, 'tx, 'conn>> {
    validate_task_proof(prepared, proof)?;
    let InputTransitionCommand::Task(task) = prepared.command.as_ref() else {
        unreachable!()
    };
    let before = proof.task_before(&task.command.task.id)?;
    let after = &task.command.task;
    anyhow::ensure!(
        before.id == after.id
            && before.agent_id == after.agent_id
            && before.kind == after.kind
            && before.status == after.status
            && before.created_at == after.created_at
            && before.parent_message_id == after.parent_message_id
            && before.work_item_id == after.work_item_id
            && before.summary == after.summary
            && before.recovery == after.recovery
            && after.updated_at >= before.updated_at,
        "child binding changed a non-metadata Task field"
    );
    for name in [
        "task_rejoin",
        "rejoin_obligation_id",
        "rejoin_generation",
        "parent_turn_id",
        "work_item_id",
        "cancel_requested",
        "force_stop_requested",
    ] {
        anyhow::ensure!(
            before.detail.as_ref().and_then(|v| v.get(name))
                == after.detail.as_ref().and_then(|v| v.get(name)),
            "child binding changed protected Task detail"
        );
    }
    Ok(ExistingOriginalChildBindingWriteProof { tx, before, after })
}

pub(super) fn existing_input_projection_tx(
    tx: &Transaction<'_>,
    prepared: &PreparedInputTransition,
    scope: &InputEvidenceScope,
) -> Result<crate::runtime_db::input_evidence_snapshot::ExistingAdmissionInputProof> {
    let prepared_binding = binding(prepared)?;
    let source = prepared_binding
        .source
        .upgrade()
        .context("original binding source unavailable")?;
    anyhow::ensure!(
        &prepared_binding.intent.original.scope == scope
            && source.address() == &prepared_binding.intent.original,
        "metadata-only binding crossed original input scope"
    );
    // There is no Message, Turn, Queue, pending ticket or Input write in this
    // facet. This empty D3 projection cannot grant active Task write authority.
    crate::runtime_db::input_evidence_snapshot::ExistingAdmissionInputProof::prepare_tx(
        tx,
        scope,
        BTreeSet::new(),
        BTreeSet::new(),
    )
}
