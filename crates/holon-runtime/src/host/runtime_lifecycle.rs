use super::*;

impl RuntimeHost {
    pub async fn shutdown(&self) -> Result<()> {
        let mut completion = {
            let mut operation = self
                .inner
                .shutdown_operation
                .lock()
                .expect("host shutdown operation poisoned");
            match operation.as_ref() {
                Some(operation) => operation.completion.clone(),
                None => {
                    let (completion_tx, completion) =
                        watch::channel::<Option<HostShutdownResult>>(None);
                    let host = self.clone();
                    let worker = tokio::spawn(async move {
                        let result = host
                            .shutdown_inner()
                            .await
                            .map_err(HostShutdownFailure::new);
                        completion_tx.send_replace(Some(result));
                    });
                    *operation = Some(HostShutdownOperation {
                        completion: completion.clone(),
                        _worker: worker,
                    });
                    completion
                }
            }
        };
        loop {
            let result = completion.borrow_and_update().clone();
            if let Some(result) = result {
                return result.map_err(anyhow::Error::new);
            }
            completion
                .changed()
                .await
                .context("host shutdown worker stopped before reporting completion")?;
        }
    }

    async fn shutdown_inner(&self) -> Result<()> {
        let _shutdown = self.inner.runtime_shutdown_lock.lock().await;
        self.inner.runtime_operations.lock().unwrap().closing = true;
        self.inner.runtime_operations_token.cancel();
        self.inner.inbox_pruner.stop().await;
        self.shutdown_config_reload_coordinator().await;
        self.drain_runtime_operations().await;
        self.inner.context_resources.begin_close()?;
        let (entries, runtimes, temporary) = {
            let mut registry = self.inner.runtimes.write().await;
            match registry.phase {
                HostRuntimePhase::Open => {
                    registry.phase = HostRuntimePhase::Closing;
                    let entries = std::mem::take(&mut registry.agents)
                        .into_values()
                        .collect::<Vec<_>>();
                    for entry in &entries {
                        entry.runtime.close_execution_admission();
                        registry
                            .unloading_mutations
                            .insert(entry.generation, entry.runtime.clone());
                        registry.unloading_exits.insert(
                            entry.generation,
                            (entry.task.abort_handle(), entry.phase.clone()),
                        );
                    }
                    let runtimes = registry
                        .unloading_mutations
                        .values()
                        .cloned()
                        .collect::<Vec<_>>();
                    let temporary = registry
                        .temporary_runtimes
                        .iter()
                        .map(|(id, entry)| {
                            entry.runtime.close_execution_admission();
                            (
                                id.clone(),
                                entry.runtime.clone(),
                                entry.abort.clone(),
                                entry.phase.clone(),
                            )
                        })
                        .collect::<Vec<_>>();
                    (entries, runtimes, temporary)
                }
                HostRuntimePhase::Closing => bail!("host shutdown registry is already closing"),
                HostRuntimePhase::Closed => return Ok(()),
            }
        };
        self.stop_task_stop_supervisor_discovery();
        self.shutdown_runtime_recovery_coordinator().await;
        self.shutdown_task_result_wake_coordinator().await;
        self.inner
            .mutation_owners
            .shutdown_agent_list_repairs()
            .await;
        self.shutdown_daemon_runtime_db_retention().await;
        if let Err(error) = self.shutdown_daemon_session_activity().await {
            // Let listeners drain before serve retries the final activity save.
            tracing::warn!(error = %error, "session activity save failed during host shutdown; retaining dirty activity for final flush");
        }
        self.shutdown_daemon_memory_indexer().await;
        self.shutdown_daemon_deletion_coordinator().await;
        self.shutdown_mcp_host().await;
        self.shutdown_inbox_wake_bridge().await;
        let mut external_error = None;
        let mut retired_temporary = Vec::new();
        for (agent_id, runtime, abort, phase) in &temporary {
            let mut phase = phase.clone();
            runtime.retire_instance_locally("daemon_shutdown").await;
            abort.abort();
            while *phase.borrow_and_update() != AgentRuntimePhase::Terminated {
                if phase.changed().await.is_err() {
                    break;
                }
            }
            if let Err(error) = runtime.join_retiring_resources().await {
                external_error.get_or_insert(error);
                continue;
            }
            if let Err(error) = self
                .archive_temporary_runtime_identity_owned(agent_id)
                .await
            {
                external_error.get_or_insert(error);
            } else {
                retired_temporary.push(agent_id.clone());
            }
            // Homes remain available if the run's cleanup never completed.
        }
        let external_tasks = std::mem::take(
            &mut *self
                .inner
                .external_mutation_tasks
                .lock()
                .expect("external mutation tasks poisoned"),
        );
        for task in external_tasks {
            if let Err(error) = task.await {
                external_error.get_or_insert_with(|| anyhow::Error::new(error));
            }
        }
        // Accepted Host writers may finish after the first temporary drain.
        // Keep exact targets until their final publication gate is reconciled.
        for (agent_id, runtime, _, _) in &temporary {
            if let Err(error) = runtime.join_retiring_resources().await {
                retired_temporary.retain(|retired| retired != agent_id);
                external_error.get_or_insert(error);
            }
        }
        let mut tasks = VecDeque::with_capacity(entries.len());
        for entry in entries {
            let _ = entry.runtime.request_service_shutdown().await;
            tasks.push_back(entry.task);
        }
        if tokio::time::timeout(HOST_SHUTDOWN_GRACE, async {
            while let Some(task) = tasks.front_mut() {
                let _ = task.await;
                // Keep only unconsumed handles for timeout abort/join.
                tasks.pop_front();
            }
        })
        .await
        .is_err()
        {
            for task in &tasks {
                task.abort();
            }
            for task in tasks {
                let _ = task.await;
            }
        }
        let mut mutation_error = external_error;
        for runtime in runtimes {
            if let Err(error) = runtime.join_retiring_resources().await {
                tracing::warn!(error = %error, "runtime mutation drain failed during host shutdown");
                if mutation_error.is_none() {
                    mutation_error = Some(error);
                }
            }
        }
        self.shutdown_task_stop_supervisor().await;
        // Original Runtime producers have joined. Continue their durable Stop
        // responsibilities once without constructing a replacement Runtime.
        if let Err(error) = self.sweep_pending_task_stops_after_runtime_drain().await {
            mutation_error.get_or_insert(error);
        }
        self.inner.context_resources.join_writers().await?;
        let usage_flush = tokio::task::spawn_blocking({
            let db = self.inner.runtime_db.clone();
            move || db.flush_usage_attempts()
        })
        .await;
        match usage_flush {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::warn!(
                    error = %error,
                    "runtime usage attempt batch flush failed during host shutdown"
                );
                mutation_error.get_or_insert(error);
            }
            Err(error) => {
                let error = anyhow::Error::from(error)
                    .context("joining runtime usage attempt flush during host shutdown");
                mutation_error.get_or_insert(error);
            }
        }
        {
            let mut registry = self.inner.runtimes.write().await;
            registry.phase = HostRuntimePhase::Closed;
            registry.unloading_mutations.clear();
            registry.unloading_exits.clear();
            for agent_id in retired_temporary {
                registry.temporary_runtimes.remove(&agent_id);
            }
        }
        self.inner
            .runtime_db_maintenance_lock
            .lock()
            .expect("maintenance lease poisoned")
            .take();
        if let Some(error) = mutation_error {
            return Err(error.context("draining runtime mutations during host shutdown"));
        }
        Ok(())
    }

    /// Wait for the idle scheduler to exit before removing its generation.
    /// Timeout keeps the entry and its closed admission for a managed retry.
    pub(crate) async fn finish_idle_runtime_exit(
        &self,
        agent_id: &str,
        expected_generation: Option<u64>,
    ) -> Result<()> {
        let snapshot = loop {
            let constructing = {
                let registry = self.inner.runtimes.read().await;
                if let Some(slot) = registry.constructing.get(agent_id).filter(|slot| {
                    !*slot.completed.borrow()
                        && expected_generation
                            .is_none_or(|generation| slot.generation == generation)
                }) {
                    Some(slot.completed.clone())
                } else {
                    break registry
                        .agents
                        .get(agent_id)
                        .filter(|entry| {
                            expected_generation
                                .is_none_or(|generation| entry.generation == generation)
                        })
                        .map(|entry| {
                            (entry.phase.clone(), entry.generation, entry.runtime.clone())
                        });
                }
            };
            if let Some(mut completed) = constructing {
                while !*completed.borrow_and_update() {
                    if completed.changed().await.is_err() {
                        break;
                    }
                }
            }
        };
        let Some((mut phase, generation, runtime)) = snapshot else {
            return Ok(());
        };
        runtime.join_idle_owned_tasks().await?;
        tokio::time::timeout(HOST_SHUTDOWN_GRACE, async {
            while *phase.borrow_and_update() != AgentRuntimePhase::Terminated {
                if phase.changed().await.is_err() {
                    break;
                }
            }
        })
        .await
        .map_err(|_| anyhow!("idle runtime exit has not completed for {agent_id}"))?;
        let entry = {
            let mut registry = self.inner.runtimes.write().await;
            if registry
                .agents
                .get(agent_id)
                .is_some_and(|entry| entry.generation == generation)
            {
                let entry = registry.agents.remove(agent_id);
                if let Some(entry) = &entry {
                    registry.retain_unproved_original_processes(entry);
                }
                entry
            } else {
                None
            }
        };
        if let Some(entry) = entry {
            entry.task.await?;
        }
        Ok(())
    }

    /// A bounded keyset observation over loaded instances; never activates one.
    pub(crate) async fn scan_idle_runtime_candidates(
        &self,
        cursor: &mut Option<String>,
        limit: usize,
        grace: Duration,
        allow_new: bool,
    ) -> Result<Vec<(String, u64)>> {
        use std::ops::Bound::{Excluded, Unbounded};
        let batch = {
            let registry = self.inner.runtimes.read().await;
            if registry.phase != HostRuntimePhase::Open {
                return Ok(Vec::new());
            }
            registry
                .agents
                .range::<String, _>((
                    cursor.as_ref().map(Excluded).unwrap_or(Unbounded),
                    Unbounded,
                ))
                .take(limit)
                .map(|(id, entry)| {
                    (
                        id.clone(),
                        entry.generation,
                        entry.idle_observation.is_some()
                            && !entry.runtime.accepts_execution_admission(),
                    )
                })
                .collect::<Vec<_>>()
        };
        *cursor = if batch.len() == limit {
            batch.last().map(|(id, _, _)| id.clone())
        } else {
            None
        };
        let mut candidates = Vec::new();
        for (agent_id, generation, closing) in batch {
            if closing {
                if self.runtime_db().transaction(|tx| {
                    crate::runtime_db::reclamation::retirable_child_tx(tx, &agent_id)
                })? {
                    candidates.push((agent_id, generation));
                }
                continue;
            }
            let evidence = self.runtime_db().transaction(|tx| {
                if !crate::runtime_db::reclamation::retirable_child_tx(tx, &agent_id)?
                    || crate::runtime_db::reclamation::idle_blocker_tx(tx, &agent_id)?.is_some()
                {
                    return Ok(None);
                }
                crate::runtime_db::reclamation::idle_evidence_tx(tx, &agent_id).map(Some)
            })?;
            let mut registry = self.inner.runtimes.write().await;
            if registry.phase != HostRuntimePhase::Open
                || registry.recovering.contains_key(&agent_id)
            {
                continue;
            }
            let Some(entry) = registry
                .agents
                .get_mut(&agent_id)
                .filter(|entry| entry.generation == generation)
            else {
                continue;
            };
            if !matches!(
                *entry.phase.borrow(),
                AgentRuntimePhase::Running | AgentRuntimePhase::Terminated
            ) || !entry.runtime.accepts_execution_admission()
                || entry.runtime.resource_refresh_pending()
            {
                entry.idle_observation = None;
                continue;
            }
            let Some(evidence) = evidence else {
                entry.idle_observation = None;
                continue;
            };
            let now = std::time::Instant::now();
            match &entry.idle_observation {
                Some(observation) if observation.evidence == evidence => {
                    if allow_new && now.duration_since(observation.since) >= grace {
                        candidates.push((agent_id, generation));
                    }
                }
                _ => {
                    entry.idle_observation = Some(IdleRuntimeObservation {
                        evidence,
                        since: now,
                    })
                }
            }
        }
        Ok(candidates)
    }

    pub(crate) async fn try_retire_idle_runtime(
        &self,
        agent_id: &str,
        generation: u64,
    ) -> Result<()> {
        let bootstrap_lock = self.agent_bootstrap_lock(agent_id);
        let _bootstrap_guard = bootstrap_lock.lock().await;
        let snapshot = {
            let registry = self.inner.runtimes.read().await;
            anyhow::ensure!(
                registry.phase == HostRuntimePhase::Open
                    && !registry.recovering.contains_key(agent_id),
                "idle retirement admission closed"
            );
            registry
                .agents
                .get(agent_id)
                .filter(|entry| entry.generation == generation)
                .and_then(|entry| {
                    entry
                        .idle_observation
                        .as_ref()
                        .map(|observation| (entry.runtime.clone(), observation.evidence.clone()))
                })
        };
        let Some((runtime, expected_evidence)) = snapshot else {
            return Ok(());
        };
        if !runtime.accepts_execution_admission() {
            if self.runtime_db().transaction(|tx| {
                crate::runtime_db::reclamation::retirable_child_tx(tx, agent_id)
            })? {
                self.finish_idle_runtime_exit(agent_id, Some(generation))
                    .await?;
            }
            return Ok(());
        }
        anyhow::ensure!(
            !self.inner.daemon_deletion_token.is_cancelled(),
            "idle retirement coordinator stopping"
        );
        runtime
            .admit_idle_cleanup(|| {
                self.runtime_db().transaction(|tx| {
                    anyhow::ensure!(
                        crate::runtime_db::reclamation::retirable_child_tx(tx, agent_id)?,
                        "idle retirement target changed"
                    );
                    anyhow::ensure!(
                        crate::runtime_db::reclamation::idle_evidence_tx(tx, agent_id)?
                            == expected_evidence,
                        "idle retirement activity changed"
                    );
                    if let Some(blocker) =
                        crate::runtime_db::reclamation::idle_blocker_tx(tx, agent_id)?
                    {
                        anyhow::bail!("idle retirement blocked: {blocker}");
                    }
                    Ok(())
                })
            })
            .await?;
        tracing::info!(
            agent_id,
            generation,
            reason = "idle_retirement",
            "runtime instance exit requested"
        );
        self.finish_idle_runtime_exit(agent_id, Some(generation))
            .await?;
        tracing::info!(
            agent_id,
            generation,
            remaining_strong_handles = runtime.strong_handle_count().saturating_sub(1),
            "idle runtime instance exited"
        );
        Ok(())
    }

    pub async fn unload_runtime(&self, agent_id: &str) {
        if let Err(error) = self.drain_runtime_incarnation(agent_id, None).await {
            tracing::warn!(agent_id, error = %error, "runtime drain incomplete");
        }
    }

    pub(crate) async fn drain_retired_runtime(
        &self,
        agent_id: &str,
        incarnation: u64,
    ) -> Result<()> {
        self.drain_runtime_incarnation(agent_id, Some(incarnation))
            .await
    }

    pub(super) async fn drain_runtime_incarnation(
        &self,
        agent_id: &str,
        incarnation: Option<u64>,
    ) -> Result<()> {
        self.drain_runtime_scope(agent_id, incarnation, None).await
    }

    pub(super) async fn drain_runtime_scope(
        &self,
        agent_id: &str,
        incarnation: Option<u64>,
        owner_epoch: Option<u64>,
    ) -> Result<()> {
        let (entry, draining) = loop {
            let mut registry = self.inner.runtimes.write().await;
            if owner_epoch.is_none() {
                if let Some(mut completed) = registry
                    .constructing
                    .get(agent_id)
                    .filter(|slot| {
                        !*slot.completed.borrow()
                            && incarnation.is_none_or(|inc| slot.incarnation == inc)
                    })
                    .map(|slot| slot.completed.clone())
                {
                    drop(registry);
                    while !*completed.borrow_and_update() {
                        if completed.changed().await.is_err() {
                            break;
                        }
                    }
                    continue;
                }
            }
            let matches = |runtime: &RuntimeHandle| {
                incarnation.is_none_or(|incarnation| runtime.instance_incarnation() == incarnation)
                    && owner_epoch.is_none_or(|epoch| runtime.instance_owner_epoch() == epoch)
            };
            let entry = if registry.phase == HostRuntimePhase::Open
                && registry
                    .agents
                    .get(agent_id)
                    .is_some_and(|entry| matches(&entry.runtime))
            {
                registry.agents.remove(agent_id)
            } else {
                None
            };
            if let Some(entry) = &entry {
                entry.runtime.close_execution_admission();
                registry
                    .unloading_mutations
                    .insert(entry.generation, entry.runtime.clone());
                registry.unloading_exits.insert(
                    entry.generation,
                    (entry.task.abort_handle(), entry.phase.clone()),
                );
            }
            let draining = if entry.is_none() {
                registry
                    .unloading_mutations
                    .iter()
                    .filter_map(|(generation, runtime)| {
                        if runtime.instance_agent_id() != agent_id || !matches(runtime) {
                            return None;
                        }
                        registry
                            .unloading_exits
                            .get(generation)
                            .map(|(abort, phase)| {
                                (*generation, runtime.clone(), abort.clone(), phase.clone())
                            })
                    })
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            break (entry, draining);
        };
        if let Some(entry) = entry {
            let host = self.clone();
            let agent_id = agent_id.to_string();
            // Accepted retirement keeps responsibility after its caller leaves.
            let cleanup = tokio::spawn(async move {
                entry
                    .runtime
                    .retire_instance_locally("runtime_unloaded")
                    .await;
                let original_monitor = entry.task.abort_handle();
                entry.task.abort();
                let _ = entry.task.await;
                host.acknowledge_registered_loop_exit(&entry.runtime, &original_monitor)
                    .await?;
                let result = entry
                    .runtime
                    .join_retiring_resources_with_process_exit()
                    .await;
                if result.as_ref().is_ok_and(|proof| proof.is_some()) {
                    let mut registry = host.inner.runtimes.write().await;
                    if registry.phase == HostRuntimePhase::Open {
                        registry.unloading_mutations.remove(&entry.generation);
                        registry.unloading_exits.remove(&entry.generation);
                    }
                }
                host.notify_runtime_recovery(&agent_id).await;
                result.map(|_| ())
            });
            cleanup.await.context("runtime drain worker stopped")??;
        } else {
            for (generation, runtime, abort, mut phase) in draining {
                // Closing waits for external mutations before its own joins.
                // Drive this exact instance here; never wait for Host shutdown.
                runtime.retire_instance_locally("runtime_unloaded").await;
                abort.abort();
                while *phase.borrow_and_update() != AgentRuntimePhase::Terminated {
                    if phase.changed().await.is_err() {
                        break;
                    }
                }
                self.acknowledge_registered_loop_exit(&runtime, &abort)
                    .await?;
                let proof = runtime.join_retiring_resources_with_process_exit().await?;
                let mut registry = self.inner.runtimes.write().await;
                if proof.is_some() && registry.phase == HostRuntimePhase::Open {
                    registry.unloading_mutations.remove(&generation);
                    registry.unloading_exits.remove(&generation);
                }
            }
            self.notify_runtime_recovery(agent_id).await;
        }
        Ok(())
    }
}
