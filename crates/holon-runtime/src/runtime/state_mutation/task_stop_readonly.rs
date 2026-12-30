//! Preserve only the authentic initial Stop's reserved readonly member.
use super::*;
use crate::runtime_db::task_stop::{
    observe_task_stop_readonly_identity_tx, TaskStopChildTarget, TaskStopReadonlyIdentity,
};

#[derive(Debug)]
pub(in crate::runtime) struct InitialTaskStopReadonlyMember {
    observation: TaskStopReadonlyIdentity,
    known: KnownCommit,
}
impl InitialTaskStopReadonlyMember {
    pub(in crate::runtime) fn target(&self) -> &TaskStopChildTarget {
        self.observation.target()
    }
    pub(in crate::runtime) fn known(&self) -> KnownCommit {
        self.known.clone()
    }
    pub(in crate::runtime) fn runtime(&self) -> Option<&Arc<RuntimeMutationFacts>> {
        match &self.known {
            KnownCommit::State { runtime, .. } => runtime.as_ref(),
            _ => None,
        }
    }
}

impl RuntimeMutation {
    pub(super) fn validate_initial_readonly_stop(
        &self,
        prepared: &crate::runtime_db::transitions::PreparedInputTransition,
    ) -> Result<()> {
        for member in &self.task_stop_readonly {
            let original = prepared
                .initial_task_stop_intent()
                .context("readonly child requires the initial Stop intent")?;
            anyhow::ensure!(
                original.child.as_ref() == Some(member.target())
                    && original.task.scope == self.input_evidence_scope(),
                "readonly owner differs from the initial Stop child"
            );
        }
        Ok(())
    }
}

impl RuntimeHandle {
    /// This reserves a readonly group, but grants no child write/State authority.
    #[inline(never)]
    pub(in crate::runtime) fn begin_task_stop_with_readonly_child<'a>(
        &'a self,
        child: Option<&'a TaskStopChildTarget>,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<RuntimeMutation>> + Send + 'a>>
    {
        Box::pin(async move {
            let Some(child) = child else {
                return self.begin_mutation().await;
            };
            anyhow::ensure!(
                child.parent_agent_id == self.inner.mutation_owner.agent_id()
                    && child.scope.agent_id != child.parent_agent_id
                    && child.scope.identity_incarnation > 0,
                "readonly Stop child is not a distinct original child"
            );
            let owner = match &self.inner.host_bridge {
                Some(bridge) => bridge
                    .mutation_owner_for(&child.scope.agent_id, child.scope.identity_incarnation)?,
                None => self
                    .inner
                    .standalone_related_mutation_owners
                    .current_owner(&child.scope.agent_id, child.scope.identity_incarnation)?,
            };
            self.begin_mutation_with_owners_inner(
                vec![self.inner.mutation_owner.clone(), owner],
                Some(child),
            )
            .await
        })
    }
    pub(super) async fn prepare_initial_stop_readonly_member(
        &self,
        reservation: &MutationReservation,
        target: &TaskStopChildTarget,
    ) -> Result<Arc<InitialTaskStopReadonlyMember>> {
        anyhow::ensure!(
            reservation.agent_id() == target.scope.agent_id
                && reservation.identity_incarnation() == target.scope.identity_incarnation,
            "readonly Stop reservation differs"
        );
        let observation = self
            .inner
            .runtime_db
            .transaction(|tx| observe_task_stop_readonly_identity_tx(tx, target))?;
        let root = reservation.capture_ready_snapshot()?;
        let known = if observation.state_present() == Some(true) {
            if let Some(root) = root {
                let runtime = if let Some(bridge) = &self.inner.host_bridge {
                    if let Some(runtime) = bridge.runtime_for_mutation(reservation).await? {
                        Some(Arc::new(
                            runtime
                                .prepare_external_input_facts(
                                    reservation,
                                    root.state.clone(),
                                    root.episodes.clone(),
                                    root.scheduler_observer.clone(),
                                )
                                .await?,
                        ))
                    } else {
                        None
                    }
                } else {
                    None
                };
                KnownCommit::State {
                    state: root.state.clone(),
                    episodes: root.episodes.clone(),
                    scheduler_observer: root.scheduler_observer.clone(),
                    work: root.work.clone(),
                    tasks: root.tasks.clone(),
                    scheduling: root.scheduling.clone(),
                    runtime,
                }
            } else {
                KnownCommit::Metadata(Arc::new(IdentityMutationFacts {
                    identity: Some(observation.identity().clone()),
                    state: None,
                }))
            }
        } else {
            KnownCommit::Metadata(Arc::new(IdentityMutationFacts {
                identity: Some(observation.identity().clone()),
                state: None,
            }))
        };
        Ok(Arc::new(InitialTaskStopReadonlyMember {
            observation,
            known,
        }))
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "task_stop_readonly/tests.rs"]
mod tests;
