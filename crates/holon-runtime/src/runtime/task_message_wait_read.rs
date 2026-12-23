//! Current AgentMessageWait decisions never acquire a durable Task body.
use super::*;

impl RuntimeHandle {
    pub(in crate::runtime) fn validate_agent_message_wait_task(
        &self,
        original: &TaskRecord,
        current: &TaskRecord,
    ) -> Result<()> {
        anyhow::ensure!(
            original.agent_id == self.inner.mutation_owner.agent_id()
                && current.agent_id == original.agent_id,
            crate::runtime_db::task_snapshot::TaskSnapshotError::ForeignRecord(TaskKey::new(
                TaskFamily::Task,
                &original.id
            )),
        );
        anyhow::ensure!(
            current.id == original.id
                && current.kind == crate::types::TaskKind::AgentMessageWait
                && original.kind == current.kind,
            crate::runtime_db::task_snapshot::TaskSnapshotError::CanonicalChanged(TaskKey::new(
                TaskFamily::Task,
                &original.id
            )),
        );
        Ok(())
    }

    pub(in crate::runtime) fn validate_agent_message_wait_generation(
        &self,
        original: &TaskRecord,
        current: &TaskRecord,
    ) -> Result<()> {
        fn field<'a>(task: &'a TaskRecord, name: &str) -> Option<&'a serde_json::Value> {
            task.detail.as_ref().and_then(|value| value.get(name))
        }
        let has_rejoin_contract = ["task_rejoin", "rejoin_obligation_id", "rejoin_generation"]
            .into_iter()
            .any(|name| field(original, name).is_some() || field(current, name).is_some());
        // A parser may add parent_turn_id as provenance without a rejoin contract.
        // Markers must describe the exact creator shape or a complete valid fence.
        let same_rejoin = !has_rejoin_contract
            || ([
                "task_rejoin",
                "rejoin_obligation_id",
                "rejoin_generation",
                "parent_turn_id",
            ]
            .into_iter()
            .all(|name| field(current, name) == field(original, name))
                && (super::super::tasks::unbound_task_rejoin_generation(original).is_some_and(
                    |generation| {
                        super::super::tasks::unbound_task_rejoin_generation(current)
                            == Some(generation)
                    },
                ) || original.rejoin_fence().ok().is_some_and(|original_fence| {
                    current.rejoin_fence().ok().as_ref() == Some(&original_fence)
                })));
        anyhow::ensure!(
            current.work_item_id == original.work_item_id
                && current.recovery == original.recovery
                && same_rejoin,
            crate::runtime_db::task_snapshot::TaskSnapshotError::CanonicalChanged(TaskKey::new(
                TaskFamily::Task,
                &original.id
            )),
        );
        Ok(())
    }
}

#[cfg(test)]
#[path = "task_message_wait_read_tests.rs"]
mod tests;
