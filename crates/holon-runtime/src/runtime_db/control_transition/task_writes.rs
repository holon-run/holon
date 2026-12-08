//! Task/result facts join the original Control transaction and original receipt.
use super::*;
use crate::runtime::{
    input_evidence_budget::InputEvidenceBudgetLedger,
    resident_input_evidence::InputEvidenceScope,
    resident_task::{CommittedTaskDelta, TaskFamily, TaskKey},
};
use crate::runtime_db::{task_result_settlement as result, task_snapshot as tasks};
use std::collections::BTreeMap;

pub(super) struct ControlTaskWrites<'tx, 'connection> {
    proof: tasks::TaskWriteProof,
    allowed: BTreeSet<TaskKey>,
    observations: BTreeSet<TaskKey>,
    actual: BTreeSet<TaskKey>,
    pending: BTreeMap<String, result::PreparedTaskResultMutation<'tx, 'connection>>,
    request: tasks::TaskDomainLoadRequest,
}
pub(super) struct ControlTaskFacts {
    pub(super) delta: CommittedTaskDelta,
    pub(super) actual: BTreeSet<TaskKey>,
    pub(super) observations: BTreeSet<TaskKey>,
}

pub(super) fn prepare_control_task_writes_tx<'tx, 'connection>(
    tx: &'tx Transaction<'connection>,
    command: &PreparedControl,
    request: &tasks::TaskDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<ControlTaskWrites<'tx, 'connection>> {
    let scope = InputEvidenceScope {
        agent_id: command.key.agent_id.clone(),
        identity_incarnation: command.key.identity_incarnation,
    };
    let limits = result::TaskResultWriteLimits {
        record_limit: request.record_limit,
        byte_limit: request.byte_limit,
    };
    let mut pending = BTreeMap::new();
    let mut candidates = BTreeSet::new();
    for planned in &command.task_results {
        candidates.insert(TaskKey::new(TaskFamily::Task, &planned.task.id));
        if let Some(record) = TaskResultSettlementRecord::pending(
            &planned.task,
            &planned.message,
            command.prepared_at,
        )? {
            let operation = result::prepare_upsert_pending_tx(tx, &planned.task, &record, limits)?;
            candidates.extend(
                operation
                    .candidate_result_ids()
                    .iter()
                    .map(|id| TaskKey::new(TaskFamily::ResultSettlement, id)),
            );
            ensure!(
                pending.insert(planned.task.id.clone(), operation).is_none(),
                "duplicate Control Task target"
            );
        }
    }
    // A pure Interrupt/Settle can change activation metadata with no Result SQL
    // write. Observe only those exact affected original activation addresses.
    for command in &command.execution_commands {
        let attempt = match command {
            ExecutionProtocolCommand::Admit(c) => Some(c.attempt.attempt_id.as_str()),
            ExecutionProtocolCommand::Settle(c) => Some(c.outcome.attempt_id.as_str()),
            ExecutionProtocolCommand::Interrupt(c) => Some(c.attempt_id.as_str()),
            ExecutionProtocolCommand::RecoverInterruptedTaskResultClaim(c) => {
                Some(c.attempt_id.as_str())
            }
            ExecutionProtocolCommand::RecoverUnadvancedTaskResultClaim(c) => {
                Some(c.attempt_id.as_str())
            }
            _ => None,
        };
        if let Some(attempt) = attempt {
            let mut query = tx.prepare("SELECT result_identity FROM task_result_settlements WHERE agent_id=?1 AND activation_id=?2 ORDER BY result_identity")?;
            for id in query.query_map(params![scope.agent_id, attempt], |row| {
                row.get::<_, String>(0)
            })? {
                candidates.insert(TaskKey::new(TaskFamily::ResultSettlement, id?));
            }
        }
    }
    let mut allowed = tasks::qualified_task_recovery_selectors_tx(tx, &scope, &candidates)?;
    let mut observations = BTreeSet::new();
    for key in &candidates {
        if tasks::checkpoint_material_size_on(tx, key)?.is_some() {
            observations.insert(key.clone());
        }
    }
    // Control business admission remains Active-only. Only the authenticated
    // original terminal command for an existing qualified Task can grant its
    // new Result. Existing raw neighbors keep their original cleanup semantics.
    for operation in pending.values() {
        let original = operation.upsert_pending_view()?;
        let key = TaskKey::new(
            TaskFamily::ResultSettlement,
            &original.record().result_identity,
        );
        if tasks::checkpoint_material_size_on(tx, &key)?.is_none()
            && allowed.contains(&TaskKey::new(TaskFamily::Task, &original.task().id))
        {
            allowed.insert(key);
        }
    }
    let proof = tasks::prepare_task_write_tx(tx, &scope, &allowed)?;
    tasks::preflight_task_write_snapshot_with_budget_tx(tx, &proof, request, ledger)?
        .require_current()?;
    Ok(ControlTaskWrites {
        proof,
        allowed,
        observations,
        actual: BTreeSet::new(),
        pending,
        request: request.clone(),
    })
}

impl ControlTaskWrites<'_, '_> {
    pub(super) fn task_written(&mut self, task_id: &str) {
        self.actual.insert(TaskKey::new(TaskFamily::Task, task_id));
    }
    pub(super) fn execute_pending(&mut self, task_id: &str) -> Result<()> {
        if let Some(operation) = self.pending.remove(task_id) {
            let ack = operation.execute()?;
            ensure!(
                matches!(ack.outcome, result::TaskResultWriteOutcome::Changed(_)),
                "Control pending outcome differs"
            );
            self.actual.extend(
                ack.actual_result_ids
                    .into_iter()
                    .map(|id| TaskKey::new(TaskFamily::ResultSettlement, id)),
            );
        }
        Ok(())
    }
    pub(super) fn finish(
        self,
        tx: &Transaction<'_>,
        final_state: &AgentState,
        ledger: &InputEvidenceBudgetLedger,
    ) -> Result<ControlTaskFacts> {
        ensure!(
            self.pending.is_empty(),
            "Control omitted its closed Result operation"
        );
        let selected: BTreeSet<_> = self.actual.intersection(&self.allowed).cloned().collect();
        let facts = tasks::register_task_writes_with_budget_tx(
            tx,
            &self.proof,
            &selected,
            final_state,
            &self.request,
            ledger,
        )?;
        Ok(ControlTaskFacts {
            delta: facts.delta,
            actual: self.actual,
            observations: self.observations,
        })
    }
}
