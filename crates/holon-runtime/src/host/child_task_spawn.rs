//! Only the existing accepted source can register this finite Host worker.
use super::*;
use crate::runtime::OriginalChildTaskProducer;
impl RuntimeHostBridge {
    pub(crate) async fn start_original_child_spawn(
        &self,
        runtime: RuntimeHandle,
        source: Arc<OriginalChildTaskProducer>,
    ) -> Result<()> {
        let host = self.host()?;
        anyhow::ensure!(
            runtime.instance_incarnation() == source.address().scope.identity_incarnation
                && runtime.instance_agent_id() == source.address().scope.agent_id
                && runtime.instance_owner_epoch() == source.address().owner_epoch,
            "original spawn runtime scope differs"
        );
        let spawn = source
            .original_child_spawn()
            .context("owned child spawn plan absent")?;
        let _registration = spawn.registration.lock().await;
        if source.original_child_spawn_registered() || source.original_child_spawn_completed() {
            #[cfg(test)]
            source
                .wait_original_spawn_registration_return_gate_for_test()
                .await?;
            return Ok(());
        }
        let worker = source.clone();
        let claim = source.clone();
        // Reuse the original Open fence and external owned-worker registry.
        // Claim is synchronous under that fence, before the first kernel await.
        let result = host
            .register_owned_external_mutation(
                async move {
                    let outcome = runtime
                        .perform_original_child_spawn_kernel(worker.clone())
                        .await;
                    worker.record_original_child_spawn_completion(outcome)
                },
                move || claim.claim_original_child_spawn_registration(),
            )
            .await;
        match result {
            Ok(result) => {
                drop(result);
                #[cfg(test)]
                source
                    .wait_original_spawn_registration_return_gate_for_test()
                    .await?;
                Ok(())
            }
            Err(error) if source.original_child_spawn_cancellation_error(&error) => Err(error),
            Err(error) => source.record_original_child_spawn_completion(Err(error)),
        }
    }
    pub(crate) async fn spawn_child_task_for_original_source(
        &self,
        parent_runtime: RuntimeHandle,
        source: &OriginalChildTaskProducer,
        task: &TaskRecord,
        prompt: String,
        authority: AuthorityClass,
        worktree: bool,
        model: AgentModelResolution,
    ) -> Result<ChildTaskSpawn> {
        let host = self.host()?;
        anyhow::ensure!(
            source.original_child_spawn_registered(),
            "original spawn has no registered Host worker"
        );
        source
            .validate_original_child_spawn_command(task, &prompt, &authority, worktree, &model)?;
        host.spawn_child_task_inner(
            parent_runtime,
            task,
            prompt,
            authority,
            worktree,
            None,
            None,
            model,
            Some(source),
        )
        .await
    }
}

impl RuntimeHostBridge {
    pub(crate) async fn handoff_original_child_spawn_without_start(
        &self,
        source: &Arc<OriginalChildTaskProducer>,
        token: &crate::runtime::OriginalChildSpawnNoStart,
        _request: &crate::runtime_db::task_snapshot::TaskDomainLoadRequest,
    ) -> Result<bool> {
        use crate::runtime_db::task_snapshot::TaskDomainLoadRequest;
        let host = self.host()?;
        anyhow::ensure!(
            token.matches_original(source),
            "unstarted Host handoff crossed source"
        );
        let scope = &source.address().scope;
        let held = host
            .reserve_mutation_scopes(&[(scope.agent_id.clone(), scope.identity_incarnation)])
            .await?;
        let proof = host.runtime_db().transaction(|tx| {
            crate::runtime_db::child_task_terminal::observe_original_child_spawn_no_start_handoff_tx(
                tx, source, token,
            )
        })?;
        let Some(proof) = proof else { return Ok(false) };
        source.acknowledge_unstarted_child_handoff(token, &proof)?;
        drop(held);
        Ok(true)
    }
}
