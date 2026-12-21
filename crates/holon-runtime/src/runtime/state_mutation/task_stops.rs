//! Typed Stop ACKs retain their original result before notification awaits.
use super::*;
use crate::runtime_db::{
    input_mutation_receipts::{InputMutationFamily, InputMutationResult, TaskStopReceiptBinding},
    task_stop::{TaskStopPhaseAck, TaskStopPhaseInstallMode},
    transitions::PreparedInputTransition,
};

pub(in crate::runtime) struct TaskStopInitialRead {
    pub(in crate::runtime) binding: TaskStopReceiptBinding,
}
pub(in crate::runtime) struct TaskStopPhaseRead {
    pub(in crate::runtime) ack: Box<TaskStopPhaseAck>,
}
impl RuntimeMutation {
    /// The initial command cannot signal, admit its Result, or delete a child.
    pub(in crate::runtime) async fn commit_initial_task_stop(
        &mut self,
        prepared: PreparedInputTransition,
    ) -> Result<TaskStopInitialRead> {
        let original = prepared
            .initial_task_stop_intent()
            .context("initial TaskStop adapter requires its frozen intent")?;
        anyhow::ensure!(
            prepared.descriptor().family() == InputMutationFamily::Task
                && original.task.scope == self.input_evidence_scope(),
            "initial TaskStop adapter namespace differs"
        );
        let task_id = original.task.key.id.clone();
        let (commit, result) = self.commit_prepared_input_with_result(prepared).await?;
        let InputMutationResult::Task {
            task_id: actual,
            stop: Some(binding),
            deletion: None,
        } = result
        else {
            bail!("initial TaskStop receipt has another result family");
        };
        anyhow::ensure!(
            actual == task_id && binding.scope == self.input_evidence_scope(),
            "initial TaskStop ACK differs from the original Task"
        );
        self.runtime.apply_transition_commit(commit).await;
        Ok(TaskStopInitialRead { binding })
    }

    /// Sparse or retired phases must use the original owner's metadata actor.
    pub(in crate::runtime) async fn commit_current_task_stop_phase(
        &mut self,
        prepared: PreparedInputTransition,
    ) -> Result<TaskStopPhaseRead> {
        let prepared = prepared.for_ready_runtime_task_stop_phase()?;
        let (commit, result) = self.commit_prepared_input_with_result(prepared).await?;
        let InputMutationResult::TaskStopPhase { ack } = result else {
            bail!("TaskStop progress receipt has another result family");
        };
        anyhow::ensure!(
            ack.install_mode == TaskStopPhaseInstallMode::Current,
            "Ready TaskStop adapter received a sparse ACK"
        );
        self.runtime.apply_transition_commit(commit).await;
        Ok(TaskStopPhaseRead { ack })
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "task_stops/tests.rs"]
mod tests;
