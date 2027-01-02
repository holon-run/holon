use super::*;

#[derive(Debug, Clone, Copy)]
pub(crate) struct ExternalMutationWorkerStopped;

impl std::fmt::Display for ExternalMutationWorkerStopped {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("host mutation worker stopped before reporting completion")
    }
}

impl std::error::Error for ExternalMutationWorkerStopped {}

impl RuntimeHost {
    pub(super) fn start_runtime_operation<T: Send + 'static>(
        &self,
        operation: impl Future<Output = Result<T>> + Send + 'static,
    ) -> Result<tokio::sync::oneshot::Receiver<Result<T>>> {
        let mut operations = self.inner.runtime_operations.lock().unwrap();
        if operations.closing {
            return Err(anyhow::Error::new(RuntimeAdmissionClosed));
        }
        while let Some(result) = operations.tasks.try_join_next() {
            if let Err(error) = result {
                tracing::warn!(error = %error, "host runtime operation failed");
            }
        }
        let (result_tx, result_rx) = tokio::sync::oneshot::channel();
        operations.tasks.spawn(
            async move {
                let _ = result_tx.send(operation.await);
            }
            .with_current_subscriber(),
        );
        Ok(result_rx)
    }

    // Only use for waits before construction; never cancel a storage constructor.
    pub(super) async fn wait_for_runtime_operation<T>(
        &self,
        request_cancelled: &CancellationToken,
        wait: impl Future<Output = T>,
    ) -> Result<T> {
        tokio::select! {
            biased;
            _ = self.inner.runtime_operations_token.cancelled() => {
                Err(anyhow::Error::new(RuntimeAdmissionClosed))
            }
            _ = request_cancelled.cancelled() => {
                Err(anyhow!("runtime activation request cancelled"))
            }
            result = wait => Ok(result),
        }
    }

    pub(super) async fn drain_runtime_operations(&self) {
        // Keep the set in HostInner even if the shutdown caller is cancelled.
        while let Some(result) = std::future::poll_fn(|cx| {
            self.inner
                .runtime_operations
                .lock()
                .unwrap()
                .tasks
                .poll_join_next(cx)
        })
        .await
        {
            if let Err(error) = result {
                tracing::warn!(error = %error, "host runtime operation failed");
            }
        }
    }

    /// Host owns accepted cold writes through publication, even if the API
    /// caller disconnects. Admission shares the registry's shutdown fence.
    pub(crate) async fn run_owned_external_mutation<T: Send + 'static>(
        &self,
        mutation: impl Future<Output = Result<T>> + Send + 'static,
    ) -> Result<T> {
        self.register_owned_external_mutation(mutation, || Ok(()))
            .await?
            .await
            .map_err(|_| anyhow::Error::new(ExternalMutationWorkerStopped))?
    }

    pub(super) async fn register_owned_external_mutation<T: Send + 'static>(
        &self,
        mutation: impl Future<Output = Result<T>> + Send + 'static,
        before_register: impl FnOnce() -> Result<()> + Send,
    ) -> Result<oneshot::Receiver<Result<T>>> {
        let (result_tx, result_rx) = oneshot::channel();
        {
            let registry = self.inner.runtimes.read().await;
            anyhow::ensure!(
                registry.phase == HostRuntimePhase::Open,
                "runtime admission closed"
            );
            before_register()?;
            let mut tasks = self
                .inner
                .external_mutation_tasks
                .lock()
                .expect("external mutation tasks poisoned");
            tasks.retain(|task| !task.is_finished());
            tasks.push(tokio::spawn(
                async move {
                    let result = mutation.await;
                    let _ = result_tx.send(result);
                }
                .with_current_subscriber(),
            ));
        }
        Ok(result_rx)
    }

    pub(crate) async fn reserve_agent_mutations(
        &self,
        agent_ids: &[String],
    ) -> Result<Vec<MutationReservation>> {
        loop {
            let mut scopes = agent_ids
                .iter()
                .map(|agent_id| {
                    let incarnation = self
                        .agent_identity_record(agent_id)?
                        .map_or(1, |identity| identity.incarnation);
                    Ok((agent_id.clone(), incarnation))
                })
                .collect::<Result<Vec<_>>>()?;
            scopes.sort();
            scopes.dedup();
            let owners = scopes
                .iter()
                .map(|(agent_id, incarnation)| {
                    self.inner
                        .mutation_owners
                        .current_owner(agent_id, *incarnation)
                })
                .collect::<Result<Vec<_>>>()?;
            let mut reservations = match MutationOwner::reserve_all(owners).await {
                Ok(reservations) => reservations,
                Err(MutationOwnerError::Replaced) => continue,
                Err(error) => return Err(error.into()),
            };
            for (agent_id, incarnation) in &scopes {
                anyhow::ensure!(
                    self.agent_identity_record(agent_id)?
                        .map_or(1, |identity| identity.incarnation)
                        == *incarnation,
                    "agent identity changed while reserving {agent_id}"
                );
            }
            self.reconcile_external_mutations(&mut reservations).await?;
            let current_scopes = scopes
                .iter()
                .map(|(agent_id, _)| {
                    Ok((
                        agent_id.clone(),
                        self.agent_identity_record(agent_id)?
                            .map_or(1, |identity| identity.incarnation),
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
            if current_scopes != scopes {
                drop(reservations);
                continue;
            }
            // Recovery may have added other members. Its group is now fully
            // published, so the next command keeps only its requested scopes.
            reservations.retain(|reservation| {
                scopes.iter().any(|(agent_id, incarnation)| {
                    reservation.agent_id() == agent_id
                        && reservation.identity_incarnation() == *incarnation
                })
            });
            return Ok(reservations);
        }
    }

    pub(crate) async fn reserve_mutation_scopes(
        &self,
        requested: &[(String, u64)],
    ) -> Result<Vec<MutationReservation>> {
        self.reserve_mutation_scopes_in(requested, self.runtime_db())
            .await
    }

    pub(super) async fn reserve_mutation_scopes_in(
        &self,
        requested: &[(String, u64)],
        db: &RuntimeDb,
    ) -> Result<Vec<MutationReservation>> {
        let mut scopes = requested.to_vec();
        scopes.sort();
        scopes.dedup();
        loop {
            let owners = scopes
                .iter()
                .map(|(agent_id, incarnation)| {
                    self.inner
                        .mutation_owners
                        .current_owner(agent_id, *incarnation)
                })
                .collect::<Result<Vec<_>>>()?;
            let mut reservations = match db
                .wait_for_memory_lock(MutationOwner::reserve_all(owners))
                .await?
            {
                Ok(reservations) => reservations,
                Err(MutationOwnerError::Replaced) => continue,
                Err(error) => return Err(error.into()),
            };
            self.reconcile_external_mutations(&mut reservations).await?;
            reservations.retain(|reservation| {
                scopes.iter().any(|(agent_id, incarnation)| {
                    reservation.agent_id() == agent_id
                        && reservation.identity_incarnation() == *incarnation
                })
            });
            return Ok(reservations);
        }
    }

    /// Read before SQL, while every affected owner is reserved. A successor
    /// scope never borrows the predecessor's AgentState row.
    pub(crate) fn external_identity_facts(
        &self,
        reservations: &[MutationReservation],
    ) -> Result<Vec<IdentityMutationFacts>> {
        reservations
            .iter()
            .map(|reservation| {
                let identity = self
                    .runtime_db()
                    .agent_identities()
                    .latest(reservation.agent_id())?;
                let state = if identity
                    .as_ref()
                    .map_or(reservation.identity_incarnation() == 1, |identity| {
                        identity.incarnation == reservation.identity_incarnation()
                    }) {
                    self.runtime_db()
                        .agent_states()
                        .latest(reservation.agent_id())?
                        .map(Arc::new)
                } else {
                    None
                };
                Ok(IdentityMutationFacts {
                    identity: identity.map(Arc::new),
                    state,
                })
            })
            .collect()
    }

    pub(crate) fn acknowledge_external_metadata<T>(
        &self,
        reservations: &mut [MutationReservation],
        operation_id: String,
        persist: impl FnOnce() -> Result<(T, Vec<IdentityMutationFacts>)>,
    ) -> Result<T> {
        MutationReservation::begin_all_identity_change(reservations, operation_id)?;
        Self::acknowledge_started_external_metadata(reservations, persist)
    }

    fn acknowledge_started_external_metadata<T>(
        reservations: &mut [MutationReservation],
        persist: impl FnOnce() -> Result<(T, Vec<IdentityMutationFacts>)>,
    ) -> Result<T> {
        Self::acknowledge_started_external_metadata_with_read_facts(reservations, || {
            let (result, facts) = persist()?;
            Ok((
                result,
                facts.into_iter().map(|facts| (facts, None)).collect(),
            ))
        })
    }

    pub(super) fn acknowledge_started_external_metadata_with_read_facts<T>(
        reservations: &mut [MutationReservation],
        persist: impl FnOnce() -> Result<(
            T,
            Vec<(
                IdentityMutationFacts,
                Option<crate::runtime::mutation_owner::StateReadFacts>,
            )>,
        )>,
    ) -> Result<T> {
        let (result, facts) = match persist() {
            Ok(committed) => committed,
            Err(error) => {
                if crate::runtime_db::persistence_certainty(&error)
                    == Some(crate::runtime_db::PersistenceCertainty::DefinitelyNotCommitted)
                {
                    MutationReservation::definitely_not_committed_all(reservations)?;
                }
                return Err(error);
            }
        };
        // Recording the exact ACK must precede every asynchronous install.
        MutationReservation::committed_all_with_read_facts(
            reservations,
            facts
                .into_iter()
                .map(|(facts, reads)| (KnownCommit::Metadata(Arc::new(facts)), reads))
                .collect(),
        )?;
        Ok(result)
    }

    pub(crate) async fn commit_external_metadata<T>(
        &self,
        reservations: &mut [MutationReservation],
        operation_id: String,
        persist: impl FnOnce() -> Result<(T, Vec<IdentityMutationFacts>)>,
    ) -> Result<T> {
        let result = self.acknowledge_external_metadata(reservations, operation_id, persist)?;
        self.publish_external_metadata(reservations).await?;
        Ok(result)
    }

    pub(super) async fn publish_external_metadata(
        &self,
        reservations: &mut [MutationReservation],
    ) -> Result<()> {
        #[cfg(test)]
        if self
            .inner
            .external_publication_fault
            .swap(false, Ordering::SeqCst)
        {
            bail!("external mutation committed but publication requires reconciliation");
        }
        self.reconcile_external_mutations(reservations).await
    }

    #[cfg(test)]
    pub(crate) fn fail_next_external_mutation_publication(&self) {
        self.inner
            .external_publication_fault
            .store(true, Ordering::SeqCst);
    }

    pub(crate) async fn reconcile_external_mutations(
        &self,
        reservations: &mut [MutationReservation],
    ) -> Result<()> {
        for reservation in reservations.iter_mut() {
            reservation.resolve_identity_rename(self.runtime_db())?;
        }
        let task_queries = self.task_recovery_queries_for_group(reservations).await?;
        crate::runtime::input_recovery::resolve_input_recovery_with_queries(
            &self.inner.runtime_db,
            reservations,
            &self.inner.input_evidence_budget,
            &self.runtime_context_config(),
            &RuntimeModelCatalog::from_config(&self.config()),
            &task_queries,
        )?;
        for reservation in reservations.iter_mut() {
            let original_runtime = self.bridge().runtime_for_mutation(reservation).await?;
            crate::runtime::control_recovery::resolve_control_recovery(
                &self.inner.runtime_db,
                std::slice::from_mut(reservation),
                self.config().recent_episode_candidates,
                original_runtime.as_ref(),
                &self.inner.input_evidence_budget,
            )
            .await?;
            crate::runtime::episode_recovery::resolve_episode_recovery(
                &self.inner.runtime_db,
                std::slice::from_mut(reservation),
                self.config().recent_episode_candidates,
                original_runtime.as_ref(),
            )?;
        }
        let known = MutationReservation::validate_group_known(reservations)?;
        let mut notifications = Vec::new();
        let mut cold_notifications = Vec::new();
        let mut cancellations = Vec::new();
        for (reservation, saved) in reservations.iter().zip(&known) {
            let Some(saved) = saved else {
                continue;
            };
            if let KnownCommit::Metadata(metadata) = saved {
                self.bridge()
                    .install_mutation_metadata(
                        reservation.agent_id(),
                        reservation.identity_incarnation(),
                        metadata,
                    )
                    .await?;
            }
            let loaded = self.bridge().runtime_for_mutation(reservation).await?;
            if let Some(runtime) = loaded {
                if runtime.instance_incarnation() != reservation.identity_incarnation() {
                    continue;
                }
                if let Some(plan) = runtime.control_cancellation_for_known(reservation, saved)? {
                    cancellations.push((runtime.clone(), plan));
                }
                if let Some(facts) = runtime.install_saved_mutation(reservation, saved).await? {
                    notifications.push((runtime, facts));
                }
            } else if let KnownCommit::State {
                runtime: Some(facts),
                ..
            } = saved
            {
                cold_notifications.push((reservation.agent_id().to_owned(), facts.clone()));
            }
        }
        MutationReservation::reconcile_all(reservations, known)?;
        for (runtime, plan) in cancellations {
            runtime.resume_saved_control_cancellation(&plan)?;
        }
        for (runtime, facts) in notifications {
            runtime
                .reissue_mutation_notifications(facts.external_effects())
                .await;
        }
        for (agent_id, facts) in cold_notifications {
            // The original write has already published for every owner. Cold
            // agents have no scheduler to wake; durable work is seen on activation.
            let effects = facts.external_effects();
            match self.agent_storage(&agent_id) {
                Ok(storage) => {
                    for warning in storage
                        .publish_transition_events(effects)
                        .into_iter()
                        .chain(storage.notify_transition_memory_index(effects))
                    {
                        tracing::warn!(agent_id, effect = warning.effect, error = %warning.message,
                            "external input mutation committed with post-commit warning");
                    }
                }
                Err(error) => tracing::warn!(agent_id, error = %error,
                    "external input mutation notification storage unavailable"),
            }
        }
        Ok(())
    }

    async fn commit_external_known<T>(
        &self,
        reservations: &mut [MutationReservation],
        known: Vec<KnownCommit>,
        operation_id: String,
        persist: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        anyhow::ensure!(
            reservations.len() == known.len(),
            "external mutation scope mismatch"
        );
        if known
            .iter()
            .any(|facts| matches!(facts, KnownCommit::Metadata(_)))
        {
            MutationReservation::begin_all_identity_change(reservations, operation_id)?;
        } else {
            MutationReservation::begin_all(reservations, operation_id)?;
        }
        let result = match persist() {
            Ok(result) => result,
            Err(error) => {
                if crate::runtime_db::persistence_certainty(&error)
                    == Some(crate::runtime_db::PersistenceCertainty::DefinitelyNotCommitted)
                {
                    MutationReservation::definitely_not_committed_all(reservations)?;
                }
                return Err(error);
            }
        };
        // No await may separate the SQL ACK from recording its entire write set.
        MutationReservation::committed_all(reservations, known)?;
        self.reconcile_external_mutations(reservations).await?;
        Ok(result)
    }

    pub(super) async fn commit_external_agent_states<T>(
        &self,
        reservations: &mut [MutationReservation],
        states: Vec<AgentState>,
        operation_id: String,
        persist: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        anyhow::ensure!(
            reservations.len() == states.len(),
            "external mutation scope mismatch"
        );
        let known = states
            .into_iter()
            .zip(reservations.iter())
            .map(|(state, reservation)| {
                anyhow::ensure!(
                    state.id == reservation.agent_id(),
                    "external State scope mismatch"
                );
                Ok(KnownCommit::State {
                    state: Arc::new(state),
                    episodes: reservation.prepared_episodes_for_state_only_commit()?,
                    scheduler_observer: reservation
                        .prepared_scheduler_observer_for_state_only_commit()?,
                    work: reservation.prepared_work_for_state_only_commit()?,
                    tasks: reservation.prepared_tasks_for_state_only_commit()?,
                    scheduling: reservation.prepared_scheduling_for_state_only_commit()?,
                    runtime: None,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        self.commit_external_known(reservations, known, operation_id, persist)
            .await
    }
}
