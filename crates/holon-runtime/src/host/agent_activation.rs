use super::*;

impl RuntimeHost {
    pub async fn default_runtime(&self) -> Result<RuntimeHandle> {
        self.default_runtime_observed(None).await
    }

    pub async fn default_runtime_observed(
        &self,
        observation: Option<crate::startup::StartupObservation>,
    ) -> Result<RuntimeHandle> {
        let config = self.config();
        let agent_id = &config.default_agent_id;
        let identity = self.agent_identity_record(agent_id)?;
        if config.default_agent_explicitly_configured
            && !identity
                .as_ref()
                .is_some_and(|identity| identity.status == AgentRegistryStatus::Active)
        {
            bail!("configured default agent {agent_id} is unavailable");
        }
        if !config.default_agent_explicitly_configured && identity.is_none() {
            self.ensure_default_agent_identity()?;
        }
        self.activate_agent_observed(
            agent_id,
            RuntimeActivationReason::AgentLifecycle,
            observation,
        )
        .await
    }

    /// Daemon initialization must observe default-agent bootstrap before dispatch.
    pub async fn default_runtime_bootstrapped_observed(
        &self,
        observation: Option<crate::startup::StartupObservation>,
    ) -> Result<RuntimeHandle> {
        let runtime = self.default_runtime_observed(observation).await?;
        runtime.wait_for_bootstrap().await?;
        Ok(runtime)
    }

    pub fn get_or_create_agent<'a>(
        &'a self,
        agent_id: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<RuntimeHandle>> + Send + 'a>> {
        self.activate_agent(agent_id, RuntimeActivationReason::AgentLifecycle)
    }

    pub(crate) fn activate_agent<'a>(
        &'a self,
        agent_id: &'a str,
        reason: RuntimeActivationReason,
    ) -> Pin<Box<dyn Future<Output = Result<RuntimeHandle>> + Send + 'a>> {
        self.activate_agent_observed(agent_id, reason, None)
    }

    pub(super) fn activate_agent_observed<'a>(
        &'a self,
        agent_id: &'a str,
        reason: RuntimeActivationReason,
        observation: Option<crate::startup::StartupObservation>,
    ) -> Pin<Box<dyn Future<Output = Result<RuntimeHandle>> + Send + 'a>> {
        self.activate_agent_observed_for_incarnation(agent_id, reason, observation, None)
    }

    pub(super) fn activate_agent_observed_for_incarnation<'a>(
        &'a self,
        agent_id: &'a str,
        reason: RuntimeActivationReason,
        observation: Option<crate::startup::StartupObservation>,
        expected_incarnation: Option<u64>,
    ) -> Pin<Box<dyn Future<Output = Result<RuntimeHandle>> + Send + 'a>> {
        Box::pin(async move {
            if self.inner.runtime_operations_token.is_cancelled() {
                return Err(anyhow::Error::new(RuntimeAdmissionClosed));
            }
            self.ensure_runtime_recovery_coordinator();
            self.validate_agent_id(agent_id)?;
            let config = self.config();
            let default_identity_missing = if agent_id == config.default_agent_id {
                let host = self.clone();
                let agent_id = agent_id.to_string();
                spawn_blocking(move || host.agent_identity_record(&agent_id))
                    .await??
                    .is_none()
            } else {
                false
            };
            if default_identity_missing {
                if config.default_agent_explicitly_configured {
                    bail!("configured default agent {agent_id} is unavailable");
                }
                match reason {
                    RuntimeActivationReason::StartupRecovery
                    | RuntimeActivationReason::SchedulerDispatch
                    | RuntimeActivationReason::Wake
                    | RuntimeActivationReason::ExternalIngress
                    | RuntimeActivationReason::OperatorQuarantineRetry
                    | RuntimeActivationReason::ChildSupervision => {
                        return Err(anyhow!(
                            "default agent {} has not been created yet",
                            agent_id
                        ));
                    }
                    RuntimeActivationReason::OperatorControl
                    | RuntimeActivationReason::AgentLifecycle => {
                        self.ensure_default_agent_identity()?;
                    }
                }
            }
            let identity = self.active_agent_identity_async(agent_id).await?;
            if expected_incarnation.is_some_and(|expected| expected != identity.incarnation) {
                return Err(RuntimeError::policy(
                    "agent_incarnation_mismatch",
                    "invocation target incarnation changed before activation",
                )
                .into());
            }
            {
                let registry = self.inner.runtimes.read().await;
                if registry.phase != HostRuntimePhase::Open {
                    return Err(anyhow::Error::new(RuntimeAdmissionClosed));
                }
                if let Some(entry) = registry.agents.get(agent_id) {
                    if entry.accepts_activation(reason) {
                        if expected_incarnation.is_some_and(|expected| {
                            expected != entry.runtime.instance_incarnation()
                        }) {
                            return Err(RuntimeError::policy(
                                "agent_incarnation_mismatch",
                                "invocation target instance changed before activation",
                            )
                            .into());
                        }
                        return Ok(entry.runtime.clone());
                    }
                }
            }
            // A host task retains the guards through storage writes and registration,
            // even if the requesting future is cancelled during construction.
            let host = self.clone();
            let agent_id = agent_id.to_string();
            let request_cancelled = CancellationToken::new();
            let _cancel_on_drop = request_cancelled.clone().drop_guard();
            self.start_runtime_operation(async move {
                host.activate_cold_agent(
                    &agent_id,
                    reason,
                    observation,
                    &request_cancelled,
                    expected_incarnation,
                )
                .await
            })?
            .await?
        })
    }

    pub(super) fn cold_activation_gate(&self, agent_id: &str) -> Arc<AsyncMutex<()>> {
        let mut gates = self.inner.cold_activation_gates.lock().unwrap();
        if let Some(gate) = gates.get(agent_id).and_then(Weak::upgrade) {
            return gate;
        }
        gates.retain(|_, gate| gate.strong_count() != 0);
        let gate = Arc::new(AsyncMutex::new(()));
        gates.insert(agent_id.to_owned(), Arc::downgrade(&gate));
        gate
    }

    async fn activate_cold_agent(
        &self,
        agent_id: &str,
        reason: RuntimeActivationReason,
        observation: Option<crate::startup::StartupObservation>,
        request_cancelled: &CancellationToken,
        expected_incarnation: Option<u64>,
    ) -> Result<RuntimeHandle> {
        if agent_id != self.config().default_agent_id && self.bootstrap_mode_active() {
            self.wait_for_runtime_operation(request_cancelled, self.wait_for_bootstrap_ready())
                .await??;
        }
        // A second cold activation must not reserve mutation ownership for
        // reconciliation while the first is trying to claim it for construction.
        let activation_guard = self
            .wait_for_runtime_operation(
                request_cancelled,
                self.cold_activation_gate(agent_id).lock_owned(),
            )
            .await?;
        {
            let _bootstrap_handoff_guard = self
                .wait_for_runtime_operation(
                    request_cancelled,
                    self.inner.bootstrap_handoff_lock.lock(),
                )
                .await?;
            let identity = self.active_agent_identity_async(agent_id).await?;
            if expected_incarnation.is_some_and(|expected| expected != identity.incarnation) {
                return Err(RuntimeError::policy(
                    "agent_incarnation_mismatch",
                    "invocation target incarnation changed before activation",
                )
                .into());
            }
            self.wait_for_runtime_operation(
                request_cancelled,
                self.ensure_task_worktree_activation_open(agent_id, identity.incarnation),
            )
            .await??;
            {
                let registry = self
                    .wait_for_runtime_operation(request_cancelled, self.inner.runtimes.read())
                    .await?;
                if registry.phase != HostRuntimePhase::Open {
                    return Err(anyhow::Error::new(RuntimeAdmissionClosed));
                }
                if let Some(entry) = registry.agents.get(agent_id) {
                    if entry.accepts_activation(reason) {
                        if expected_incarnation.is_some_and(|expected| {
                            expected != entry.runtime.instance_incarnation()
                        }) {
                            return Err(RuntimeError::policy(
                                "agent_incarnation_mismatch",
                                "invocation target instance changed before activation",
                            )
                            .into());
                        }
                        return Ok(entry.runtime.clone());
                    }
                }
            }
            if agent_id == self.config().default_agent_id {
                self.ensure_default_agent_home_initialized().await?;
            }
        }
        loop {
            let identity = self.active_agent_identity_async(agent_id).await?;
            let owner = self
                .inner
                .mutation_owners
                .current_owner(agent_id, identity.incarnation)?;
            // Owner waits never retain the registry or bootstrap handoff.
            match self
                .wait_for_runtime_operation(
                    request_cancelled,
                    MutationOwner::reserve_all(vec![owner]),
                )
                .await?
            {
                Ok(mut reservations) => {
                    if let Err(error) = self.reconcile_external_mutations(&mut reservations).await {
                        if let Some(MutationOwnerError::NeedsReconcile(key)) =
                            error.downcast_ref::<MutationOwnerError>()
                        {
                            if !MutationReservation::has_recoverable_pending_recovery(&reservations)
                            {
                                return Err(crate::runtime::StateMutationReconcileUnknownError {
                                    key: key.clone(),
                                }
                                .into());
                            }
                        }
                        return Err(error);
                    }
                }
                Err(MutationOwnerError::Replaced) => continue,
                Err(error) => return Err(error.into()),
            }
            let bootstrap_handoff_guard = self
                .wait_for_runtime_operation(
                    request_cancelled,
                    self.inner.bootstrap_handoff_lock.lock(),
                )
                .await?;
            let identity = self.active_agent_identity_async(agent_id).await?;
            if expected_incarnation.is_some_and(|expected| expected != identity.incarnation) {
                return Err(RuntimeError::policy(
                    "agent_incarnation_mismatch",
                    "invocation target incarnation changed before activation",
                )
                .into());
            }
            self.wait_for_runtime_operation(
                request_cancelled,
                self.ensure_task_worktree_activation_open(agent_id, identity.incarnation),
            )
            .await??;
            enum PreConstruct {
                Existing(RuntimeHandle),
                WaitFailed(watch::Receiver<AgentRuntimePhase>),
                WaitConstructing(watch::Receiver<bool>),
                IdentityChanged,
                Admitted {
                    generation: u64,
                    admission_closed: Arc<AtomicBool>,
                    signal: ConstructingSlotSignal,
                },
            }
            let pre_construct = {
                let mut registry = self
                    .wait_for_runtime_operation(request_cancelled, self.inner.runtimes.write())
                    .await?;
                if registry.phase != HostRuntimePhase::Open
                    || self.inner.runtime_operations.lock().unwrap().closing
                    || self.inner.runtime_operations_token.is_cancelled()
                {
                    return Err(anyhow::Error::new(RuntimeAdmissionClosed));
                }
                if !self.inner.registry.matches_agent_identity(&identity) {
                    PreConstruct::IdentityChanged
                } else if let Some(slot) = registry
                    .constructing
                    .get(agent_id)
                    .filter(|slot| !*slot.completed.borrow())
                {
                    PreConstruct::WaitConstructing(slot.completed.clone())
                } else {
                    let mut failed_runtime_phase = None;
                    let mut existing_runtime = None;
                    if let Some(entry) = registry.agents.get(agent_id) {
                        if entry.accepts_activation(reason) {
                            if expected_incarnation.is_some_and(|expected| {
                                expected != entry.runtime.instance_incarnation()
                            }) {
                                return Err(RuntimeError::policy(
                                    "agent_incarnation_mismatch",
                                    "invocation target instance changed before activation",
                                )
                                .into());
                            }
                            existing_runtime = Some(entry.runtime.clone());
                        } else if !entry.task.is_finished()
                            && *entry.phase.borrow() != AgentRuntimePhase::Terminated
                            && (*entry.phase.borrow() == AgentRuntimePhase::FailedCleaning
                                || entry.runtime.bootstrap_failed()
                                || !entry.runtime.accepts_execution_admission())
                        {
                            failed_runtime_phase = Some(entry.phase.clone());
                        }
                    }
                    if let Some(runtime) = existing_runtime {
                        PreConstruct::Existing(runtime)
                    } else if let Some(phase) = failed_runtime_phase {
                        PreConstruct::WaitFailed(phase)
                    } else {
                        registry.validate_retiring_process_instance_budget(
                            agent_id,
                            identity.incarnation,
                            &self.inner.input_evidence_budget,
                        )?;
                        if registry.quarantines.blocks_activation(
                            agent_id,
                            identity.incarnation,
                            reason,
                            tokio::time::Instant::now(),
                        ) {
                            let (stage, entry_reason) = registry
                                .quarantines
                                .entry(agent_id, identity.incarnation)
                                .unwrap_or((
                                    crate::daemon::QuarantineStage::StorageConstructor,
                                    crate::daemon::QuarantineReason::ProjectionChanged,
                                ));
                            return Err(AgentQuarantined {
                                agent_id: agent_id.to_owned(),
                                incarnation: identity.incarnation,
                                stage,
                                reason: entry_reason,
                            }
                            .into());
                        }
                        if request_cancelled.is_cancelled() {
                            return Err(anyhow::Error::new(RuntimeAdmissionClosed));
                        }
                        registry.ever_activated = true;
                        let generation = registry.next_generation;
                        let admission_closed = Arc::new(AtomicBool::new(false));
                        let (signal, completed) = ConstructingSlotSignal::new();
                        registry.constructing.insert(
                            agent_id.to_string(),
                            ConstructingRuntimeSlot {
                                incarnation: identity.incarnation,
                                generation,
                                admission_closed: admission_closed.clone(),
                                completed,
                            },
                        );
                        PreConstruct::Admitted {
                            generation,
                            admission_closed,
                            signal,
                        }
                    }
                }
            };
            let (generation, admission_closed, signal) = match pre_construct {
                PreConstruct::Existing(runtime) => return Ok(runtime),
                PreConstruct::IdentityChanged => {
                    drop(bootstrap_handoff_guard);
                    continue;
                }
                PreConstruct::WaitFailed(mut phase) => {
                    drop(bootstrap_handoff_guard);
                    while *phase.borrow_and_update() != AgentRuntimePhase::Terminated {
                        if self
                            .wait_for_runtime_operation(request_cancelled, phase.changed())
                            .await?
                            .is_err()
                        {
                            break;
                        }
                    }
                    continue;
                }
                PreConstruct::WaitConstructing(mut completed) => {
                    drop(bootstrap_handoff_guard);
                    while !*completed.borrow_and_update() {
                        if self
                            .wait_for_runtime_operation(request_cancelled, completed.changed())
                            .await?
                            .is_err()
                        {
                            break;
                        }
                    }
                    continue;
                }
                PreConstruct::Admitted {
                    generation,
                    admission_closed,
                    signal,
                } => (generation, admission_closed, signal),
            };

            let constructed = self
                .construct_runtime_blocking(
                    agent_id,
                    Some((reason, generation)),
                    observation.clone(),
                )
                .await;
            let worktree_check = if constructed.is_ok() {
                self.ensure_task_worktree_activation_open(agent_id, identity.incarnation)
                    .await
            } else {
                Ok(())
            };

            enum PostConstruct {
                RetryOwner,
                Quarantined {
                    failure: AgentQuarantined,
                    snapshot: Option<(String, crate::daemon::QuarantineBoot)>,
                },
                Failed(anyhow::Error),
                AbortBeforeStart {
                    runtime: RuntimeHandle,
                    error: anyhow::Error,
                },
                StartFailed {
                    task: JoinHandle<()>,
                    error: anyhow::Error,
                },
                Installed {
                    runtime: RuntimeHandle,
                    stale_entry: Option<AgentEntry>,
                    quarantine_snapshot: Option<(String, crate::daemon::QuarantineBoot)>,
                },
            }

            let post_construct = {
                let mut registry = self.inner.runtimes.write().await;
                registry.constructing.remove(agent_id);
                drop(signal);
                match constructed {
                    Err(error)
                        if error
                            .downcast_ref::<MutationOwnerError>()
                            .is_some_and(|error| {
                                matches!(
                                    error,
                                    MutationOwnerError::Busy
                                        | MutationOwnerError::Replaced
                                        | MutationOwnerError::NeedsReconcile(_)
                                )
                            }) =>
                    {
                        PostConstruct::RetryOwner
                    }
                    Err(error) => {
                        let local_reason =
                            crate::runtime::AgentRecoveryConstructorQuarantine::from_error(&error)
                                .filter(|failure| {
                                    failure.agent_id == agent_id
                                        && failure.incarnation == identity.incarnation
                                })
                                .map(|failure| {
                                    use crate::runtime_db::input_evidence_snapshot::ConstructorQuarantineSource;
                                    match failure.kind {
                                        ConstructorQuarantineSource::ProviderRecoverySourceUnproven => (
                                            crate::daemon::QuarantineReason::CurrentProviderRecoveryEvidenceUnproven,
                                            None,
                                        ),
                                        ConstructorQuarantineSource::StrictInputEvidenceReferenceMissing => (
                                            crate::daemon::QuarantineReason::BootstrapStateInconsistent,
                                            Some(
                                                holon_daemon::quarantine::QuarantineDetailCode::InputEvidenceReferenceMissing,
                                            ),
                                        ),
                                        ConstructorQuarantineSource::WorkProjectionConflict
                                        | ConstructorQuarantineSource::TaskProjectionConflict => (
                                            crate::daemon::QuarantineReason::BootstrapStateInconsistent,
                                            None,
                                        ),
                                    }
                                });
                        #[cfg(any(
                            all(
                                test,
                                any(holon_lib_test_shard = "d", holon_lib_test_shard = "core-b")
                            ),
                            feature = "http-test-support"
                        ))]
                        let local_reason = local_reason.or_else(|| {
                            error
                                .downcast_ref::<crate::runtime::AgentConstructorQuarantine>()
                                .filter(|failure| {
                                    failure.agent_id == agent_id
                                        && failure.incarnation == identity.incarnation
                                })
                                .map(|_| (crate::daemon::QuarantineReason::ProjectionChanged, None))
                        });
                        if let Some((local_reason, detail_code)) = local_reason {
                            registry.next_generation = registry.next_generation.saturating_add(1);
                            let failure = registry.quarantines.record(
                                agent_id,
                                identity.incarnation,
                                generation,
                                crate::daemon::QuarantineStage::StorageConstructor,
                                local_reason,
                                detail_code,
                                tokio::time::Instant::now(),
                            );
                            tracing::warn!(
                                agent_id,
                                incarnation = failure.incarnation,
                                generation,
                                reason = ?local_reason,
                                "isolated agent during runtime construction"
                            );
                            let snapshot = registry.quarantines.snapshot_boot();
                            PostConstruct::Quarantined { failure, snapshot }
                        } else {
                            PostConstruct::Failed(error)
                        }
                    }
                    Ok((runtime, agent_observation)) => {
                        let abort_reason = if let Err(error) = worktree_check {
                            Some(error)
                        } else if registry.phase != HostRuntimePhase::Open {
                            Some(anyhow::Error::new(RuntimeAdmissionClosed))
                        } else if admission_closed.load(Ordering::Acquire)
                            || !self.inner.registry.matches_agent_identity(&identity)
                        {
                            Some(
                                self.active_agent_identity(agent_id)
                                    .err()
                                    .map(anyhow::Error::new)
                                    .unwrap_or_else(|| {
                                        RuntimeError::policy(
                                            "agent_incarnation_mismatch",
                                            "invocation target identity changed during construction",
                                        )
                                        .into()
                                    }),
                            )
                        } else if registry.next_generation != generation {
                            Some(anyhow!(
                                "runtime generation advanced unexpectedly during construction"
                            ))
                        } else if let Err(error) = registry
                            .validate_retiring_process_instance_budget(
                                agent_id,
                                identity.incarnation,
                                &self.inner.input_evidence_budget,
                            )
                        {
                            Some(error)
                        } else if registry.quarantines.blocks_activation(
                            agent_id,
                            identity.incarnation,
                            reason,
                            tokio::time::Instant::now(),
                        ) {
                            let (stage, entry_reason) = registry
                                .quarantines
                                .entry(agent_id, identity.incarnation)
                                .unwrap_or((
                                    crate::daemon::QuarantineStage::StorageConstructor,
                                    crate::daemon::QuarantineReason::ProjectionChanged,
                                ));
                            Some(
                                AgentQuarantined {
                                    agent_id: agent_id.to_owned(),
                                    incarnation: identity.incarnation,
                                    stage,
                                    reason: entry_reason,
                                }
                                .into(),
                            )
                        } else if registry
                            .agents
                            .get(agent_id)
                            .is_some_and(|entry| entry.accepts_activation(reason))
                        {
                            Some(anyhow!(
                                "agent {agent_id} already installed an active runtime during construction"
                            ))
                        } else {
                            None
                        };

                        if let Some(error) = abort_reason {
                            PostConstruct::AbortBeforeStart { runtime, error }
                        } else {
                            match self.start_constructed_runtime(
                                agent_id,
                                runtime,
                                Some((reason, generation)),
                                agent_observation,
                            ) {
                                Err((error, task)) => PostConstruct::StartFailed { task, error },
                                Ok((runtime, runtime_task, phase)) => {
                                    registry.next_generation =
                                        registry.next_generation.saturating_add(1);
                                    let stale_entry = registry.agents.remove(agent_id);
                                    if let Some(entry) = &stale_entry {
                                        entry.runtime.close_execution_admission();
                                        registry.retain_unproved_original_processes(entry);
                                    }
                                    tracing::debug!(
                                        agent_id,
                                        activation_reason = reason.as_str(),
                                        "activating agent runtime"
                                    );
                                    registry.agents.insert(
                                        agent_id.to_string(),
                                        AgentEntry {
                                            runtime: runtime.clone(),
                                            task: runtime_task,
                                            phase,
                                            generation,
                                            quarantine_retry_pending: reason
                                                == RuntimeActivationReason::OperatorQuarantineRetry,
                                            idle_observation: None,
                                        },
                                    );
                                    let quarantine_snapshot = registry
                                        .quarantines
                                        .clear_on_install(agent_id)
                                        .then(|| registry.quarantines.snapshot_boot())
                                        .flatten();
                                    PostConstruct::Installed {
                                        runtime,
                                        stale_entry,
                                        quarantine_snapshot,
                                    }
                                }
                            }
                        }
                    }
                }
            };

            match post_construct {
                PostConstruct::RetryOwner => {
                    drop(bootstrap_handoff_guard);
                    continue;
                }
                PostConstruct::Quarantined { failure, snapshot } => {
                    quarantine::persist_quarantine_snapshot(self, snapshot).await;
                    return Err(failure.into());
                }
                PostConstruct::Failed(error) => return Err(error),
                PostConstruct::AbortBeforeStart { runtime, error } => {
                    drop(bootstrap_handoff_guard);
                    runtime
                        .retire_instance_locally("activation_aborted_before_start")
                        .await;
                    let _ = runtime.join_retiring_resources().await;
                    return Err(error);
                }
                PostConstruct::StartFailed { task, error } => {
                    let _ = task.await;
                    return Err(error);
                }
                PostConstruct::Installed {
                    runtime,
                    stale_entry,
                    quarantine_snapshot,
                } => {
                    if quarantine_snapshot.is_some() {
                        quarantine::persist_quarantine_snapshot(self, quarantine_snapshot).await;
                    }
                    drop(bootstrap_handoff_guard);
                    drop(activation_guard);
                    if let Some(entry) = stale_entry {
                        let _ = entry.task.await;
                    }
                    self.ensure_task_result_wake_coordinator(&tokio::runtime::Handle::current());
                    return Ok(runtime);
                }
            }
        }
    }

    pub(super) fn construct_runtime(
        &self,
        agent_id: &str,
        observation: Option<&crate::startup::StartupObservation>,
        owner_activation: Option<(RuntimeActivationReason, u64)>,
    ) -> Result<RuntimeHandle> {
        #[cfg(test)]
        {
            let gate = self.inner.runtime_constructor_gate.lock().unwrap().take();
            if let Some((started, release)) = gate {
                let _ = started.send(agent_id.to_string());
                release
                    .recv_timeout(Duration::from_secs(5))
                    .expect("runtime constructor gate was not released");
            }
        }
        let config = self.config();
        let static_provider = self
            .inner
            .static_provider
            .lock()
            .expect("static provider lock poisoned")
            .clone();
        let constructor = observation.map(|observation| observation.phase("storage_constructor"));
        let bridge = RuntimeHostBridge {
            owner_activation,
            ..self.bridge()
        };
        let runtime_result = if let Some(provider) = static_provider {
            RuntimeHandle::new_static_with_host_bridge(
                agent_id.to_string(),
                self.agent_data_dir(agent_id),
                InitialWorkspaceBinding::Detached,
                config.callback_base_url.clone(),
                provider.clone(),
                config.default_agent_id.clone(),
                self.runtime_context_config(),
                config.user_home_dir.clone(),
                self.inner.runtime_db.clone(),
                bridge,
                RuntimeModelCatalog::from_config(&config),
                self.inner.event_bus.clone(),
                config.stored_config.runtime.timezone.clone(),
            )
        } else {
            RuntimeHandle::new_reconfigurable_with_host_bridge(
                agent_id.to_string(),
                self.agent_data_dir(agent_id),
                InitialWorkspaceBinding::Detached,
                config.callback_base_url.clone(),
                (*config).clone(),
                config.default_agent_id.clone(),
                self.runtime_context_config(),
                self.inner.runtime_db.clone(),
                bridge,
                self.inner.event_bus.clone(),
            )
        };
        if let Some(constructor) = constructor {
            constructor.finish(&runtime_result);
        }
        runtime_result
    }

    pub(super) async fn construct_runtime_blocking(
        &self,
        agent_id: &str,
        owner_activation: Option<(RuntimeActivationReason, u64)>,
        observation: Option<crate::startup::StartupObservation>,
    ) -> Result<(RuntimeHandle, Option<crate::startup::StartupObservation>)> {
        let recovery_generation = owner_activation.map(|(_, generation)| generation);
        let observation =
            observation.map(|observation| observation.for_agent(agent_id, recovery_generation));
        let host = self.clone();
        let runtime_agent_id = agent_id.to_string();
        let constructor_observation = observation.clone();
        let runtime = spawn_blocking(move || {
            #[cfg(any(
                all(test, any(holon_lib_test_shard = "d", holon_lib_test_shard = "core-b")),
                feature = "http-test-support"
            ))]
            if let Some(error) = host
                .inner
                .test_constructor_outcomes
                .lock()
                .unwrap()
                .remove(&runtime_agent_id)
            {
                return Err(error);
            }
            host.construct_runtime(
                &runtime_agent_id,
                constructor_observation.as_ref(),
                owner_activation,
            )
        })
        .await??;
        Ok((runtime, observation))
    }

    pub(super) fn start_constructed_runtime(
        &self,
        agent_id: &str,
        runtime: RuntimeHandle,
        owner_activation: Option<(RuntimeActivationReason, u64)>,
        observation: Option<crate::startup::StartupObservation>,
    ) -> std::result::Result<
        (
            RuntimeHandle,
            JoinHandle<()>,
            watch::Receiver<AgentRuntimePhase>,
        ),
        (anyhow::Error, JoinHandle<()>),
    > {
        let recovery_generation = owner_activation.map(|(_, generation)| generation);
        // The owning host task keeps the activation guards through registration
        // or temporary-runtime handoff, even if its requester is cancelled.
        #[cfg(test)]
        if let Some(gate) = self
            .inner
            .clock_recovery_dispatch_gates
            .lock()
            .unwrap()
            .get(agent_id)
            .cloned()
        {
            runtime.set_clock_recovery_dispatch_gate_for_test(gate);
        }
        #[cfg(test)]
        if let Some(hook) = self
            .inner
            .bootstrap_inactive_queue_before_commit_hooks
            .lock()
            .unwrap()
            .get(agent_id)
            .cloned()
        {
            runtime.set_bootstrap_inactive_queue_before_commit_hook_for_test(Some(hook));
        }
        #[cfg(any(test, feature = "http-test-support"))]
        if let Some(hooks) = self
            .inner
            .post_commit_fault_hooks
            .lock()
            .unwrap()
            .get(agent_id)
            .cloned()
        {
            runtime.set_post_commit_fault_hooks_for_test(hooks);
        }
        runtime.enable_memory_index_notify(self.inner.memory_index_notify.clone());
        let (phase_tx, phase_rx) = watch::channel(AgentRuntimePhase::Bootstrapping);
        let runtime_recovery_tx = self.inner.runtime_recovery_tx.clone();
        let runtime_task = tokio::spawn(
            {
                let runtime = runtime.clone();
                let agent_id = agent_id.to_string();
                async move {
                    let mut run = Box::pin(runtime.clone().run_with_startup_observation(observation));
                    let result = tokio::select! {
                        result = &mut run => result,
                        bootstrap = runtime.wait_for_bootstrap() => {
                            match bootstrap {
                                Ok(()) => {
                                    phase_tx.send_replace(AgentRuntimePhase::Running);
                                }
                                Err(_) => {
                                    phase_tx.send_replace(AgentRuntimePhase::FailedCleaning);
                                }
                            }
                            run.await
                        }
                    };
                    let fenced_for_startup_quarantine = runtime.is_startup_quarantine_fenced();
                    let retryable_failure = if fenced_for_startup_quarantine {
                        None
                    } else {
                        result
                            .as_ref()
                            .err()
                            .map(|error| describe_runtime_error(error).retryable)
                    };
                    if let Err(error) = result {
                        phase_tx.send_replace(AgentRuntimePhase::FailedCleaning);
                        runtime.record_runtime_loop_failure(&error).await;
                        if !fenced_for_startup_quarantine {
                            tracing::warn!(
                                agent_id,
                                "agent runtime loop stopped; host recovery will rebuild it when safe"
                            );
                        }
                    }
                    phase_tx.send_replace(AgentRuntimePhase::Terminated);
                    if let (Some(generation), Some(retryable)) =
                        (recovery_generation, retryable_failure)
                    {
                        let _ = runtime_recovery_tx.send(RuntimeRecoveryNotice {
                            agent_id,
                            generation,
                            retryable,
                        });
                    }
                }
            }
            .with_current_subscriber(),
        );
        if let Err(error) = runtime.register_original_loop_monitor(runtime_task.abort_handle()) {
            runtime_task.abort();
            return Err((error, runtime_task));
        }
        Ok((runtime, runtime_task, phase_rx))
    }
}
