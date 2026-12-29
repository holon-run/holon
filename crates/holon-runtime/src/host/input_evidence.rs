//! Short, reserved evidence transactions used by Host maintenance producers.

use super::*;
use crate::{
    runtime::{
        resident_input_evidence::InputEvidenceScope,
        resident_state::{ResidentEpisodes, SchedulerObserverFacts},
        RuntimeMutationFacts,
    },
    runtime_db::{
        input_mutation_receipts::{InputMutationResult, OriginalInputMutationAttempt},
        prepared_input_evidence::{
            InputEvidenceWrite, PreparedEvidenceValue, PreparedExternalInputEvidence,
            PreparedExternalInputValue, PreparedInputRetention,
        },
        transitions::{InputMutationExecution, PostCommitEffects},
        RuntimeDbRetentionPolicy, RuntimeDbRetentionReport,
    },
    types::BriefRecord,
};

/// Maintenance ACKs deliberately cannot carry State, queue, or business
/// mutations. Those require their own compound owner installation protocol.
#[derive(Debug, Clone, Default)]
pub(crate) struct ExternalInputEvidenceEffects {
    pub(crate) input_delta: crate::runtime::resident_input_evidence::CommittedInputRegistration,
    pub(crate) work_delta: Option<crate::runtime::resident_work::CommittedWorkDelta>,
    pub(crate) task_delta: Option<crate::runtime::resident_task::CommittedTaskDelta>,
    pub(crate) briefs: Vec<BriefRecord>,
    pub(crate) audit_events: Vec<crate::runtime_db::transitions::AuditEventAck>,
    pub(crate) notify_memory_index: bool,
    pub(crate) notify_scheduler: bool,
}

impl From<ExternalInputEvidenceEffects> for PostCommitEffects {
    fn from(effects: ExternalInputEvidenceEffects) -> Self {
        Self {
            input_evidence_delta: effects.input_delta,
            work_delta: effects.work_delta,
            work_delta_requires_prepared_domain: true,
            task_delta: effects.task_delta,
            task_delta_requires_prepared_domain: true,
            briefs: effects.briefs,
            audit_events: effects.audit_events,
            notify_memory_index: effects.notify_memory_index,
            notify_scheduler: effects.notify_scheduler,
            ..Default::default()
        }
    }
}

struct PreparedExternalInput {
    identity: IdentityMutationFacts,
    runtime: Option<RuntimeMutationFacts>,
    episodes: Option<Arc<ResidentEpisodes>>,
    scheduler_observer: Option<Arc<SchedulerObserverFacts>>,
    work: Option<Arc<crate::runtime::resident_work::ResidentWorkDomain>>,
    tasks: Option<Arc<crate::runtime::resident_task::ResidentTaskDomain>>,
    scheduling: Option<Arc<crate::runtime::resident_scheduling::ResidentSchedulingDomain>>,
}

impl RuntimeHost {
    /// The typed original transaction is frozen before the complete owner group
    /// begins. Replays install current facts through the same fresh resolver.
    pub(crate) async fn commit_external_input_evidence(
        &self,
        reservations: &mut [MutationReservation],
        command: PreparedExternalInputEvidence,
    ) -> Result<InputMutationResult> {
        let identities = self.external_identity_facts(reservations)?;
        let scopes = reservations
            .iter()
            .map(|reservation| InputEvidenceScope {
                agent_id: reservation.agent_id().to_owned(),
                identity_incarnation: reservation.identity_incarnation(),
            })
            .collect::<Vec<_>>();
        anyhow::ensure!(
            command.descriptor().scopes() == scopes,
            "external prepared input differs from the complete reserved group"
        );
        let mut prepared = Vec::with_capacity(reservations.len());
        for ((reservation, identity), scope) in reservations.iter().zip(identities).zip(&scopes) {
            anyhow::ensure!(
                identity.identity.as_ref().is_some_and(|identity| {
                    identity.agent_id == scope.agent_id
                        && identity.incarnation == scope.identity_incarnation
                        && identity.status == AgentRegistryStatus::Active
                }),
                "external input writer requires its current active identity"
            );
            let episodes = reservation.prepared_episodes_for_state_only_commit()?;
            let scheduler_observer =
                reservation.prepared_scheduler_observer_for_state_only_commit()?;
            let work = reservation.prepared_work_for_state_only_commit()?;
            let tasks = reservation.prepared_tasks_for_state_only_commit()?;
            anyhow::ensure!(
                tasks.as_ref().is_none_or(|tasks| tasks.scope() == scope),
                "prepared external Task has a different namespace"
            );
            anyhow::ensure!(
                work.as_ref().is_none_or(|work| work.scope() == scope),
                "prepared external Work has a different namespace"
            );
            anyhow::ensure!(
                scheduler_observer
                    .as_ref()
                    .is_none_or(|observer| observer.belongs_to(scope)),
                "prepared external scheduler observer has a different namespace"
            );
            let loaded = self.bridge().runtime_for_mutation(reservation).await?;
            let runtime = if let Some(state) = identity.state.as_ref() {
                Some(match loaded {
                    Some(runtime) => {
                        runtime
                            .prepare_external_input_facts(
                                reservation,
                                state.clone(),
                                episodes.clone(),
                                scheduler_observer.clone(),
                            )
                            .await?
                    }
                    None => RuntimeMutationFacts::for_cold_external_input(
                        reservation.owner_epoch(),
                        state.clone(),
                        episodes.clone(),
                        scheduler_observer.clone(),
                    ),
                })
            } else {
                anyhow::ensure!(
                    loaded.is_none(),
                    "loaded evidence owner has no durable State"
                );
                None
            };
            prepared.push(PreparedExternalInput {
                identity,
                runtime,
                episodes,
                scheduler_observer,
                work,
                tasks,
                scheduling: reservation.prepared_scheduling_for_state_only_commit()?,
            });
        }
        let original_runtime = prepared
            .iter()
            .filter_map(|scope| {
                scope
                    .runtime
                    .as_ref()
                    .map(|runtime| Arc::new(runtime.clone()))
            })
            .collect();
        let witness = crate::runtime::mutation_witness::MutationWitness::input_mutation(
            command.descriptor().command_nonce().to_owned(),
            command.recovery_attempt(),
        )?
        .with_input_runtime(original_runtime)?;
        let limits = self.inner.input_evidence_budget.limits();
        let work_request = crate::runtime_db::work_snapshot::WorkDomainLoadRequest {
            capture: crate::runtime::resident_work::WorkCaptureRequest::current(),
            record_limit: usize::try_from(limits.record_limit)?,
            byte_limit: usize::try_from(
                limits
                    .history_per_agent_bytes
                    .checked_add(limits.pending_per_agent_bytes)
                    .context("external Work byte limit overflow")?,
            )?,
        };
        let task_request = crate::runtime_db::task_snapshot::TaskDomainLoadRequest {
            recovery_at: None,
            query: Default::default(),
            capture: crate::runtime::resident_task::TaskCaptureRequest::current(),
            record_limit: work_request.record_limit,
            byte_limit: work_request.byte_limit,
        };
        MutationReservation::begin_all_with_witness(
            reservations,
            witness.operation_id().to_owned(),
            witness.clone(),
        )?;
        let committed = self
            .runtime_db()
            .commit_prepared_external_input_evidence_with_task_budget(
                &command,
                &work_request,
                &task_request,
                &self.inner.input_evidence_budget,
            );
        if matches!(&committed, Ok(InputMutationExecution::Replayed { .. })) {
            witness.mark_input_storage_replayed()?;
        }
        witness.finish_original_attempt();
        let (result, effects) = match committed {
            Ok(InputMutationExecution::Replayed { receipt }) => {
                self.reconcile_external_mutations(reservations).await?;
                return Ok(receipt.outcome.result);
            }
            Ok(InputMutationExecution::Committed { value, receipt }) => {
                let effects = match value {
                    PreparedExternalInputValue::BriefCreated(ack) => {
                        anyhow::ensure!(
                            ack.agent_state.is_none(),
                            "Host notice cannot change State"
                        );
                        let PreparedEvidenceValue::BriefCreated(actual) = ack.record else {
                            bail!("Host notice ACK has another evidence family");
                        };
                        let scope = command
                            .descriptor()
                            .scopes()
                            .iter()
                            .find(|scope| scope.agent_id == actual.brief.agent_id)
                            .context("Host notice ACK omitted its original owner")?
                            .clone();
                        vec![(
                            scope,
                            ExternalInputEvidenceEffects {
                                input_delta: ack.input_delta,
                                work_delta: ack.work_delta,
                                task_delta: ack.task_delta,
                                briefs: vec![actual.brief],
                                audit_events: if actual.event_inserted {
                                    vec![crate::runtime_db::transitions::AuditEventAck::new(
                                        actual.event,
                                    )?]
                                } else {
                                    Vec::new()
                                },
                                notify_memory_index: true,
                                notify_scheduler: true,
                            },
                        )]
                    }
                    PreparedExternalInputValue::Retention(ack) => {
                        let mut effects = std::collections::BTreeMap::new();
                        for (scope, input_delta) in ack.input_deltas {
                            let key = (scope.agent_id.clone(), scope.identity_incarnation);
                            anyhow::ensure!(
                                effects
                                    .insert(
                                        key,
                                        (
                                            scope,
                                            ExternalInputEvidenceEffects {
                                                input_delta,
                                                notify_memory_index: true,
                                                notify_scheduler: true,
                                                ..Default::default()
                                            }
                                        )
                                    )
                                    .is_none(),
                                "retention ACK repeated its Input scope"
                            );
                        }
                        for (scope, work_delta) in ack.work_deltas {
                            let key = (scope.agent_id.clone(), scope.identity_incarnation);
                            let (_, effect) = effects.entry(key).or_insert_with(|| {
                                (
                                    scope,
                                    ExternalInputEvidenceEffects {
                                        notify_memory_index: true,
                                        notify_scheduler: true,
                                        ..Default::default()
                                    },
                                )
                            });
                            anyhow::ensure!(
                                effect.work_delta.replace(work_delta).is_none(),
                                "retention ACK repeated its Work scope"
                            );
                        }
                        for (scope, task_delta) in ack.task_deltas {
                            let key = (scope.agent_id.clone(), scope.identity_incarnation);
                            let (_, effect) = effects.entry(key).or_insert_with(|| {
                                (
                                    scope,
                                    ExternalInputEvidenceEffects {
                                        notify_memory_index: true,
                                        notify_scheduler: true,
                                        ..Default::default()
                                    },
                                )
                            });
                            anyhow::ensure!(
                                effect.task_delta.replace(task_delta).is_none(),
                                "retention ACK repeated its Task scope"
                            );
                        }
                        effects.into_values().collect()
                    }
                };
                (receipt.outcome.result, effects)
            }
            Err(error) => {
                if crate::runtime_db::persistence_certainty(&error)
                    == Some(crate::runtime_db::PersistenceCertainty::DefinitelyNotCommitted)
                {
                    MutationReservation::definitely_not_committed_all(reservations)?;
                }
                return Err(error);
            }
        };
        let mut per_scope = scopes
            .iter()
            .map(|_| ExternalInputEvidenceEffects::default())
            .collect::<Vec<_>>();
        let mut preparation_error = None;
        let mut seen = HashSet::new();
        for (scope, effects) in effects {
            if let Some(index) = scopes.iter().position(|expected| expected == &scope) {
                if !seen.insert(index) {
                    preparation_error =
                        Some(anyhow!("external input ACK repeats a reserved scope"));
                    continue;
                }
                per_scope[index] = effects;
            } else {
                preparation_error = Some(anyhow!("external input ACK has an unreserved scope"));
            }
        }
        let mut known = Vec::with_capacity(reservations.len());
        for ((prepared, effects), scope) in prepared.into_iter().zip(per_scope).zip(&scopes) {
            let effects: PostCommitEffects = effects.into();
            let Some(runtime) = prepared.runtime else {
                // An unmaterialized cold identity has no resident domain to
                // update. Notice producers reject this case before SQL, since
                // original audit effects require a durable State carrier.
                if !effects.audit_events.is_empty() {
                    preparation_error =
                        Some(anyhow!("cold audit publication requires durable State"));
                }
                known.push(KnownCommit::Metadata(Arc::new(prepared.identity)));
                continue;
            };
            let mut scheduler_observer = if let Some(observer) = prepared.scheduler_observer {
                match SchedulerObserverFacts::with_committed_arc(
                    &observer,
                    scope,
                    &effects.briefs,
                    effects.execution_protocol.as_ref(),
                    &effects.input_evidence_delta,
                ) {
                    Ok(observer) => observer,
                    Err(error) => {
                        preparation_error = Some(error);
                        None
                    }
                }
            } else {
                None
            };
            let mut work = match (prepared.work, effects.work_delta.as_ref()) {
                (Some(work), Some(delta)) => match work.with_committed(delta) {
                    Ok(work) => Some(Arc::new(work)),
                    Err(error) => {
                        preparation_error = Some(error);
                        None
                    }
                },
                (work, None) => work,
                (None, Some(_)) => None,
            };
            let tasks = match (prepared.tasks, effects.task_delta.as_ref()) {
                (Some(tasks), Some(delta)) => match tasks.with_committed(delta) {
                    Ok(tasks) => Some(Arc::new(tasks)),
                    Err(error) => {
                        preparation_error = Some(error);
                        None
                    }
                },
                (tasks, None) => tasks,
                (None, Some(_)) => None,
            };
            let scheduling = match (prepared.scheduling, effects.scheduling_delta.as_ref()) {
                (Some(domain), Some(delta)) => match domain.with_committed(delta) {
                    Ok(domain) => Some(Arc::new(domain)),
                    Err(error) => {
                        preparation_error = Some(error);
                        None
                    }
                },
                (domain, None) => domain,
                (None, Some(_)) => None,
            };
            // A failed projection preparation stays explicitly unprepared;
            // it cannot erase our knowledge that SQL returned an exact ACK.
            let runtime = match runtime.clone().with_external_input_commit(
                scheduler_observer.clone(),
                work.clone(),
                tasks.clone(),
                scheduling.clone(),
                effects.clone(),
            ) {
                Ok(runtime) => runtime,
                Err(error) => {
                    preparation_error = Some(error);
                    scheduler_observer = None;
                    work = None;
                    runtime.with_external_input_commit(
                        None,
                        None,
                        tasks.clone(),
                        scheduling.clone(),
                        effects,
                    )?
                }
            };
            let runtime = Arc::new(runtime);
            known.push(KnownCommit::State {
                work,

                tasks,
                scheduling,
                state: runtime.state.clone(),
                episodes: prepared.episodes,
                scheduler_observer,
                runtime: Some(runtime),
            });
        }
        // No await separates SQL ACK and saving the entire recovery group.
        MutationReservation::committed_all(reservations, known)?;
        if let Some(error) = preparation_error {
            return Err(error);
        }
        #[cfg(test)]
        if self
            .inner
            .external_publication_fault
            .swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            bail!("external input mutation committed but publication requires reconciliation");
        }
        self.reconcile_external_mutations(reservations).await?;
        Ok(result)
    }

    pub(crate) async fn persist_cold_brief_evidence(&self, brief: BriefRecord) -> Result<()> {
        let host = self.clone();
        self.run_owned_external_mutation(async move {
            let mut reservations = host
                .reserve_agent_mutations(&[brief.agent_id.clone()])
                .await?;
            anyhow::ensure!(
                host.external_identity_facts(&reservations)?[0]
                    .state
                    .is_some(),
                "cold Brief publication requires a durable State"
            );
            let event = crate::types::brief_created_event_for(&brief)?;
            let storage = host.agent_storage(&brief.agent_id)?;
            let scope = InputEvidenceScope {
                agent_id: reservations[0].agent_id().to_owned(),
                identity_incarnation: reservations[0].identity_incarnation(),
            };
            let command =
                PreparedExternalInputEvidence::brief_created(storage.prepare_input_evidence(
                    scope,
                    event.id.clone(),
                    brief.created_at,
                    InputEvidenceWrite::BriefCreated { brief, event },
                )?)?;
            host.commit_external_input_evidence(&mut reservations, command)
                .await
                .map(|_| ())
        })
        .await
    }

    pub(crate) async fn run_scoped_retention_pass(
        &self,
        policy: RuntimeDbRetentionPolicy,
        now: chrono::DateTime<Utc>,
    ) -> Result<RuntimeDbRetentionReport> {
        let host = self.clone();
        self.run_owned_external_mutation(async move {
            let scopes = host
                .runtime_db()
                .retention_input_scopes(policy.clone(), now)?;
            let report = if scopes.is_empty() {
                // The original maintenance transaction revalidates that no
                // affected active namespace needs an owner reservation.
                host.runtime_db()
                    .commit_retention_pass_in_scopes(policy, now, &[])?
                    .committed
                    .report
            } else {
                let mut reservations = host
                    .reserve_mutation_scopes(
                        &scopes
                            .iter()
                            .map(|scope| (scope.agent_id.clone(), scope.identity_incarnation))
                            .collect::<Vec<_>>(),
                    )
                    .await?;
                let command =
                    PreparedExternalInputEvidence::Retention(PreparedInputRetention::new(
                        scopes,
                        crate::ids::audit_event_id(),
                        chrono::Utc::now(),
                        policy,
                        now,
                    )?);
                let result = host
                    .commit_external_input_evidence(&mut reservations, command)
                    .await?;
                let InputMutationResult::Retention { report } = result else {
                    bail!("retention ACK has another result family");
                };
                *report
            };
            // Vacuum/report I/O cannot repeat canonical deletion and never
            // holds an owner reservation across the longer maintenance task.
            let db = host.runtime_db().clone();
            tokio::task::spawn_blocking(move || db.complete_retention_maintenance(report))
                .await
                .context("retention maintenance worker stopped")?
        })
        .await
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod tests;
