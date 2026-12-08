//! Task context reads use complete resident metadata and selected actual bodies.

use super::*;
use crate::runtime::{
    input_evidence_budget::InputEvidenceBudgetLedger,
    resident_task::{CapturedTasks, TaskReadError},
    task_reads::{active_task_records, admitted_results},
};
use std::collections::BTreeSet;

/// Exact sources needed by the original pending-result selector, including its
/// current-message/reply de-duplication and bounded unique reply prefix.
pub(crate) struct PendingTaskInputRoots {
    pub roots: BTreeSet<crate::runtime::resident_input_evidence::InputEvidenceKey>,
}

fn is_current_task_input(
    metadata: &crate::runtime::resident_task::TaskResultMetadata,
    current_message_id: &str,
) -> bool {
    metadata.message_id == current_message_id
        || metadata.reply_message_id.as_deref() == Some(current_message_id)
}

pub(crate) fn pending_task_input_roots(
    tasks: &CapturedTasks,
    state: &AgentState,
    current_message_id: &str,
) -> Result<PendingTaskInputRoots> {
    use crate::runtime::resident_input_evidence::{
        InputEvidenceFamily as Family, InputEvidenceKey as Key,
    };
    let activation = state
        .current_execution_binding
        .as_ref()
        .and_then(|b| b.activation_id.as_deref());
    for id in activation
        .and_then(|id| tasks.coverage.activation_result_ids.get(id))
        .into_iter()
        .flatten()
    {
        if !tasks.coverage.result_metadata.contains_key(id) {
            return Err(TaskReadError::NeedsPreparation(
                crate::runtime::resident_task::TaskKey::new(
                    crate::runtime::resident_task::TaskFamily::ResultSettlement,
                    id,
                ),
            )
            .into());
        }
    }
    let mut roots = BTreeSet::new();
    let Some(activation) = activation else {
        return Ok(PendingTaskInputRoots { roots });
    };
    let mut replies = BTreeSet::new();
    for record in admitted_results(tasks, activation)? {
        let metadata = &tasks.coverage.result_metadata[&record.result_identity];
        if is_current_task_input(metadata, current_message_id) {
            continue;
        }
        roots.insert(Key::new(Family::Message, &record.message_id));
        if let Some(reply) = &metadata.reply_message_id {
            if replies.insert(reply.clone()) {
                roots.insert(Key::new(Family::Message, reply));
            }
        }
    }
    Ok(PendingTaskInputRoots { roots })
}

impl ResidentContextInputs<'_> {
    fn task_inputs(&self) -> Result<&CapturedTasks> {
        self.tasks
            .ok_or_else(|| TaskReadError::IncompleteActive.into())
    }
    pub(super) fn resident_active_tasks(&self, agent_id: &str) -> Result<Vec<TaskRecord>> {
        self.check_scope(agent_id)?;
        let rows = active_task_records(self.task_inputs()?)?;
        Ok(rows.into_iter().cloned().collect())
    }
    pub(super) fn resident_admitted_settlements(
        &self,
        agent_id: &str,
        activation_id: &str,
    ) -> Result<Vec<TaskResultSettlementRecord>> {
        self.check_scope(agent_id)?;
        let rows = admitted_results(self.task_inputs()?, activation_id)?;
        Ok(rows.into_iter().cloned().collect())
    }
    pub(super) fn resident_admitted_settlement_inputs(
        &self,
        agent_id: &str,
        activation_id: &str,
        current_message_id: &str,
        reply_limit: usize,
    ) -> Result<Vec<AdmittedSettlementInput>> {
        self.check_scope(agent_id)?;
        let tasks = self.task_inputs()?;
        let mut rows = admitted_results(tasks, activation_id)?;
        // The selector excludes the current body and its result wrappers using
        // canonical Task metadata; excluded wrappers have no Input read grant.
        rows.retain(|record| {
            !is_current_task_input(
                &tasks.coverage.result_metadata[&record.result_identity],
                current_message_id,
            )
        });
        prepare_admitted_settlement_inputs(
            rows.into_iter().cloned().collect(),
            current_message_id,
            reply_limit,
            |id| self.history_message_by_id(id),
        )
    }
}
