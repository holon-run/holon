//! Cold original deletion metadata ACKs; Scheduling remains explicitly unready.
use super::*;
use crate::runtime_db::scheduling_snapshot::{DeletionSchedulingAck, DeletionSchedulingSelection};
enum Operation {
    Timer(String),
    ParentTimers,
    Trigger(String),
}
impl RuntimeHost {
    pub(super) async fn cancel_deletion_timers(
        &self,
        agent: &str,
        job: &AgentDeletionJob,
        now: chrono::DateTime<Utc>,
    ) -> Result<usize> {
        if job.mode == AgentDeletionMode::ParentCleanup {
            return self
                .commit_deletion_scheduling_operation(agent, job, Operation::ParentTimers, now)
                .await;
        }
        self.maintain_deletion_scheduling_rows(agent, job, DeletionSchedulingSelection::Timers, now)
            .await
    }
    pub(super) async fn revoke_deletion_triggers(
        &self,
        agent: &str,
        job: &AgentDeletionJob,
        now: chrono::DateTime<Utc>,
    ) -> Result<usize> {
        self.maintain_deletion_scheduling_rows(
            agent,
            job,
            DeletionSchedulingSelection::ExternalTriggers,
            now,
        )
        .await
    }
    async fn maintain_deletion_scheduling_rows(
        &self,
        agent: &str,
        job: &AgentDeletionJob,
        selection: DeletionSchedulingSelection,
        now: chrono::DateTime<Utc>,
    ) -> Result<usize> {
        ensure_unloaded(self, agent).await?;
        let ledger = self.bridge().input_evidence_budget()?;
        // This existing bounded identity/State header is metadata discovery,
        // not Task membership, business authority or an invented incarnation.
        let scope = self
            .runtime_db()
            .deletion_task_scope_with_budget(agent, &ledger)?;
        let mut count = 0usize;
        loop {
            let batch = self
                .runtime_db()
                .deletion_scheduling_batch(&scope, job, selection, &ledger)?;
            if batch.ids.is_empty() {
                break;
            }
            for id in &batch.ids {
                let operation = match selection {
                    DeletionSchedulingSelection::Timers => Operation::Timer(id.clone()),
                    DeletionSchedulingSelection::ExternalTriggers => Operation::Trigger(id.clone()),
                };
                count = count
                    .checked_add(
                        self.commit_deletion_scheduling_operation(agent, job, operation, now)
                            .await?,
                    )
                    .context("deletion Scheduling count overflow")?;
            }
        }
        Ok(count)
    }
    async fn commit_deletion_scheduling_operation(
        &self,
        agent: &str,
        job: &AgentDeletionJob,
        operation: Operation,
        now: chrono::DateTime<Utc>,
    ) -> Result<usize> {
        ensure_unloaded(self, agent).await?;
        let ledger = self.bridge().input_evidence_budget()?;
        let scope = self
            .runtime_db()
            .deletion_task_scope_with_budget(agent, &ledger)?;
        let original_job = job.clone();
        let original_scope = scope.clone();
        let budget = ledger.clone();
        let ack: DeletionSchedulingAck = self
            .commit_deletion_metadata(
                agent.into(),
                Some(scope.identity_incarnation),
                vec![],
                vec![],
                true,
                move |host| match operation {
                    Operation::Timer(id) => host.runtime_db().cancel_timer_for_deletion(
                        &original_scope,
                        &original_job,
                        &id,
                        &budget,
                    ),
                    Operation::ParentTimers => host.runtime_db().cancel_parent_cleanup_timers(
                        &original_scope,
                        &original_job,
                        now,
                        &budget,
                    ),
                    Operation::Trigger(id) => host.runtime_db().revoke_trigger_for_deletion(
                        &original_scope,
                        &original_job,
                        &id,
                        now,
                        &budget,
                    ),
                },
            )
            .await?;
        // Actual keys/invalidation are qualification ACKs only. This actor
        // publishes KnownMetadata, never a Scheduling Ready view.
        let changed = ack.changed;
        debug!(
            agent_id = agent,
            changed,
            qualified_keys = ack.qualified_actual_keys.len(),
            invalidated = ack.invalidation.is_some(),
            "maintained original deletion Scheduling namespace"
        );
        drop(ack);
        Ok(changed)
    }
}
async fn ensure_unloaded(host: &RuntimeHost, agent: &str) -> Result<()> {
    anyhow::ensure!(
        host.try_get_loaded_runtime(agent).await.is_none(),
        "deletion Scheduling cleanup requires the original unloaded boundary"
    );
    Ok(())
}
#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod tests;
