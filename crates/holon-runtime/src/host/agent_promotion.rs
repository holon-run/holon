use super::*;
use crate::runtime_db::promote::{PromoteAgentCommitParams, PromoteAgentDbOutcome};
use chrono::DateTime;

#[derive(Debug, Clone)]
pub struct PromoteAgentResult {
    pub promoted: bool,
    pub already_promoted: bool,
    pub supervision_id: String,
    pub supervisor_agent_id: String,
    pub supervisor_incarnation: Option<u64>,
    pub closed_at: DateTime<Utc>,
    pub detail: AgentDetail,
}

impl RuntimeHost {
    #[cfg(any(test, feature = "http-test-support"))]
    pub fn fail_next_agent_promote_before_commit(&self) {
        self.inner
            .promote_before_commit_fault
            .store(true, Ordering::SeqCst);
    }

    /// Atomically promotes a supervised subagent in place to a `SelfOwned + Persistent +
    /// Independent` agent while preserving its `agent_id`, `incarnation`, lineage, home,
    /// conversation history, memory, work items, and workspace bindings (#5572).
    pub async fn promote_agent(
        &self,
        agent_id: &str,
        requested_name: Option<&str>,
        expected_incarnation: Option<u64>,
        expected_supervision_id: Option<&str>,
        actor: &str,
        declared_caller: Option<&str>,
    ) -> std::result::Result<PromoteAgentResult, PublicAgentError> {
        let host = self.clone();
        let agent_id = agent_id.to_owned();
        let requested_name = requested_name.map(str::to_owned);
        let expected_supervision_id = expected_supervision_id.map(str::to_owned);
        let actor = actor.to_owned();
        let declared_caller = declared_caller.map(str::to_owned);
        self.run_owned_external_mutation(async move {
            Ok(host
                .promote_agent_owned(
                    &agent_id,
                    requested_name.as_deref(),
                    expected_incarnation,
                    expected_supervision_id.as_deref(),
                    &actor,
                    declared_caller.as_deref(),
                )
                .await)
        })
        .await
        .map_err(PublicAgentError::Runtime)?
    }

    async fn promote_agent_owned(
        &self,
        agent_id: &str,
        requested_name: Option<&str>,
        expected_incarnation: Option<u64>,
        expected_supervision_id: Option<&str>,
        actor: &str,
        declared_caller: Option<&str>,
    ) -> std::result::Result<PromoteAgentResult, PublicAgentError> {
        self.validate_agent_id(agent_id)
            .map_err(PublicAgentError::Runtime)?;
        let normalized_name = requested_name
            .map(|name| {
                normalize_agent_name(name).map_err(|error| PublicAgentError::InvalidName {
                    agent_id: agent_id.to_owned(),
                    reason: error.to_string(),
                })
            })
            .transpose()?;

        let (bound_incarnation, bound_supervision_id) =
            match (expected_incarnation, expected_supervision_id) {
                (Some(incarnation), Some(supervision_id)) => {
                    (incarnation, supervision_id.to_owned())
                }
                _ => {
                    let binding = self.runtime_db().resolve_promote_binding(
                        agent_id,
                        expected_incarnation,
                        expected_supervision_id,
                    )?;
                    (binding.incarnation, binding.supervision_id)
                }
            };

        let bootstrap_lock = self.agent_bootstrap_lock(agent_id);
        let _bootstrap_guard = bootstrap_lock.lock().await;
        let mut reservations = self
            .reserve_agent_mutations(&[agent_id.to_owned()])
            .await
            .map_err(PublicAgentError::Runtime)?;

        // Read-only idempotent replay check under the agent mutation boundary:
        // returns already_promoted with zero side effects even if the promoted
        // agent is now actively executing independent work or was later renamed.
        if let Some(receipt) = self
            .runtime_db()
            .check_completed_promotion(agent_id, bound_incarnation, &bound_supervision_id)
            .map_err(PublicAgentError::Runtime)?
        {
            drop(reservations);
            let detail = self
                .agent_detail_from_identity(receipt.identity)
                .map_err(PublicAgentError::Runtime)?;
            return Ok(PromoteAgentResult {
                promoted: false,
                already_promoted: true,
                supervision_id: receipt.supervision_id,
                supervisor_agent_id: receipt.supervisor_agent_id,
                supervisor_incarnation: receipt.supervisor_incarnation,
                closed_at: receipt.closed_at,
                detail,
            });
        }

        let loaded = self.try_get_loaded_runtime(agent_id).await;
        if let Some(runtime) = loaded.as_ref() {
            if runtime.instance_incarnation() != bound_incarnation {
                return Err(PublicAgentError::PromoteForbidden {
                    agent_id: agent_id.to_owned(),
                    reason: format!(
                        "loaded runtime incarnation {} does not match expected {bound_incarnation}",
                        runtime.instance_incarnation()
                    ),
                });
            }
        }

        #[cfg(any(test, feature = "http-test-support"))]
        let fail_before_commit = self
            .inner
            .promote_before_commit_fault
            .swap(false, Ordering::SeqCst);

        let operation_id = ids::audit_event_id();
        let params = PromoteAgentCommitParams {
            agent_id,
            requested_name: normalized_name.as_deref(),
            expected_incarnation: bound_incarnation,
            expected_supervision_id: &bound_supervision_id,
            actor,
            declared_caller,
            operation_id: &operation_id,
            #[cfg(any(test, feature = "http-test-support"))]
            fail_before_commit,
        };

        enum CommitOutcome {
            Promoted {
                identity: AgentIdentityRecord,
                supervision_id: String,
                supervisor_agent_id: String,
                supervisor_incarnation: Option<u64>,
                closed_at: DateTime<Utc>,
            },
            AlreadyPromoted {
                identity: AgentIdentityRecord,
                supervision_id: String,
                supervisor_agent_id: String,
                supervisor_incarnation: Option<u64>,
                closed_at: DateTime<Utc>,
            },
        }

        let mut commit_fn = || -> std::result::Result<CommitOutcome, PublicAgentError> {
            MutationReservation::begin_all_identity_change(&mut reservations, operation_id.clone())
                .map_err(|error| PublicAgentError::Runtime(error.into()))?;

            let mut rejected: Option<PublicAgentError> = None;
            let mut replay: Option<CommitOutcome> = None;
            let ack = Self::acknowledge_started_external_metadata_with_read_facts(
                &mut reservations,
                || match self.runtime_db().promote_agent(&params)? {
                    PromoteAgentDbOutcome::Promoted {
                        facts,
                        supervision_id,
                        supervisor_agent_id,
                        supervisor_incarnation,
                        closed_at,
                    } => {
                        let identity = facts
                            .scope
                            .identity
                            .expect("promote transaction returns its identity");
                        Ok((
                            Some(CommitOutcome::Promoted {
                                identity: identity.clone(),
                                supervision_id,
                                supervisor_agent_id,
                                supervisor_incarnation,
                                closed_at,
                            }),
                            vec![(
                                IdentityMutationFacts {
                                    identity: Some(Arc::new(identity)),
                                    state: facts.scope.state,
                                },
                                Some(crate::runtime::mutation_owner::StateReadFacts {
                                    queue_posture: None,
                                    scheduler_events: Some(facts.scheduler_events),
                                }),
                            )],
                        ))
                    }
                    PromoteAgentDbOutcome::AlreadyPromoted(receipt) => {
                        replay = Some(CommitOutcome::AlreadyPromoted {
                            identity: receipt.identity,
                            supervision_id: receipt.supervision_id,
                            supervisor_agent_id: receipt.supervisor_agent_id,
                            supervisor_incarnation: receipt.supervisor_incarnation,
                            closed_at: receipt.closed_at,
                        });
                        Err(holon_storage::persistence::mark_persistence_failure(
                            anyhow!("promote already completed"),
                            crate::runtime_db::PersistenceCertainty::DefinitelyNotCommitted,
                            crate::runtime_db::persistence::PersistenceFailurePhase::Callback,
                            None,
                        ))
                    }
                    PromoteAgentDbOutcome::Rejected(error) => {
                        rejected = Some(error);
                        Err(holon_storage::persistence::mark_persistence_failure(
                            anyhow!("promote rejected before write"),
                            crate::runtime_db::PersistenceCertainty::DefinitelyNotCommitted,
                            crate::runtime_db::persistence::PersistenceFailurePhase::Callback,
                            None,
                        ))
                    }
                },
            );

            if let Some(error) = rejected {
                return Err(error);
            }
            if let Some(outcome) = replay {
                return Ok(outcome);
            }
            match ack {
                Ok(Some(outcome)) => Ok(outcome),
                Ok(None) => Err(PublicAgentError::Runtime(anyhow!(
                    "promote transaction returned no outcome"
                ))),
                Err(error) => Err(PublicAgentError::Runtime(error)),
            }
        };

        let outcome = if let Some(runtime) = loaded {
            runtime.admit_idle_promote_reserved(commit_fn).await?
        } else {
            commit_fn()?
        };

        match outcome {
            CommitOutcome::Promoted {
                identity,
                supervision_id,
                supervisor_agent_id,
                supervisor_incarnation,
                closed_at,
            } => {
                self.publish_external_metadata(&mut reservations)
                    .await
                    .map_err(PublicAgentError::Runtime)?;
                drop(reservations);
                let detail = self
                    .agent_detail_from_identity(identity)
                    .map_err(PublicAgentError::Runtime)?;
                Ok(PromoteAgentResult {
                    promoted: true,
                    already_promoted: false,
                    supervision_id,
                    supervisor_agent_id,
                    supervisor_incarnation,
                    closed_at,
                    detail,
                })
            }
            CommitOutcome::AlreadyPromoted {
                identity,
                supervision_id,
                supervisor_agent_id,
                supervisor_incarnation,
                closed_at,
            } => {
                drop(reservations);
                let detail = self
                    .agent_detail_from_identity(identity)
                    .map_err(PublicAgentError::Runtime)?;
                Ok(PromoteAgentResult {
                    promoted: false,
                    already_promoted: true,
                    supervision_id,
                    supervisor_agent_id,
                    supervisor_incarnation,
                    closed_at,
                    detail,
                })
            }
        }
    }
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests;
