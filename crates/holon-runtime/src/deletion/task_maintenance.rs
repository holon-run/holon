//! Cold deletion keeps original per-Task SQL and metadata publication ordering.
use super::*;
#[cfg(test)]
use crate::runtime::resident_input_evidence::InputEvidenceScope;
use crate::runtime_db::task_snapshot::DeletionTaskAck;
impl RuntimeHost {
    pub(super) async fn terminalize_deletion_tasks(
        &self,
        agent_id: &str,
        job: &AgentDeletionJob,
        now: chrono::DateTime<Utc>,
    ) -> Result<usize> {
        anyhow::ensure!(
            self.try_get_loaded_runtime(agent_id).await.is_none(),
            "deletion Task cleanup requires the original unloaded Quiesce boundary"
        );
        let ledger = self.bridge().input_evidence_budget()?;
        let scope = self
            .runtime_db()
            .deletion_task_scope_with_budget(agent_id, &ledger)?;
        let mut changed = 0usize;
        loop {
            let batch = self
                .runtime_db()
                .deletion_task_batch(&scope, job, &ledger)?;
            if batch.ids.is_empty() {
                break;
            }
            for id in &batch.ids {
                let frozen_job = job.clone();
                let frozen_scope = scope.clone();
                let task_id = id.clone();
                let budget = ledger.clone();
                let ack: DeletionTaskAck = self
                    .commit_deletion_metadata(
                        agent_id.into(),
                        Some(scope.identity_incarnation),
                        vec![],
                        vec![],
                        true,
                        move |host| {
                            host.runtime_db().cancel_task_for_deletion(
                                &frozen_scope,
                                &frozen_job,
                                &task_id,
                                now,
                                &budget,
                            )
                        },
                    )
                    .await?;
                changed = changed
                    .checked_add(usize::from(ack.changed))
                    .context("deletion Task count overflow")?;
                // No Task body survives the ACK; KnownMetadata keeps TaskNone.
                drop(ack);
            }
        }
        Ok(changed)
    }
}
#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod tests;

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod scope_budget_tests;
