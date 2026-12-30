//! One already accepted child monitor owns the complete sorted observer group.
use super::*;
use crate::{
    runtime::{
        task_queries::TaskRecoveryQueries, FrozenChildTaskTerminal, OriginalChildTaskProducer,
        OriginalChildTerminalRead,
    },
    runtime_db::{
        child_task_terminal::{discover_original_child_observers_tx, terminal_observer_scopes},
        task_snapshot::TaskDomainLoadRequest,
        transitions::{OriginalChildStatusSelection, PreparedInputTransition},
    },
};
impl RuntimeHostBridge {
    pub(crate) async fn commit_original_child_task_running(
        &self,
        source: &Arc<OriginalChildTaskProducer>,
        pending: &mut Option<Arc<PreparedInputTransition>>,
    ) -> Result<()> {
        use crate::runtime::mutation_witness::MutationWitness;
        use crate::runtime_db::input_mutation_receipts::OriginalInputMutationAttempt;
        use crate::runtime_db::transitions::InputMutationExecution;
        let host = self.host()?;
        let scope = &source.address().scope;
        let ledger = &host.inner.input_evidence_budget;
        let limits = ledger.limits();
        let (record_limit, byte_limit) = TaskDomainLoadRequest::bounded_material_limits(
            usize::try_from(limits.record_limit)?,
            usize::try_from(
                limits
                    .history_per_agent_bytes
                    .checked_add(limits.pending_per_agent_bytes)
                    .context("Running limits overflow")?,
            )?,
        );
        let mut request = TaskDomainLoadRequest {
            recovery_at: None,
            capture: crate::runtime::resident_task::TaskCaptureRequest::current(),
            query: Default::default(),
            record_limit,
            byte_limit,
        };
        // This is the original monitor, not a new enqueue admission or worker.
        // The current scope owner still owns its normal mutation fence.
        let mut reservations = host
            .reserve_mutation_scopes(&[(scope.agent_id.clone(), scope.identity_incarnation)])
            .await?;
        let mut facts = Vec::new();
        let mut queries = Vec::new();
        if let Some(runtime) = self.runtime_for_mutation(&reservations[0]).await? {
            if let Some(query) =
                runtime.task_recovery_queries(&reservations[0], record_limit, byte_limit)?
            {
                if let Some(selection) = query.selection_for(scope, reservations[0].owner_epoch()) {
                    request.query = selection.clone();
                    request
                        .capture
                        .required_keys
                        .extend(selection.required_keys.iter().cloned());
                }
                queries.push(query);
            }
            if let Some(root) = reservations[0].capture_ready_snapshot()? {
                facts.push(Arc::new(
                    runtime
                        .prepare_external_input_facts(
                            &reservations[0],
                            root.state.clone(),
                            root.episodes.clone(),
                            root.scheduler_observer.clone(),
                        )
                        .await?,
                ));
            }
        }
        if pending.is_none() {
            let prepared = host.runtime_db().transaction_once(|tx| {
                PreparedInputTransition::prepare_original_child_running_tx(tx, source)
            })?;
            let prepared = crate::runtime::attach_original_child_memory_to_owner(
                host.runtime_db(),
                ledger,
                &reservations[0],
                prepared,
                source
                    .frozen_running()?
                    .context("Running Memory source absent")?
                    .at,
            )?;
            *pending = Some(Arc::new(prepared));
        }
        let prepared = pending.as_ref().context("Running capsule absent")?;
        prepared.validate_original_child_running(source)?;
        let mut task_bases =
            crate::runtime_db::transitions::PreparedTaskBaselines::from_reservations(
                &reservations,
                ledger,
            )?;
        let witness = MutationWitness::input_mutation(
            prepared.descriptor().command_nonce().into(),
            OriginalInputMutationAttempt::new(prepared.descriptor().clone()),
        )?
        .with_input_runtime(facts)?
        .with_original_child_running(source, prepared, &reservations[0])?;
        MutationReservation::begin_all_with_witness(
            &mut reservations,
            prepared.descriptor().command_nonce().into(),
            witness.clone(),
        )?;
        let work = crate::runtime_db::work_snapshot::WorkDomainLoadRequest {
            capture: crate::runtime::resident_work::WorkCaptureRequest::current(),
            record_limit,
            byte_limit,
        };
        let execution = host
            .runtime_db()
            .transitions_in_scope(scope)
            .commit_prepared_transition_with_task_preparation(
                prepared,
                &work,
                ledger,
                &request,
                &mut task_bases,
            );
        if matches!(&execution, Ok(InputMutationExecution::Replayed { .. })) {
            witness.mark_input_storage_replayed()?;
        }
        witness.finish_original_attempt();
        let execution = match execution {
            Ok(execution) => execution,
            Err(error) => {
                if crate::runtime_db::persistence_certainty(&error)
                    == Some(crate::runtime_db::PersistenceCertainty::DefinitelyNotCommitted)
                {
                    MutationReservation::definitely_not_committed_all(&mut reservations)?;
                }
                return Err(error);
            }
        };
        let receipt = match execution {
            InputMutationExecution::Committed {
                value: _value,
                receipt,
            } => {
                #[cfg(test)]
                if _value.effects.fault
                    == Some(crate::runtime_db::transitions::TransitionFaultPoint::BeforeCacheUpdate)
                {
                    anyhow::bail!("original Running committed before ACK test fault");
                }
                witness.mark_original_input_receipt_pending(&receipt, false)?;
                receipt
            }
            InputMutationExecution::Replayed { receipt } => {
                witness.mark_original_input_receipt_pending(&receipt, true)?;
                receipt
            }
        };
        anyhow::ensure!(
            matches!(&receipt.outcome.result,
                crate::runtime_db::input_mutation_receipts::InputMutationResult::Task {
                    task_id, deletion: None, stop: None
                } if task_id == &source.address().admitted.key.id),
            "Running whole ACK changed its original Task"
        );
        crate::runtime::input_recovery::resolve_input_recovery_with_queries(
            host.runtime_db(),
            &mut reservations,
            ledger,
            &host.runtime_context_config(),
            &RuntimeModelCatalog::from_config(&host.config()),
            &queries,
        )?;
        host.reconcile_external_mutations(&mut reservations).await?;
        Ok(())
    }
    pub(crate) async fn commit_original_child_task_terminal(
        &self,
        source: &Arc<OriginalChildTaskProducer>,
        frozen: &FrozenChildTaskTerminal,
        pending: &mut Option<Arc<PreparedInputTransition>>,
        base: &TaskDomainLoadRequest,
    ) -> Result<OriginalChildTerminalRead> {
        let host = self.host()?;
        let scope = &source.address().scope;
        let ledger = &host.inner.input_evidence_budget;
        let mut held_inventory = None;
        let mut held_group = None;
        let targets = if let Some(prepared) = pending.as_ref() {
            anyhow::ensure!(
                prepared
                    .original_child_terminal()
                    .is_some_and(|intent| &intent.original == source.address()),
                "child retry changed original producer"
            );
            prepared
                .descriptor()
                .scopes()
                .iter()
                .map(|s| (s.agent_id.clone(), s.identity_incarnation))
                .collect::<Vec<_>>()
        } else {
            // Discovery never expands one held parent into an unsorted nested lock.
            let initial = host
                .reserve_mutation_scopes(&[(scope.agent_id.clone(), scope.identity_incarnation)])
                .await?;
            let inventory = host
                .runtime_db()
                .transaction(|tx| discover_original_child_observers_tx(tx, source))?;
            let group = terminal_observer_scopes(source, frozen, &inventory)?;
            let targets = group
                .scopes
                .iter()
                .map(|s| (s.agent_id.clone(), s.identity_incarnation))
                .collect::<Vec<_>>();
            held_inventory = Some(inventory);
            held_group = Some(group);
            drop(initial);
            targets
        };
        let mut reservations = host.reserve_mutation_scopes(&targets).await?;
        let actor_modes = host.runtime_db().transaction(|tx| {
            crate::runtime_db::child_task_terminal::observe_original_child_actor_modes_tx(
                tx, &targets,
            )
        })?;
        let mut facts = Vec::new();
        let mut queries = Vec::<TaskRecoveryQueries>::new();
        let mut selections = Vec::new();
        let mut request = base.clone();
        for reservation in &reservations {
            let reserved_scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
                agent_id: reservation.agent_id().to_owned(),
                identity_incarnation: reservation.identity_incarnation(),
            };
            if !actor_modes.is_current(&reserved_scope) {
                continue;
            }
            if let Some(runtime) = self.runtime_for_mutation(reservation).await? {
                if let Some(query) = runtime.task_recovery_queries(
                    reservation,
                    base.record_limit,
                    base.byte_limit,
                )? {
                    if reservation.agent_id() == scope.agent_id
                        && reservation.identity_incarnation() == scope.identity_incarnation
                    {
                        if let Some(selection) =
                            query.selection_for(scope, reservation.owner_epoch())
                        {
                            request.query = selection.clone();
                            request
                                .capture
                                .required_keys
                                .extend(selection.required_keys.iter().cloned());
                        }
                    }
                    queries.push(query);
                }
                if let Some(root) = reservation.capture_ready_snapshot()? {
                    facts.push(Arc::new(
                        runtime
                            .prepare_external_input_facts(
                                reservation,
                                root.state.clone(),
                                root.episodes.clone(),
                                root.scheduler_observer.clone(),
                            )
                            .await?,
                    ));
                }
            }
            if let (Some(inventory), Some(root)) = (
                held_inventory.as_ref(),
                reservation.capture_ready_snapshot()?,
            ) {
                if let Some(tasks) = root.tasks.as_ref() {
                    let selected_scope =
                        crate::runtime::resident_input_evidence::InputEvidenceScope {
                            agent_id: reservation.agent_id().to_owned(),
                            identity_incarnation: reservation.identity_incarnation(),
                        };
                    let count = inventory
                        .rows()
                        .iter()
                        .filter(|row| row.task.scope == selected_scope)
                        .count();
                    if count > 0 {
                        let mut records = Vec::with_capacity(count);
                        for row in inventory
                            .rows()
                            .iter()
                            .filter(|row| row.task.scope == selected_scope)
                        {
                            if let Some(record) = tasks.original_status_fact(&row.task)? {
                                records.push(record);
                            }
                        }
                        if !records.is_empty() {
                            selections.push(OriginalChildStatusSelection::from_captured(
                                &selected_scope,
                                tasks.coverage().revision,
                                &records,
                                inventory,
                            )?);
                        }
                    }
                }
            }
        }
        if pending.is_none() {
            let inventory = held_inventory
                .take()
                .context("child discovery inventory missing")?;
            let prepared = host.runtime_db().transaction_once(|tx| {
                PreparedInputTransition::prepare_original_child_terminal_tx(
                    tx,
                    source,
                    frozen,
                    inventory,
                    selections,
                    Some(actor_modes),
                )
            })?;
            let primary = reservations
                .iter()
                .find(|r| {
                    r.agent_id() == scope.agent_id
                        && r.identity_incarnation() == scope.identity_incarnation
                })
                .context("child original parent reservation missing")?;
            let prepared = crate::runtime::attach_original_child_memory_to_owner(
                host.runtime_db(),
                ledger,
                primary,
                prepared,
                Utc::now(),
            )?;
            *pending = Some(Arc::new(prepared));
        }
        let exact = pending
            .as_deref()
            .context("child original phase missing")?
            .descriptor()
            .scopes();
        if exact.len() != reservations.len()
            || !exact.iter().all(|scope| {
                reservations.iter().any(|held| {
                    held.agent_id() == scope.agent_id
                        && held.identity_incarnation() == scope.identity_incarnation
                })
            })
        {
            // Preparation may prove NoOp/NoState and omit its proposed deletion
            // child. No attempt exists yet: reacquire the exact frozen subset.
            drop(request);
            drop(queries);
            drop(facts);
            drop(reservations);
            drop(held_group);
            return Box::pin(
                self.commit_original_child_task_terminal(source, frozen, pending, base),
            )
            .await;
        }
        let result = crate::runtime::execute_original_child_terminal(
            host.runtime_db(),
            &mut reservations,
            source,
            pending.as_deref().context("child original phase missing")?,
            &request,
            ledger,
            &host.runtime_context_config(),
            &RuntimeModelCatalog::from_config(&host.config()),
            facts,
            &queries,
        )?;
        host.reconcile_external_mutations(&mut reservations).await?;
        drop(held_group);
        Ok(result)
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod tests;

impl RuntimeHostBridge {
    pub(crate) fn handoff_original_child_monitor_recovery<'a>(
        &'a self,
        source: &'a Arc<OriginalChildTaskProducer>,
        _request: &'a TaskDomainLoadRequest,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool>> + Send + 'a>> {
        Box::pin(async move {
            let host = self.host()?;
            let scope = &source.address().scope;
            let held = host
                .reserve_mutation_scopes(&[(scope.agent_id.clone(), scope.identity_incarnation)])
                .await?;
            let proof = host.runtime_db().transaction(|tx| {
                crate::runtime_db::child_task_terminal::observe_original_child_monitor_recovery_handoff_tx(
                    tx, source,
                )
            })?;
            let Some(proof) = proof else { return Ok(false) };
            // Keep the actual current original-scope owner held through transfer;
            // an old Runtime receives no business-install token or new handle.
            source.acknowledge_monitor_recovery_handoff(&proof)?;
            drop(held);
            Ok(true)
        })
    }
}
