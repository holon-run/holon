//! Standalone Result phases use the same original owner/witness/receipt protocol.
use super::*;
use crate::runtime_db::{
    task_result_settlement::TaskResultWriteOutcome,
    transitions::{PreparedTaskResultTransition, TaskResultOperation},
};

pub(in crate::runtime) struct TaskResultOutcomeRead {
    outcome: TaskResultWriteOutcome,
}
impl TaskResultOutcomeRead {
    pub(in crate::runtime) fn record(
        &self,
    ) -> Result<&Option<crate::runtime_db::TaskResultSettlementRecord>> {
        match &self.outcome {
            TaskResultWriteOutcome::Record(record) => Ok(record),
            _ => bail!("TaskResult original return type differs"),
        }
    }
    pub(in crate::runtime) fn records(
        &self,
    ) -> Result<&[crate::runtime_db::TaskResultSettlementRecord]> {
        match &self.outcome {
            TaskResultWriteOutcome::Records(records) => Ok(records),
            _ => bail!("TaskResult original return type differs"),
        }
    }
    pub(in crate::runtime) fn changed(self) -> Result<bool> {
        match self.outcome {
            TaskResultWriteOutcome::Changed(value) => Ok(value),
            _ => bail!("TaskResult original return type differs"),
        }
    }
    pub(in crate::runtime) fn unit(self) -> Result<()> {
        match self.outcome {
            TaskResultWriteOutcome::Unit => Ok(()),
            _ => bail!("TaskResult original return type differs"),
        }
    }
    pub(in crate::runtime) fn count(self) -> Result<usize> {
        match self.outcome {
            TaskResultWriteOutcome::Count(value) => Ok(value),
            _ => bail!("TaskResult original return type differs"),
        }
    }
}
impl RuntimeMutation {
    pub(in crate::runtime) async fn commit_task_result_operation(
        &mut self,
        operation: TaskResultOperation,
    ) -> Result<TaskResultOutcomeRead> {
        let command =
            PreparedTaskResultTransition::new(self.input_evidence_scope().agent_id, operation)?;
        let prepared = crate::runtime_db::transitions::PreparedInputTransition::task_result(
            self.input_evidence_scope(),
            crate::ids::audit_event_id(),
            self.runtime.now(),
            command,
        )?;
        self.commit_prepared_task_result(prepared).await
    }
    pub(in crate::runtime) async fn commit_prepared_task_result(
        &mut self,
        prepared: crate::runtime_db::transitions::PreparedInputTransition,
    ) -> Result<TaskResultOutcomeRead> {
        anyhow::ensure!(
            prepared.descriptor().family()
                == crate::runtime_db::input_mutation_receipts::InputMutationFamily::TaskResult,
            "TaskResult original descriptor has another family"
        );
        let (commit, result) = self.commit_prepared_input_with_result(prepared).await?;
        let crate::runtime_db::input_mutation_receipts::InputMutationResult::TaskResult { outcome } =
            result
        else {
            bail!("TaskResult ACK has another original result family")
        };
        let outcome = TaskResultOutcomeRead { outcome: *outcome };
        self.runtime.apply_transition_commit(commit).await;
        Ok(outcome)
    }
}
impl RuntimeHandle {
    #[inline(never)]
    pub(in crate::runtime) fn apply_task_result_operation<'a, S, F>(
        &'a self,
        _borrowed_material: S,
        freeze: F,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<TaskResultOutcomeRead>> + Send + 'a>,
    >
    where
        S: serde::Serialize + Send + 'a,
        F: FnOnce() -> TaskResultOperation + Send + 'a,
    {
        Box::pin(async move {
            let operation = freeze();
            let mut mutation = self.begin_mutation().await?;
            mutation.commit_task_result_operation(operation).await
        })
    }
}
