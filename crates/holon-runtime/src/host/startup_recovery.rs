use super::*;

impl RuntimeHost {
    pub async fn recover_orphaned_queue_claims_at_startup(&self) -> Result<Vec<String>> {
        self.recover_startup_observed(&crate::startup::StartupObservation::new())
            .await
    }

    pub async fn recover_startup_observed(
        &self,
        observation: &crate::startup::StartupObservation,
    ) -> Result<Vec<String>> {
        let (recovered, dispatch) = self.recover_startup_deferred_observed(observation).await?;
        dispatch.release();
        Ok(recovered)
    }

    /// Keep recovered owners idle until the caller completes daemon initialization.
    pub async fn recover_startup_deferred_observed(
        &self,
        observation: &crate::startup::StartupObservation,
    ) -> Result<(Vec<String>, StartupDispatchCompletion)> {
        let host = self.clone();
        let observation = observation.clone();
        let recovery: std::pin::Pin<Box<dyn Future<Output = _> + Send>> = Box::pin(async move {
            let admission = AcceptedStartupRecovery {
                host: Arc::downgrade(&host.inner),
            };
            host.recover_orphaned_queue_claims_at_startup_inner(&admission, &observation)
                .await
        });
        self.run_owned_external_mutation(recovery).await
    }

    async fn recover_orphaned_queue_claims_at_startup_inner(
        &self,
        admission: &AcceptedStartupRecovery,
        observation: &crate::startup::StartupObservation,
    ) -> Result<(Vec<String>, StartupDispatchCompletion)> {
        let phase = observation.phase("agent_recovery");
        let mut candidates = 0usize;
        let mut completed = 0usize;
        let mut skipped = 0usize;
        let mut quarantined = 0usize;
        let mut failed = 0usize;
        let mut dispatch = None;
        let result = async {
            let durable_scope = observation.scope("durable_reconcile");
            let (recovery_report, _scope_summary) = self
                .durable_reconcile_scope(admission, observation, durable_scope)
                .await?;
            observation.observe_sync("agent_list_publication", || self.refresh_agent_list())?;
            let recovered_queue_agent_ids = recovery_report.recovered_queue_agent_ids.clone();
            let (
                recovery_agent_ids,
                queue_recovery_candidate_ids,
                active_task_owner_ids,
                active_timer_owner_ids,
            ) = observation.observe_sync("candidate_discovery", || {
                let queue_recovery_candidate_ids = self
                    .runtime_db()
                    .queue_entries()
                    .recovery_candidate_agent_ids()?
                    .into_iter()
                    .collect::<std::collections::BTreeSet<_>>();
                let active_task_owner_ids = self
                    .runtime_db()
                    .tasks()
                    .active_owner_agent_ids()?
                    .into_iter()
                    .collect::<std::collections::BTreeSet<_>>();
                let active_timer_owner_ids = self
                    .runtime_db()
                    .timers()
                    .active_owner_agent_ids()?
                    .into_iter()
                    .collect::<std::collections::BTreeSet<_>>();
                let wait_recheck_owner_ids = self
                    .runtime_db()
                    .wait_conditions()
                    .recheck_owner_agent_ids()?
                    .into_iter()
                    .collect::<std::collections::BTreeSet<_>>();
                let mut recovery_agent_ids = recovered_queue_agent_ids
                    .iter()
                    .cloned()
                    .collect::<std::collections::BTreeSet<_>>();
                recovery_agent_ids.extend(queue_recovery_candidate_ids.iter().cloned());
                recovery_agent_ids.extend(active_task_owner_ids.iter().cloned());
                recovery_agent_ids.extend(active_timer_owner_ids.iter().cloned());
                recovery_agent_ids.extend(wait_recheck_owner_ids.iter().cloned());
                recovery_agent_ids.extend(
                    recovery_report
                        .recovered_execution_agent_ids
                        .iter()
                        .cloned(),
                );
                tracing::info!(
                    startup_id = %observation.startup_id,
                    recovered_queue = recovered_queue_agent_ids.len(),
                    queue = queue_recovery_candidate_ids.len(),
                    tasks = active_task_owner_ids.len(),
                    timers = active_timer_owner_ids.len(),
                    waits = wait_recheck_owner_ids.len(),
                    executions = recovery_report.recovered_execution_agent_ids.len(),
                    candidates = recovery_agent_ids.len(),
                    duplicates_removed = recovered_queue_agent_ids.len()
                        + queue_recovery_candidate_ids.len()
                        + active_task_owner_ids.len()
                        + active_timer_owner_ids.len()
                        + wait_recheck_owner_ids.len()
                        + recovery_report.recovered_execution_agent_ids.len()
                        - recovery_agent_ids.len(),
                    "startup recovery candidates discovered"
                );
                Ok((
                    recovery_agent_ids,
                    queue_recovery_candidate_ids,
                    active_task_owner_ids,
                    active_timer_owner_ids,
                ))
            })?;
            candidates = recovery_agent_ids.len();
            dispatch = Some(self.inner.startup_dispatch.begin()?);
            if let Some(progress) = self.startup_progress() {
                progress.note_recovery_candidates(candidates as u64);
            }
            // #4713: obligated-agent recovery runs with bounded concurrency, a
            // per-agent bootstrap wait timeout, and local quarantine isolation.
            // The first hard failure stops admitting new candidates and
            // propagates after the bounded in-flight set drains.
            let (tally, deferred_bootstrap_recovery, first_failure) = self
                .recover_startup_candidates_bounded(
                    recovery_agent_ids,
                    observation.clone(),
                    queue_recovery_candidate_ids,
                    active_task_owner_ids,
                    active_timer_owner_ids,
                )
                .await;
            completed = tally.completed;
            skipped = tally.skipped;
            quarantined = tally.quarantined;
            if let Some(error) = first_failure {
                failed = tally.failed;
                return Err(error);
            }
            self.finish_startup_recovery_report();
            self.start_task_stop_supervisor();
            if !deferred_bootstrap_recovery.is_empty() {
                self.spawn_deferred_bootstrap_recovery(
                    deferred_bootstrap_recovery,
                    observation.clone(),
                );
            }
            Ok(recovered_queue_agent_ids)
        }
        .await;
        tracing::info!(
            startup_id = %observation.startup_id,
            candidates,
            completed,
            skipped,
            quarantined,
            failed,
            pending = candidates - completed - skipped - quarantined - failed,
            outcome = if result.is_ok() { "ok" } else { "error" },
            "startup agent recovery summary"
        );
        phase.finish(&result);
        Ok((
            result?,
            dispatch.expect("startup activation installs dispatch gate"),
        ))
    }

    /// Install the shared startup progress tracker used by the listen-first
    /// serve path (#4713). Startup recovery publishes candidate counters
    /// through it while `/health` and `daemon status` read snapshots.
    pub fn install_startup_progress_tracker(
        &self,
        tracker: crate::daemon::RuntimeStartupProgressTracker,
    ) {
        *self
            .inner
            .startup_progress
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(tracker);
    }

    fn startup_progress(&self) -> Option<crate::daemon::RuntimeStartupProgressTracker> {
        self.inner
            .startup_progress
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Startup recovery skip inspection shared by the bounded recovery
    /// tasks (#4713).
    fn inspect_startup_candidate_skip(
        &self,
        agent_id: &str,
        active_task_owner_ids: &std::collections::BTreeSet<String>,
        queue_recovery_candidate_ids: &std::collections::BTreeSet<String>,
        active_timer_owner_ids: &std::collections::BTreeSet<String>,
    ) -> Result<Option<&'static str>> {
        if self
            .runtime_db()
            .agent_identities()
            .latest(agent_id)?
            .is_none_or(|identity| {
                identity.incarnation == 0 || identity.status != AgentRegistryStatus::Active
            })
        {
            return Ok(Some("identity_inactive_or_missing"));
        }
        let state = self
            .agent_storage_read_only(agent_id)?
            .read_agent()?
            .unwrap_or_else(|| AgentState::new(agent_id));
        if state.status == AgentStatus::Stopped
            && !active_task_owner_ids.contains(agent_id)
            && !queue_recovery_candidate_ids.contains(agent_id)
            && !active_timer_owner_ids.contains(agent_id)
        {
            return Ok(Some("stopped_without_task_queue_or_timer"));
        }
        Ok(None)
    }

    /// Drive obligated-agent startup recovery with bounded concurrency, a
    /// per-agent bootstrap wait timeout, and local quarantine isolation
    /// (#4713). The first hard failure stops admitting new candidates while
    /// the bounded in-flight set drains; in-flight activations are never
    /// torn down mid-way.
    async fn recover_startup_candidates_bounded(
        &self,
        recovery_agent_ids: std::collections::BTreeSet<String>,
        observation: crate::startup::StartupObservation,
        queue_recovery_candidate_ids: std::collections::BTreeSet<String>,
        active_task_owner_ids: std::collections::BTreeSet<String>,
        active_timer_owner_ids: std::collections::BTreeSet<String>,
    ) -> (StartupRecoveryTally, Vec<String>, Option<anyhow::Error>) {
        let permits = Arc::new(tokio::sync::Semaphore::new(STARTUP_RECOVERY_CONCURRENCY));
        let stop_admitting = Arc::new(std::sync::atomic::AtomicBool::new(false));
        // Held in write mode while post-commit quarantine fencing completes so
        // the startup coordinator admits no further candidates until fencing
        // finishes (#5593). Healthy candidates acquire only a brief read lock.
        let fencing_admission_gate = Arc::new(tokio::sync::RwLock::new(()));
        let mut join_set: tokio::task::JoinSet<Result<StartupCandidateTaskOutcome>> =
            tokio::task::JoinSet::new();
        for agent_id in recovery_agent_ids {
            let host = self.clone();
            let observation = observation.clone();
            let agent_observation = observation.for_agent(&agent_id, None);
            let queue_recovery_candidate_ids = queue_recovery_candidate_ids.clone();
            let active_task_owner_ids = active_task_owner_ids.clone();
            let active_timer_owner_ids = active_timer_owner_ids.clone();
            let permits = permits.clone();
            let stop_admitting = stop_admitting.clone();
            let fencing_admission_gate = fencing_admission_gate.clone();
            join_set.spawn(
                async move {
                    let _permit = permits
                        .acquire_owned()
                        .await
                        .expect("startup recovery semaphore is never closed");
                    {
                        let _admit_guard = fencing_admission_gate.read().await;
                        if stop_admitting.load(std::sync::atomic::Ordering::SeqCst) {
                            return Ok(StartupCandidateTaskOutcome::Cancelled);
                        }
                    }
                    let skip_reason =
                        agent_observation.observe_sync("candidate_inspection", || {
                            host.inspect_startup_candidate_skip(
                                &agent_id,
                                &active_task_owner_ids,
                                &queue_recovery_candidate_ids,
                                &active_timer_owner_ids,
                            )
                        })?;
                    if let Some(skip_reason) = skip_reason {
                        tracing::info!(
                            startup_id = %observation.startup_id,
                            agent_id,
                            skip_reason,
                            "startup recovery candidate skipped"
                        );
                        return Ok(StartupCandidateTaskOutcome::Recovered(
                            StartupCandidateOutcome::Skipped,
                        ));
                    }
                    // Onboarding completion is delivered over the serve listener,
                    // which is already bound by the listen-first startup order.
                    // A cold bootstrap home may never finish onboarding, though,
                    // so deferring keeps the recovery window bounded instead of
                    // waiting for a provider that onboarding has not published.
                    if host.bootstrap_mode_active() && agent_id != host.config().default_agent_id {
                        tracing::info!(
                            startup_id = %observation.startup_id,
                            agent_id,
                            outcome = "deferred",
                            reason = "bootstrap_provider_not_ready",
                            "startup recovery candidate deferred until onboarding completes"
                        );
                        return Ok(StartupCandidateTaskOutcome::Deferred(agent_id));
                    }
                    {
                        let _admit_guard = fencing_admission_gate.read().await;
                        if stop_admitting.load(std::sync::atomic::Ordering::SeqCst) {
                            return Ok(StartupCandidateTaskOutcome::Cancelled);
                        }
                    }
                    host.recover_startup_candidate_runtime(
                        &agent_id,
                        &observation,
                        &agent_observation,
                        Some(&fencing_admission_gate),
                        Some(&stop_admitting),
                    )
                    .await
                    .map(StartupCandidateTaskOutcome::Recovered)
                }
                .with_current_subscriber(),
            );
        }
        let mut tally = StartupRecoveryTally::default();
        let mut deferred_bootstrap_recovery = Vec::new();
        let mut first_failure: Option<anyhow::Error> = None;
        while let Some(joined) = join_set.join_next().await {
            let outcome = match joined {
                Ok(result) => result,
                Err(join_error) => Err(anyhow::Error::new(join_error)),
            };
            match outcome {
                Ok(StartupCandidateTaskOutcome::Recovered(StartupCandidateOutcome::Completed)) => {
                    tally.completed += 1;
                    if let Some(progress) = self.startup_progress() {
                        progress.note_recovery_completed();
                    }
                }
                Ok(StartupCandidateTaskOutcome::Recovered(StartupCandidateOutcome::Skipped)) => {
                    tally.skipped += 1;
                    if let Some(progress) = self.startup_progress() {
                        progress.note_recovery_skipped();
                    }
                }
                Ok(StartupCandidateTaskOutcome::Recovered(
                    StartupCandidateOutcome::Quarantined,
                )) => {
                    tally.quarantined += 1;
                    if let Some(progress) = self.startup_progress() {
                        progress.note_recovery_quarantined();
                    }
                }
                Ok(StartupCandidateTaskOutcome::Deferred(agent_id)) => {
                    tally.skipped += 1;
                    deferred_bootstrap_recovery.push(agent_id);
                    if let Some(progress) = self.startup_progress() {
                        progress.note_recovery_skipped();
                    }
                }
                Ok(StartupCandidateTaskOutcome::Cancelled) => {}
                Err(error) => {
                    // Stop admitting new candidates, but drain the bounded
                    // in-flight set so no activation is torn down mid-way.
                    // The first hard failure propagates to the caller.
                    stop_admitting.store(true, std::sync::atomic::Ordering::SeqCst);
                    tally.failed += 1;
                    if let Some(progress) = self.startup_progress() {
                        progress.note_recovery_failed();
                    }
                    if first_failure.is_none() {
                        first_failure = Some(error);
                    }
                }
            }
        }
        (tally, deferred_bootstrap_recovery, first_failure)
    }

    /// Durable startup reconciliation, observed through the caller's
    /// `durable_reconcile` scope. Subphases bracket the existing transaction and
    /// loop boundaries; they never reorder, retry, or widen recovery work.
    pub(super) async fn durable_reconcile_scope(
        &self,
        admission: &AcceptedStartupRecovery,
        observation: &crate::startup::StartupObservation,
        scope: crate::startup::StartupPhase,
    ) -> Result<(
        startup_dispatch_memory::ObservedStartupRecoveryReport,
        crate::startup::StartupPhaseSummary,
    )> {
        // The recovery chain is much deeper than this call site; keep the
        // aggregate future heap-allocated so polling cannot exhaust the
        // caller's stack frame.
        let reconciliation = Box::pin(async {
            let control_phase = scope.child("control_obligations");
            let obligations = self
                .reconcile_control_obligations_at_startup_inner(Some(admission))
                .await;
            if let Ok(observed) = &obligations {
                control_phase.counters().add_candidates(*observed as u64);
            }
            control_phase.finish(&obligations);
            obligations?;
            let recovery_report = self
                .recover_startup_dispatch_memory_inner(admission, Some(&scope))
                .await?;
            let stale_waits = self
                .reconcile_stale_waits_at_startup_inner(Some(admission), Some(&scope))
                .await?;
            // Any Result Queue ACK is visible to the original activation predicates
            // below. Stop history alone never supplies an activation request.
            let task_stop_phase = scope.child("task_stop_sweep");
            let swept = self.sweep_pending_task_stops_at_startup().await;
            task_stop_phase.finish(&swept);
            swept?;
            tracing::info!(
                startup_id = %observation.startup_id,
                queue_entries_changed = recovery_report.queue_entries_changed,
                interrupted_turns = recovery_report.interrupted_turns,
                superseded_turns = recovery_report.superseded_turns,
                orphaned_claim_turns = recovery_report.orphaned_claim_turns,
                daemon_restart_turns = recovery_report.daemon_restart_turns,
                interrupted_execution_attempts = recovery_report.interrupted_execution_attempts,
                work_item_source_revisions_reconciled = recovery_report.work_item_source_revisions_reconciled,
                invariant_violations = recovery_report.invariant_violations.len(),
                stale_waits_cancelled = stale_waits,
                "startup durable reconciliation completed"
            );
            if !recovery_report.invariant_violations.is_empty() {
                tracing::warn!(
                    startup_id = %observation.startup_id,
                    invariant_violations = recovery_report.invariant_violations.len(),
                    "startup durable reconciliation finished with residual invariant violations; inspect prior warnings"
                );
            }
            Ok(recovery_report)
        })
        .await;
        let summary = scope.finish_with_summary(&reconciliation);
        Ok((reconciliation?, summary))
    }

    /// Activate one startup recovery candidate and await its bootstrap.
    ///
    /// `Completed` means the candidate finished bootstrap; `Skipped` means it
    /// was deferred or isolated without bootstrap completion; `Quarantined`
    /// means it is locally quarantined for this boot window (certified local
    /// failure, or a bootstrap wait that exceeded the per-agent budget while
    /// its runtime keeps booting in the background). Only global failures are
    /// returned as `Err`.
    async fn recover_startup_candidate_runtime(
        &self,
        agent_id: &str,
        observation: &crate::startup::StartupObservation,
        agent_observation: &crate::startup::StartupObservation,
        fencing_gate: Option<&Arc<tokio::sync::RwLock<()>>>,
        stop_admitting: Option<&Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<StartupCandidateOutcome> {
        let runtime = match agent_observation
            .observe(
                "activation",
                self.activate_agent_observed(
                    agent_id,
                    RuntimeActivationReason::StartupRecovery,
                    Some(observation.clone()),
                ),
            )
            .await
        {
            Ok(runtime) => runtime,
            Err(error) if error.downcast_ref::<AgentQuarantined>().is_some() => {
                return Ok(StartupCandidateOutcome::Quarantined)
            }
            Err(error) => return Err(error),
        };
        let incarnation = runtime.instance_incarnation();
        // Bootstrap mode has no usable provider, and only the serve listener
        // can publish one. The default agent's activation is exempt from the
        // readiness gate above, but its bootstrap gate still cannot settle
        // before onboarding completes. Hand that gate to
        // `prepare_default_runtime_for_serve` instead of blocking recovery.
        if self.bootstrap_mode_active() {
            tracing::info!(
                startup_id = %observation.startup_id,
                agent_id,
                outcome = "deferred",
                reason = "bootstrap_provider_not_ready",
                "startup recovery candidate deferred until onboarding completes"
            );
            return Ok(StartupCandidateOutcome::Skipped);
        }
        // #4713 / #5593: bound ONLY the bootstrap wait itself so one hung
        // agent cannot hold the startup recovery window hostage, while never
        // cancelling post-commit quarantine fencing mid-way. On timeout, a
        // host-owned observer still finishes post-commit isolation/fencing if
        // the background bootstrap subsequently reports a post-commit claim.
        let timeout = STARTUP_RECOVERY_AGENT_TIMEOUT;
        // A short deadline in one fixture must not affect other hosts.
        #[cfg(test)]
        let timeout = self
            .inner
            .startup_recovery_agent_timeout_override
            .lock()
            .unwrap()
            .unwrap_or(timeout);
        let outcome = agent_observation
            .observe("bootstrap_wait", async {
                match tokio::time::timeout(timeout, runtime.wait_for_bootstrap()).await {
                    Ok(bootstrap_result) => {
                        self.settle_bootstrap_result_isolating_local_failure(
                            &runtime,
                            agent_id,
                            incarnation,
                            bootstrap_result,
                            fencing_gate,
                            stop_admitting,
                        )
                        .await
                    }
                    Err(_elapsed) => {
                        tracing::warn!(
                            startup_id = %observation.startup_id,
                            agent_id,
                            incarnation,
                            timeout_secs = timeout.as_secs(),
                            "startup recovery candidate bootstrap wait timed out; quarantined for this boot window"
                        );
                        let failure = self
                            .quarantine_startup_recovery_timeout(agent_id, incarnation)
                            .await;
                        self.spawn_post_timeout_bootstrap_observer(
                            runtime.clone(),
                            agent_id.to_owned(),
                            incarnation,
                            fencing_gate.cloned(),
                            stop_admitting.cloned(),
                        );
                        Err(anyhow::Error::new(failure))
                    }
                }
            })
            .await;
        match outcome {
            Ok(()) => Ok(StartupCandidateOutcome::Completed),
            Err(error) if error.downcast_ref::<AgentQuarantined>().is_some() => {
                Ok(StartupCandidateOutcome::Quarantined)
            }
            Err(error) => Err(error),
        }
    }

    /// Resume recovery candidates that were deferred because the host was
    /// still waiting for browser onboarding.
    ///
    /// Onboarding completion arrives over the serve listener, which the
    /// listen-first startup order binds before recovery. A cold bootstrap
    /// home may never finish onboarding, though, so deferring keeps the
    /// recovery window bounded without dropping the recovered runtime state.
    fn spawn_deferred_bootstrap_recovery(
        &self,
        agent_ids: Vec<String>,
        observation: crate::startup::StartupObservation,
    ) {
        let host = self.clone();
        tokio::spawn(
            async move {
                if let Err(error) = host.wait_for_bootstrap_ready().await {
                    tracing::debug!(
                        error = %error,
                        "deferred startup recovery stopped before onboarding completed"
                    );
                    return;
                }
                let fencing_gate = Arc::new(tokio::sync::RwLock::new(()));
                let stop_admitting = Arc::new(std::sync::atomic::AtomicBool::new(false));
                for agent_id in agent_ids {
                    {
                        let _admit_guard = fencing_gate.read().await;
                        if stop_admitting.load(std::sync::atomic::Ordering::SeqCst) {
                            break;
                        }
                    }
                    let agent_observation = observation.for_agent(&agent_id, None);
                    match host
                        .recover_startup_candidate_runtime(
                            &agent_id,
                            &observation,
                            &agent_observation,
                            Some(&fencing_gate),
                            Some(&stop_admitting),
                        )
                        .await
                    {
                        Ok(StartupCandidateOutcome::Completed) => tracing::info!(
                            agent_id,
                            outcome = "recovered",
                            "deferred startup recovery candidate completed"
                        ),
                        Ok(StartupCandidateOutcome::Skipped) => tracing::info!(
                            agent_id,
                            outcome = "skipped",
                            "deferred startup recovery candidate was skipped or deferred"
                        ),
                        Ok(StartupCandidateOutcome::Quarantined) => tracing::info!(
                            agent_id,
                            outcome = "isolated",
                            "deferred startup recovery candidate was quarantined"
                        ),
                        Err(error) => {
                            let descriptor = crate::runtime_error::describe_runtime_error(&error);
                            tracing::error!(
                                agent_id,
                                domain = ?descriptor.domain,
                                code = %descriptor.code,
                                retryable = descriptor.retryable,
                                disposition = "hard_failure",
                                "deferred startup recovery candidate hit a hard failure; stopping admission and draining"
                            );
                            let _ = host.shutdown().await;
                            break;
                        }
                    }
                }
            }
            .with_current_subscriber(),
        );
    }

    #[cfg(test)]
    pub(super) async fn reconcile_control_obligations_at_startup(&self) -> Result<usize> {
        self.reconcile_control_obligations_at_startup_inner(None)
            .await
    }

    async fn reconcile_control_obligations_at_startup_inner(
        &self,
        admission: Option<&AcceptedStartupRecovery>,
    ) -> Result<usize> {
        loop {
            let scopes = self.runtime_db().pending_control_obligation_scopes()?;
            if scopes.is_empty() {
                return Ok(0);
            }
            // These may be retired original incarnations. Only their exact
            // obligation rows change; no successor posture is installed.
            let reservations = self
                .reserve_startup_phase_scopes(&scopes, admission)
                .await?;
            let handoff = self.inner.bootstrap_handoff_lock.lock().await;
            let registry = self.inner.runtimes.read().await;
            anyhow::ensure!(
                !registry.ever_activated
                    && (registry.phase == HostRuntimePhase::Open
                        || (registry.phase == HostRuntimePhase::Closing
                            && admission.is_some_and(|admission| admission.permits_closing(self))))
                    && registry.agents.is_empty()
                    && registry.constructing.is_empty()
                    && registry.temporary_runtimes.is_empty()
                    && registry.unloading_mutations.is_empty(),
                "Control startup recovery requires a never-activated Host"
            );
            drop(registry);
            if self.runtime_db().pending_control_obligation_scopes()? != scopes {
                drop(handoff);
                drop(reservations);
                continue;
            }
            let mut lease = self
                .inner
                .runtime_db_maintenance_lock
                .lock()
                .expect("maintenance lease poisoned");
            if lease.is_none() {
                *lease = Some(crate::runtime_db::RuntimeDbLock::try_lock(
                    self.config().runtime_db_maintenance_lock_path(),
                )?);
            }
            let proof =
                crate::runtime::control_reconcile::ControlStartupProof::for_pre_activation_host(
                    self.runtime_db(),
                    lease.as_ref().expect("startup lease installed"),
                    &self.config().runtime_db_maintenance_lock_path(),
                    &handoff,
                )?;
            let mut observed = 0;
            for (agent_id, incarnation) in &scopes {
                observed += crate::runtime::control_reconcile::reconcile_control_scope_at_startup(
                    self.runtime_db(),
                    agent_id,
                    *incarnation,
                    &proof,
                    Utc::now(),
                )?
                .len();
            }
            return Ok(observed);
        }
    }

    fn startup_mutation_scopes(&self) -> Result<Vec<(String, u64)>> {
        // Discovery is not authority: only canonical positive identities can
        // authorize recovery. Scheduling still checks global State/Wait coverage.
        let mut scopes = Vec::new();
        let db = self.runtime_db();
        for agent_id in db.agent_states().startup_recovery_agent_ids()? {
            if let Some(identity) = db.agent_identities().latest(&agent_id)? {
                if identity.incarnation > 0 {
                    scopes.push((agent_id, identity.incarnation));
                }
            }
        }
        Ok(scopes)
    }

    #[cfg(test)]
    pub(super) async fn reserve_startup_mutations(
        &self,
    ) -> Result<(Vec<MutationReservation>, tokio::sync::MutexGuard<'_, ()>)> {
        self.reserve_startup_mutations_inner(None).await
    }

    pub(super) async fn reserve_startup_mutations_inner(
        &self,
        admission: Option<&AcceptedStartupRecovery>,
    ) -> Result<(Vec<MutationReservation>, tokio::sync::MutexGuard<'_, ()>)> {
        loop {
            {
                let registry = self.inner.runtimes.read().await;
                anyhow::ensure!(
                    !registry.ever_activated
                        && (registry.phase == HostRuntimePhase::Open
                            || (registry.phase == HostRuntimePhase::Closing
                                && admission
                                    .is_some_and(|admission| admission.permits_closing(self))))
                        && registry.agents.is_empty()
                        && registry.constructing.is_empty()
                        && registry.unloading_mutations.is_empty()
                        && registry.temporary_runtimes.is_empty(),
                    "startup recovery requires no loaded, temporary, or draining runtimes before activation"
                );
            }
            let scopes = self.startup_mutation_scopes()?;
            // Never wait for an owner while holding the activation handoff.
            let reservations = self
                .reserve_startup_phase_scopes(&scopes, admission)
                .await?;
            let handoff = self.inner.bootstrap_handoff_lock.lock().await;
            let registry = self.inner.runtimes.read().await;
            anyhow::ensure!(
                !registry.ever_activated
                    && (registry.phase == HostRuntimePhase::Open
                        || (registry.phase == HostRuntimePhase::Closing
                            && admission.is_some_and(|admission| admission.permits_closing(self))))
                    && registry.agents.is_empty()
                    && registry.constructing.is_empty()
                    && registry.unloading_mutations.is_empty()
                    && registry.temporary_runtimes.is_empty(),
                "startup recovery requires no loaded, temporary, or draining runtimes before activation"
            );
            drop(registry);
            if self.startup_mutation_scopes()? != scopes {
                drop(handoff);
                drop(reservations);
                continue;
            }
            return Ok((reservations, handoff));
        }
    }

    #[cfg(test)]
    pub(super) async fn reconcile_stale_waits_at_startup(&self) -> Result<usize> {
        self.reconcile_stale_waits_at_startup_inner(None, None)
            .await
    }

    async fn reconcile_stale_waits_at_startup_inner(
        &self,
        admission: Option<&AcceptedStartupRecovery>,
        scope: Option<&crate::startup::StartupPhase>,
    ) -> Result<usize> {
        let scan_span = scope.map(|s| s.child("stale_wait_scan"));
        let (mut reservations, handoff) = self.reserve_startup_mutations_inner(admission).await?;
        // Exact identities/State return from the guarded original transaction;
        // do not decode a second full State before its material preflight.
        let mut facts = reservations
            .iter()
            .map(|_| IdentityMutationFacts {
                identity: None,
                state: None,
            })
            .collect::<Vec<_>>();
        let agent_ids = reservations
            .iter()
            .map(|reservation| reservation.agent_id().to_string())
            .collect::<Vec<_>>();
        let input_scopes = self
            .runtime_db()
            .startup_input_recovery_scopes(&agent_ids)?;
        let limits = self.inner.input_evidence_budget.limits();
        let work_request = crate::runtime_db::work_snapshot::WorkDomainLoadRequest {
            capture: crate::runtime::resident_work::WorkCaptureRequest {
                nonopen_limit: 0,
                ..crate::runtime::resident_work::WorkCaptureRequest::current()
            },
            record_limit: usize::try_from(limits.record_limit)
                .context("startup Work record budget overflow")?,
            byte_limit: usize::try_from(
                limits
                    .history_per_agent_bytes
                    .checked_add(limits.pending_per_agent_bytes)
                    .context("startup Work maintenance budget overflow")?,
            )
            .context("startup Work byte budget overflow")?,
        };
        let scheduling_request =
            crate::runtime_db::scheduling_snapshot::SchedulingDomainLoadRequest {
                capture: crate::runtime::resident_scheduling::SchedulingCaptureRequest::current(),
                record_limit: work_request.record_limit,
                byte_limit: work_request.byte_limit,
            };
        let accounting = reservations
            .iter()
            .map(
                |reservation| crate::runtime::resident_input_evidence::InputEvidenceScope {
                    agent_id: reservation.agent_id().to_owned(),
                    identity_incarnation: reservation.identity_incarnation(),
                },
            )
            .collect::<Vec<_>>();
        if let Some(span) = scan_span {
            span.counters().add_candidates(agent_ids.len() as u64);
            span.counters().add_rows_scanned(input_scopes.len() as u64);
            span.finish(&Ok::<(), anyhow::Error>(()));
        }
        let commit_span = scope.map(|s| s.child("stale_wait_commit"));
        let mut scheduling_ack = None;
        let mut handoff = Some(handoff);
        let mut acknowledged = None;
        let committed = self
            .commit_external_metadata(&mut reservations, ids::audit_event_id(), || {
                let result = {
                    let mut lease=self.inner.runtime_db_maintenance_lock.lock()
                        .expect("maintenance lease poisoned");
                    if lease.is_none() {
                        *lease=Some(crate::runtime_db::RuntimeDbLock::try_lock(
                            self.config().runtime_db_maintenance_lock_path())?);
                    }
                    let proof=crate::runtime_db::input_evidence_snapshot::legacy_recovery::ExclusiveStartupInputRecovery::for_pre_activation_host(
                        self.runtime_db(),lease.as_ref().expect("startup lease installed"),
                        &self.config().runtime_db_maintenance_lock_path(),
                        handoff.as_ref().expect("startup handoff held"))?;
                    self.runtime_db().agent_states().reconcile_stale_waits_at_startup_with_scheduling(
                        &input_scopes,&proof,&work_request,&scheduling_request,&accounting,&self.inner.input_evidence_budget,None)
                };
                // The transaction returns its exact states; no fallible ACK readback.
                drop(handoff.take());
                let (cancelled, states,ack) = result?;
                for (agent_id,facts) in agent_ids.iter().zip(&mut facts) {
                    facts.identity=ack.identities.get(agent_id).cloned().expect("startup Scheduling exact identity ACK invariant");
                }
                // Save actual material through Known installation/publication.
                scheduling_ack=Some(ack);
                for (agent_id, facts) in agent_ids.iter().zip(&mut facts) {
                    facts.state = states.get(agent_id).cloned().map(Arc::new);
                }
                acknowledged = Some(cancelled);
                Ok(((), facts))
            })
            .await;
        if let Err(error) = committed {
            if acknowledged.is_none() {
                return Err(error);
            }
            self.reconcile_external_mutations(&mut reservations)
                .await
                .with_context(|| {
                    format!("startup wait cleanup ACK is pending publication: {error:#}")
                })?;
        }
        drop(scheduling_ack);
        let cancelled = acknowledged.expect("startup wait cleanup ACK must retain its count");
        if let Some(span) = commit_span {
            span.counters().record_write_transaction(span.elapsed_ms());
            span.counters().add_rows_decoded(cancelled as u64);
            span.finish(&Ok::<(), anyhow::Error>(()));
        }
        Ok(cancelled)
    }

    /// Agents holding in-flight obligations that authorize startup recovery
    /// or a startup bootstrap sweep kick (#4713): queue entries, active
    /// tasks, active timers, and wait-condition rechecks. Dormant agents
    /// without obligations stay cold until their first request or event.
    pub(super) fn startup_recovery_obligation_agent_ids(
        &self,
    ) -> Result<std::collections::BTreeSet<String>> {
        let mut obligated = std::collections::BTreeSet::new();
        obligated.extend(
            self.runtime_db()
                .queue_entries()
                .recovery_candidate_agent_ids()?,
        );
        obligated.extend(self.runtime_db().tasks().active_owner_agent_ids()?);
        obligated.extend(self.runtime_db().timers().active_owner_agent_ids()?);
        obligated.extend(
            self.runtime_db()
                .wait_conditions()
                .recheck_owner_agent_ids()?,
        );
        Ok(obligated)
    }
}
