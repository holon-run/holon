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
mod scope_budget_tests {
    use super::*;
    #[tokio::test]
    async fn deletion_task_rejects_bad_identity_and_state_without_size_quota() -> Result<()> {
        for table in ["agent_identities", "agent_states"] {
            let (_home, host) = crate::deletion::tests::metadata_test_host();
            let identity = crate::deletion::tests::metadata_identity(&host, "delete-scope-budget");
            let (_, mut job, _) = host.runtime_db().agent_deletions().begin(
                &identity.agent_id,
                identity.revision,
                "fixture",
                false,
            )?;
            job.status = AgentDeletionStatus::Running;
            job.phase = AgentDeletionPhase::Quiesce;
            host.runtime_db().agent_deletions().update(&job)?;
            let original: String = host.runtime_db().connection()?.query_row(
                &format!("SELECT payload_json FROM {table} WHERE agent_id=?1"),
                [&identity.agent_id],
                |r| r.get(0),
            )?;
            host.runtime_db().connection()?.execute(&format!("UPDATE {table} SET payload_json='{{'||hex(zeroblob(5*1024*1024)) WHERE agent_id=?1"),[&identity.agent_id])?;
            let result = host
                .terminalize_deletion_tasks(&identity.agent_id, &job, Utc::now())
                .await;
            if table == "agent_identities" {
                let error = result.err().context("bad scope identity accepted")?;
                assert!(format!("{error:#}").contains("deletion Task scope header is invalid"));
            } else {
                assert_eq!(
                    result?, 0,
                    "metadata-only empty Task inventory grants no State authority"
                );
            }
            let owner = host
                .bridge()
                .mutation_owner_for(&identity.agent_id, identity.incarnation)?;
            assert!(
                owner.capture().is_ok(),
                "no mutation ticket may begin before budget rejection"
            );
            host.runtime_db().connection()?.execute(
                &format!("UPDATE {table} SET payload_json=?1 WHERE agent_id=?2"),
                rusqlite::params![original, identity.agent_id],
            )?;
            assert_eq!(
                host.runtime_db()
                    .agent_deletions()
                    .latest_for_agent(&identity.agent_id)?
                    .unwrap(),
                job
            );
            host.shutdown().await?;
        }
        Ok(())
    }
}
