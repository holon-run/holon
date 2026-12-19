use std::{collections::BTreeMap, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use holon_client::wire::{
    RuntimeActivityQuarantineDetailCode, RuntimeActivityQuarantineReason,
    RuntimeActivityQuarantineStage, RuntimeActivityQuarantinedAgent,
};
use holon_daemon::quarantine::{QuarantineDetailCode, MAX_ENTRIES};
use tokio::time::Instant;
use tracing::instrument::WithSubscriber;

use crate::{
    daemon::{
        persist_quarantine_boot, QuarantineBoot, QuarantineEntry, QuarantineReason, QuarantineStage,
    },
    startup::StartupObservation,
};

use super::{RuntimeActivationReason, RuntimeHost};

const COOLDOWN: Duration = Duration::from_secs(15);

#[derive(Debug, thiserror::Error)]
#[error("agent {agent_id} is quarantined this boot: {stage:?} / {reason:?}")]
pub struct AgentQuarantined {
    pub agent_id: String,
    pub incarnation: u64,
    pub stage: QuarantineStage,
    pub reason: QuarantineReason,
}

#[derive(Default)]
pub(super) struct AgentQuarantines {
    entries: BTreeMap<String, (Instant, QuarantineEntry)>,
    boot: Option<StartupObservation>,
}

impl AgentQuarantines {
    pub(super) fn blocks_activation(
        &self,
        agent_id: &str,
        incarnation: u64,
        reason: RuntimeActivationReason,
        now: Instant,
    ) -> bool {
        self.entries.get(agent_id).is_some_and(|(retry_at, entry)| {
            entry.incarnation == incarnation
                && if entry.reason.requires_explicit_retry() {
                    reason != RuntimeActivationReason::OperatorQuarantineRetry
                } else {
                    now < *retry_at
                        || !matches!(
                            reason,
                            RuntimeActivationReason::OperatorControl
                                | RuntimeActivationReason::ExternalIngress
                        )
                }
        })
    }

    pub(super) fn contains(&self, agent_id: &str, incarnation: u64) -> bool {
        self.entries
            .get(agent_id)
            .is_some_and(|(_, entry)| entry.incarnation == incarnation)
    }

    pub(super) fn entry_any_incarnation(
        &self,
        agent_id: &str,
    ) -> Option<(u64, QuarantineStage, QuarantineReason)> {
        self.entries
            .get(agent_id)
            .map(|(_, entry)| (entry.incarnation, entry.stage, entry.reason))
    }

    pub(super) fn snapshot_raw_entry(&self, agent_id: &str) -> Option<(Instant, QuarantineEntry)> {
        self.entries.get(agent_id).cloned()
    }

    pub(super) fn restore_raw_entry(
        &mut self,
        agent_id: &str,
        previous: Option<(Instant, QuarantineEntry)>,
        incarnation: u64,
        generation: u64,
    ) {
        if self.entries.get(agent_id).is_some_and(|(_, entry)| {
            entry.incarnation == incarnation && entry.generation == generation
        }) {
            match previous {
                Some(prev) => {
                    self.entries.insert(agent_id.to_owned(), prev);
                }
                None => {
                    self.entries.remove(agent_id);
                }
            }
        }
    }

    /// Number of agents held in quarantine for this boot. An entry survives
    /// its retry cooldown until the agent is installed or bootstrap succeeds,
    /// so this counts agents still quarantined, not just active backoffs.
    pub(super) fn count(&self) -> usize {
        self.entries.len()
    }

    /// Live per-boot quarantined agents for the authenticated control
    /// status (#4976): one snapshot read, sorted by agent_id, bounded by
    /// the persisted report's entry cap, with the omitted remainder
    /// reported alongside. Diagnostic metadata only; never an admission
    /// input.
    pub(super) fn activity_wire_snapshot(&self) -> (Vec<RuntimeActivityQuarantinedAgent>, usize) {
        let total = self.entries.len();
        let agents: Vec<RuntimeActivityQuarantinedAgent> = self
            .entries
            .values()
            .take(MAX_ENTRIES)
            .map(|(_, entry)| RuntimeActivityQuarantinedAgent {
                agent_id: entry.agent_id.clone(),
                stage: match entry.stage {
                    QuarantineStage::StorageConstructor => {
                        RuntimeActivityQuarantineStage::StorageConstructor
                    }
                    QuarantineStage::StartupRecovery => {
                        RuntimeActivityQuarantineStage::StartupRecovery
                    }
                },
                reason: match entry.reason {
                    QuarantineReason::ProjectionChanged => {
                        RuntimeActivityQuarantineReason::ProjectionChanged
                    }
                    QuarantineReason::DispatchMemoryMissingStart => {
                        RuntimeActivityQuarantineReason::DispatchMemoryMissingStart
                    }
                    QuarantineReason::CurrentProviderRecoveryEvidenceUnproven => {
                        RuntimeActivityQuarantineReason::CurrentProviderRecoveryEvidenceUnproven
                    }
                    QuarantineReason::StartupRecoveryTimeout => {
                        RuntimeActivityQuarantineReason::StartupRecoveryTimeout
                    }
                    QuarantineReason::BootstrapStateInconsistent => {
                        RuntimeActivityQuarantineReason::BootstrapStateInconsistent
                    }
                    QuarantineReason::CommittedPublicationRequiresPreparation => {
                        RuntimeActivityQuarantineReason::CommittedPublicationRequiresPreparation
                    }
                },
                detail_code: entry.detail_code.map(|code| match code {
                    QuarantineDetailCode::InputEvidenceReferenceMissing => {
                        RuntimeActivityQuarantineDetailCode::InputEvidenceReferenceMissing
                    }
                }),
            })
            .collect();
        let included = agents.len();
        (agents, total - included)
    }

    /// Stage/reason of the live entry for this incarnation, if any. This is
    /// diagnostic metadata; admission decisions stay in `blocks_activation`.
    pub(super) fn entry(
        &self,
        agent_id: &str,
        incarnation: u64,
    ) -> Option<(QuarantineStage, QuarantineReason)> {
        self.entries
            .get(agent_id)
            .filter(|(_, entry)| entry.incarnation == incarnation)
            .map(|(_, entry)| (entry.stage, entry.reason))
    }

    pub(super) fn record(
        &mut self,
        agent_id: &str,
        incarnation: u64,
        generation: u64,
        stage: QuarantineStage,
        reason: QuarantineReason,
        detail_code: Option<QuarantineDetailCode>,
        now: Instant,
    ) -> AgentQuarantined {
        self.entries.insert(
            agent_id.to_owned(),
            (
                now + COOLDOWN,
                QuarantineEntry {
                    agent_id: agent_id.to_owned(),
                    incarnation,
                    generation,
                    stage,
                    reason,
                    detail_code,
                    failed_at: chrono::Utc::now(),
                },
            ),
        );
        AgentQuarantined {
            agent_id: agent_id.to_owned(),
            incarnation,
            stage,
            reason,
        }
    }

    /// Constructor isolation is consumed by a successful install. Startup
    /// recovery isolation survives installation until bootstrap succeeds.
    pub(super) fn clear_on_install(&mut self, agent_id: &str) -> bool {
        if self.entries.get(agent_id).is_some_and(|(_, entry)| {
            entry.stage == QuarantineStage::StorageConstructor
                && !entry.reason.requires_explicit_retry()
        }) {
            self.entries.remove(agent_id).is_some()
        } else {
            false
        }
    }

    pub(super) fn clear_after_bootstrap(&mut self, agent_id: &str, incarnation: u64) -> bool {
        if self.entries.get(agent_id).is_some_and(|(_, entry)| {
            entry.incarnation == incarnation
                && (entry.stage == QuarantineStage::StartupRecovery
                    || entry.reason.requires_explicit_retry())
        }) {
            self.entries.remove(agent_id).is_some()
        } else {
            false
        }
    }

    pub(super) fn snapshot_boot(&self) -> Option<(String, QuarantineBoot)> {
        let observation = self.boot.as_ref()?;
        Some((
            observation.startup_id.clone(),
            QuarantineBoot::new(
                &observation.startup_id,
                observation.started_at(),
                self.entries.values().map(|(_, entry)| entry),
            ),
        ))
    }

    pub(super) async fn persist(&self, host: &RuntimeHost) {
        persist_quarantine_snapshot(host, self.snapshot_boot()).await;
    }
}

async fn persist_quarantine_snapshot(
    host: &RuntimeHost,
    snapshot: Option<(String, QuarantineBoot)>,
) {
    let Some((startup_id, boot)) = snapshot else {
        return;
    };
    let run_dir = host.config().run_dir();
    if !matches!(
        tokio::task::spawn_blocking(move || persist_quarantine_boot(&run_dir, boot)).await,
        Ok(Ok(()))
    ) {
        tracing::warn!(startup_id = %startup_id, "could not persist agent quarantine report");
    }
}

impl RuntimeHost {
    /// Retry this incarnation's explicit-retry quarantine (constructor or
    /// post-commit startup recovery) through normal activation. No durable
    /// evidence is repaired or bypassed.
    pub async fn retry_constructor_quarantine(
        &self,
        agent_id: &str,
    ) -> std::result::Result<u64, super::PublicAgentError> {
        self.retry_quarantine_for_incarnation(agent_id, None).await
    }

    /// Retry one quarantined incarnation explicitly, rejecting any incarnation
    /// mismatch before activation or bootstrap runs (#5593).
    pub async fn retry_quarantine_for_incarnation(
        &self,
        agent_id: &str,
        expected_incarnation: Option<u64>,
    ) -> std::result::Result<u64, super::PublicAgentError> {
        let identity = self.active_agent_identity(agent_id)?;
        let incarnation = identity.incarnation;
        if expected_incarnation.is_some_and(|expected| expected != incarnation) {
            return Err(super::PublicAgentError::Runtime(
                crate::runtime_error::RuntimeError::policy(
                    "agent_incarnation_mismatch",
                    "quarantine retry target incarnation does not match active identity",
                )
                .into(),
            ));
        }
        let quarantine_entry = self
            .inner
            .runtimes
            .read()
            .await
            .quarantines
            .entry_any_incarnation(agent_id);
        match quarantine_entry {
            Some((entry_incarnation, _, _)) if entry_incarnation != incarnation => {
                return Err(super::PublicAgentError::Runtime(
                    crate::runtime_error::RuntimeError::policy(
                        "agent_incarnation_mismatch",
                        "quarantined incarnation does not match active identity",
                    )
                    .into(),
                ));
            }
            Some((
                _,
                QuarantineStage::StorageConstructor | QuarantineStage::StartupRecovery,
                reason,
            )) if reason.requires_explicit_retry() => {}
            _ => {
                return Err(super::PublicAgentError::Runtime(
                    crate::runtime_error::RuntimeError::policy(
                        "agent_not_constructor_quarantined",
                        "this agent incarnation has no quarantine requiring an explicit retry",
                    )
                    .into(),
                ));
            }
        }
        let host = self.clone();
        let owned_agent_id = agent_id.to_owned();
        let outcome = self
            .run_owned_external_mutation(async move {
                let runtime = host
                    .activate_agent_observed_for_incarnation(
                        &owned_agent_id,
                        RuntimeActivationReason::OperatorQuarantineRetry,
                        None,
                        Some(incarnation),
                    )
                    .await?;
                host.await_bootstrap_isolating_local_failure(
                    &runtime,
                    &owned_agent_id,
                    incarnation,
                )
                .await?;
                Ok(incarnation)
            })
            .await;
        match outcome {
            Ok(incarnation) => Ok(incarnation),
            Err(error) => {
                // Plan B #4: an unsafe / un-isolatable post-commit failure
                // (shared storage, cross-scope ACK, identity/binding mismatch,
                // unknown commit, or fencing failure) during explicit retry
                // must stop host admission, drain in-flight runtimes, and
                // propagate the hard error rather than leaving the host open.
                let is_post_commit_hard_failure = error.chain().any(|source| {
                    source
                        .downcast_ref::<crate::runtime::state_mutation::committed_publication::CommittedPublicationRequiresPreparation>()
                        .is_some()
                });
                if is_post_commit_hard_failure {
                    tracing::error!(
                        agent_id,
                        incarnation,
                        disposition = "hard_failure",
                        "explicit quarantine retry hit an un-isolatable post-commit hard failure; closing host admission and draining"
                    );
                    if let Err(shutdown_error) = self.shutdown().await {
                        let descriptor =
                            crate::runtime_error::describe_runtime_error(&shutdown_error);
                        tracing::error!(
                            agent_id,
                            incarnation,
                            domain = ?descriptor.domain,
                            code = %descriptor.code,
                            retryable = descriptor.retryable,
                            "host drain after explicit quarantine retry hard failure reported an error"
                        );
                    }
                }
                Err(Self::public_activation_error(error))
            }
        }
    }

    /// Track the diagnostic boot; persisted reports are never admission input.
    pub async fn begin_quarantine_report(&self, observation: &StartupObservation) {
        let mut registry = self.inner.runtimes.write().await;
        registry
            .quarantines
            .boot
            .get_or_insert_with(|| observation.clone());
    }

    pub async fn publish_quarantine_report(&self) {
        let registry = self.inner.runtimes.write().await;
        registry.quarantines.persist(self).await;
    }

    /// Bind the primary serve listener (#4713 listen-first).
    ///
    /// Binding runs immediately after storage preparation and before startup
    /// recovery, so `/health` and `daemon status` answer with structured
    /// `Starting` information during the recovery window instead of refusing
    /// connections. Default-agent preparation moved after the bind; see
    /// [`RuntimeHost::prepare_default_runtime_for_serve_observed`].
    pub async fn bind_primary_listener_for_serve(
        &self,
        observation: &StartupObservation,
        http_addr: &str,
    ) -> Result<tokio::net::TcpListener> {
        observation
            .observe("bind", async {
                tokio::net::TcpListener::bind(http_addr)
                    .await
                    .with_context(|| format!("failed to bind {http_addr}"))
            })
            .await
    }

    /// Default-agent activation and bootstrap-gate wait, run after the serve
    /// listener is already bound (#4713). Real activation failures still fail
    /// serve startup, now after the bind instead of before it; certified
    /// local failures isolate the default agent into quarantine and startup
    /// continues.
    pub async fn prepare_default_runtime_for_serve_observed(
        &self,
        observation: &StartupObservation,
    ) -> Result<()> {
        observation
            .observe("default_activation", async {
                if self.configured_default_agent_id()?.is_some() {
                    self.prepare_default_runtime_for_serve(observation).await?;
                }
                Ok(())
            })
            .await
    }

    /// Defer one default agent's bootstrap-gate wait past serve bind.
    ///
    /// Bootstrap mode has no usable provider, and HTTP onboarding over the
    /// serve listener is the only publication path, so the gate cannot settle
    /// before bind. Activation and construction already succeeded before this
    /// is called, so real activation failures still abort bind; only the
    /// gate's outcome is reported after serve is reachable.
    fn spawn_deferred_bootstrap_gate(
        &self,
        observation: &StartupObservation,
        runtime: crate::runtime::RuntimeHandle,
        agent_id: String,
    ) {
        let host = self.clone();
        let observation = observation.clone();
        tokio::spawn(
            async move {
                let incarnation = runtime.instance_incarnation();
                match host
                    .await_bootstrap_isolating_local_failure(&runtime, &agent_id, incarnation)
                    .await
                {
                    Ok(()) => tracing::info!(
                        startup_id = %observation.startup_id,
                        "default agent activation settled after bootstrap serve bind"
                    ),
                    Err(error)
                        if error
                            .downcast_ref::<super::RuntimeAdmissionClosed>()
                            .is_some() =>
                    {
                        tracing::debug!(
                            startup_id = %observation.startup_id,
                            "default agent activation stopped during shutdown"
                        );
                    }
                    Err(error) => {
                        if let Some(failure) = error.downcast_ref::<AgentQuarantined>() {
                            if matches!(
                                failure.reason,
                                QuarantineReason::BootstrapStateInconsistent
                                    | QuarantineReason::CommittedPublicationRequiresPreparation
                            ) {
                                tracing::warn!(
                                    startup_id = %observation.startup_id,
                                    %agent_id,
                                    incarnation = failure.incarnation,
                                    stage = ?failure.stage,
                                    reason = ?failure.reason,
                                    warning_code = ?crate::startup_validation::WarningCode::NoActiveDefaultAgent,
                                    "configured default agent is unavailable due to quarantine after bootstrap serve bind"
                                );
                            }
                            host.publish_quarantine_report().await;
                            return;
                        }
                        let descriptor = crate::runtime_error::describe_runtime_error(&error);
                        tracing::error!(
                            startup_id = %observation.startup_id,
                            %agent_id,
                            domain = ?descriptor.domain,
                            code = %descriptor.code,
                            retryable = descriptor.retryable,
                            disposition = "hard_failure",
                            "default agent activation failed with un-isolated hard error after bootstrap serve bind; closing host admission and draining"
                        );
                        host.publish_quarantine_report().await;
                        let _ = host.shutdown().await;
                    }
                }
            }
            .with_current_subscriber(),
        );
    }

    async fn prepare_default_runtime_for_serve(
        &self,
        observation: &StartupObservation,
    ) -> Result<()> {
        let Some(agent_id) = self.configured_default_agent_id()? else {
            return Ok(());
        };
        let runtime = match self
            .default_runtime_observed(Some(observation.clone()))
            .await
        {
            Ok(runtime) => runtime,
            Err(error) => {
                let Some(failure) = error.downcast_ref::<AgentQuarantined>() else {
                    return Err(error);
                };
                if matches!(
                    failure.reason,
                    QuarantineReason::BootstrapStateInconsistent
                        | QuarantineReason::CommittedPublicationRequiresPreparation
                ) {
                    tracing::warn!(
                        startup_id = %observation.startup_id,
                        %agent_id,
                        incarnation = failure.incarnation,
                        stage = ?failure.stage,
                        reason = ?failure.reason,
                        warning_code = ?crate::startup_validation::WarningCode::NoActiveDefaultAgent,
                        "configured default agent is unavailable due to quarantine"
                    );
                }
                return Ok(());
            }
        };
        // Bootstrap mode has no usable provider; the serve listener is the
        // only onboarding path that can publish one, and the bootstrap gate
        // cannot settle before bind. Defer only the gate so construction and
        // admission failures above still abort bind.
        if self.bootstrap_mode_active() {
            self.spawn_deferred_bootstrap_gate(observation, runtime, agent_id);
            return Ok(());
        }
        // Only a certified local startup-recovery failure isolates the default
        // agent; every other late bootstrap failure still aborts binding.
        match self
            .await_bootstrap_isolating_local_failure(
                &runtime,
                &agent_id,
                runtime.instance_incarnation(),
            )
            .await
        {
            Ok(()) => Ok(()),
            Err(error) => {
                if let Some(failure) = error.downcast_ref::<AgentQuarantined>() {
                    if failure.reason == QuarantineReason::CommittedPublicationRequiresPreparation {
                        tracing::warn!(
                            startup_id = %observation.startup_id,
                            %agent_id,
                            incarnation = failure.incarnation,
                            stage = ?failure.stage,
                            reason = ?failure.reason,
                            warning_code = ?crate::startup_validation::WarningCode::NoActiveDefaultAgent,
                            "configured default agent is unavailable due to post-commit startup quarantine"
                        );
                    }
                    return Ok(());
                }
                Err(error)
            }
        }
    }

    /// Await one activation target's bootstrap. A certified local startup
    /// failure is recorded as an agent quarantine and returned as
    /// `AgentQuarantined`; every other error is returned unchanged so global or
    /// ambiguous failures still abort daemon startup.
    pub(crate) async fn await_bootstrap_isolating_local_failure(
        &self,
        runtime: &crate::runtime::RuntimeHandle,
        agent_id: &str,
        incarnation: u64,
    ) -> Result<()> {
        let bootstrap_result = runtime.wait_for_bootstrap().await;
        self.settle_bootstrap_result_isolating_local_failure(
            runtime,
            agent_id,
            incarnation,
            bootstrap_result,
            None,
            None,
        )
        .await
    }

    /// Settle an already-completed bootstrap result outside any wait timeout so
    /// post-commit quarantine fencing cannot be cancelled mid-way (#5593).
    pub(super) async fn settle_bootstrap_result_isolating_local_failure(
        &self,
        runtime: &crate::runtime::RuntimeHandle,
        agent_id: &str,
        incarnation: u64,
        bootstrap_result: Result<()>,
        fencing_gate: Option<&Arc<tokio::sync::RwLock<()>>>,
        stop_admitting: Option<&Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<()> {
        match bootstrap_result {
            Ok(()) => {
                let snapshot = {
                    let mut registry = self.inner.runtimes.write().await;
                    if matches!(
                        registry.quarantines.entry(agent_id, incarnation),
                        Some((_, reason)) if reason.requires_explicit_retry()
                    ) {
                        let entry = registry
                            .agents
                            .get_mut(agent_id)
                            .filter(|entry| entry.runtime.same_instance(runtime))
                            .ok_or_else(|| {
                                anyhow::anyhow!("quarantine retry runtime was replaced")
                            })?;
                        entry.quarantine_retry_pending = false;
                    }
                    registry
                        .quarantines
                        .clear_after_bootstrap(agent_id, incarnation)
                        .then(|| registry.quarantines.snapshot_boot())
                        .flatten()
                };
                persist_quarantine_snapshot(self, snapshot).await;
                Ok(())
            }
            Err(error) => {
                let Some(claim) = error
                    .downcast_ref::<crate::runtime::AgentStartupQuarantine>()
                    .cloned()
                else {
                    return Err(error);
                };
                if claim.agent_id != agent_id
                    || claim.incarnation != incarnation
                    || runtime.instance_incarnation() != incarnation
                {
                    return Err(error);
                }
                match claim.kind {
                    crate::runtime::AgentStartupQuarantineKind::PreCommitMissingStart => {
                        let (failure, snapshot) = {
                            let mut registry = self.inner.runtimes.write().await;
                            let generation = registry.next_generation.saturating_sub(1);
                            let failure = registry.quarantines.record(
                                agent_id,
                                incarnation,
                                generation,
                                QuarantineStage::StartupRecovery,
                                QuarantineReason::DispatchMemoryMissingStart,
                                None,
                                tokio::time::Instant::now(),
                            );
                            let snapshot = registry.quarantines.snapshot_boot();
                            (failure, snapshot)
                        };
                        persist_quarantine_snapshot(self, snapshot).await;
                        tracing::warn!(
                            agent_id,
                            incarnation,
                            quarantine_reason = "dispatch_memory_missing_start",
                            commit_certainty = "definitely_not_committed",
                            "isolated agent during startup recovery"
                        );
                        Err(failure.into())
                    }
                    crate::runtime::AgentStartupQuarantineKind::PostCommitPublicationRequiresPreparation(
                        summary,
                    ) => {
                        self.isolate_post_commit_startup_quarantine(
                            runtime,
                            agent_id,
                            incarnation,
                            summary,
                            fencing_gate,
                            stop_admitting,
                        )
                        .await
                    }
                }
            }
        }
    }

    /// Observe a startup recovery candidate whose bootstrap wait timed out
    /// (#5593). If the background bootstrap subsequently reports a certified
    /// local quarantine claim (pre-commit or post-commit), upgrade the timeout
    /// entry and complete full incarnation fencing in a host-owned task; if it
    /// reports ANY un-isolated hard failure, stop host admission and drain so
    /// the host never fails open on a stuck timeout entry.
    pub(super) fn spawn_post_timeout_bootstrap_observer(
        &self,
        runtime: crate::runtime::RuntimeHandle,
        agent_id: String,
        incarnation: u64,
        fencing_gate: Option<Arc<tokio::sync::RwLock<()>>>,
        stop_admitting: Option<Arc<std::sync::atomic::AtomicBool>>,
    ) {
        let host = self.clone();
        tokio::spawn(
            async move {
                let bootstrap_result = runtime.wait_for_bootstrap().await;
                match bootstrap_result {
                    Ok(()) => {
                        let snapshot = {
                            let mut registry = host.inner.runtimes.write().await;
                            (matches!(
                                registry.quarantines.entry(&agent_id, incarnation),
                                Some((
                                    QuarantineStage::StartupRecovery,
                                    QuarantineReason::StartupRecoveryTimeout
                                ))
                            ) && registry
                                .quarantines
                                .clear_after_bootstrap(&agent_id, incarnation))
                            .then(|| registry.quarantines.snapshot_boot())
                            .flatten()
                        };
                        persist_quarantine_snapshot(&host, snapshot).await;
                    }
                    Err(error) => {
                        let settled = host
                            .settle_bootstrap_result_isolating_local_failure(
                                &runtime,
                                &agent_id,
                                incarnation,
                                Err(error),
                                fencing_gate.as_ref(),
                                stop_admitting.as_ref(),
                            )
                            .await;
                        if let Err(hard_error) = settled {
                            if hard_error.downcast_ref::<AgentQuarantined>().is_some() {
                                return;
                            }
                            if hard_error
                                .downcast_ref::<super::RuntimeAdmissionClosed>()
                                .is_some()
                            {
                                tracing::debug!(
                                    agent_id = %agent_id,
                                    incarnation,
                                    "timed-out startup bootstrap observer stopped during shutdown"
                                );
                                return;
                            }
                            if let Some(stop) = stop_admitting.as_ref() {
                                stop.store(true, std::sync::atomic::Ordering::SeqCst);
                            }
                            let descriptor =
                                crate::runtime_error::describe_runtime_error(&hard_error);
                            tracing::error!(
                                agent_id = %agent_id,
                                incarnation,
                                domain = ?descriptor.domain,
                                code = %descriptor.code,
                                retryable = descriptor.retryable,
                                disposition = "hard_failure",
                                "timed-out startup bootstrap later hit an un-isolated hard failure; closing host admission and draining"
                            );
                            let _ = host.shutdown().await;
                        }
                    }
                }
            }
            .with_current_subscriber(),
        );
    }

    /// Fence the failed incarnation completely (old owner, runtime loop,
    /// background tasks, timers, scheduling, wakes, and delivery) before
    /// returning `Err(AgentQuarantined)` to the startup coordinator (#5593).
    ///
    /// Runs the fencing drain (including holding `fencing_gate` write access
    /// and flipping `stop_admitting` on failure) in a host-owned task so
    /// external cancellation cannot release the admission fence early or leave
    /// fencing half-completed.
    ///
    /// If fencing cannot prove complete retirement and owner isolation, any
    /// pre-existing quarantine entry is preserved (or an optimistic entry is
    /// removed when none existed), and a hard failure is propagated (#4713).
    async fn isolate_post_commit_startup_quarantine(
        &self,
        runtime: &crate::runtime::RuntimeHandle,
        agent_id: &str,
        incarnation: u64,
        summary: crate::runtime::state_mutation::committed_publication::CommittedPublicationSanitizedSummary,
        fencing_gate: Option<&Arc<tokio::sync::RwLock<()>>>,
        stop_admitting: Option<&Arc<std::sync::atomic::AtomicBool>>,
    ) -> Result<()> {
        let host = self.clone();
        let runtime = runtime.clone();
        let agent_id_owned = agent_id.to_owned();
        let fencing_gate = fencing_gate.cloned();
        let stop_admitting = stop_admitting.cloned();
        // Run fencing in a host-owned task so dropping the caller future
        // cannot release the fencing write lock early or interrupt registry
        // cleanup, task join, or owner fencing.
        let result = tokio::spawn(
            async move {
                let _fencing_admission_guard = match fencing_gate {
                    Some(gate) => Some(gate.write_owned().await),
                    None => None,
                };
                let agent_id = agent_id_owned.as_str();
                let owner_epoch = runtime.instance_owner_epoch();
                let (previous_entry, failure, generation, removed_entry, draining_exit) = {
                    let mut registry = host.inner.runtimes.write().await;
                    let previous_entry = registry.quarantines.snapshot_raw_entry(agent_id);
                    let removed_entry = if registry
                        .agents
                        .get(agent_id)
                        .is_some_and(|entry| entry.runtime.same_instance(&runtime))
                    {
                        let entry = registry.agents.remove(agent_id).expect("checked entry");
                        entry.runtime.close_execution_admission();
                        registry
                            .unloading_mutations
                            .insert(entry.generation, entry.runtime.clone());
                        registry.unloading_exits.insert(
                            entry.generation,
                            (entry.task.abort_handle(), entry.phase.clone()),
                        );
                        Some(entry)
                    } else {
                        None
                    };
                    let draining_exit = if removed_entry.is_none() {
                        registry
                            .unloading_mutations
                            .iter()
                            .find_map(|(generation, unloading)| {
                                unloading.same_instance(&runtime).then(|| {
                                    registry.unloading_exits.get(generation).map(
                                        |(abort, phase)| {
                                            (*generation, abort.clone(), phase.clone())
                                        },
                                    )
                                })?
                            })
                    } else {
                        None
                    };
                    let generation = removed_entry
                        .as_ref()
                        .map(|entry| entry.generation)
                        .or_else(|| draining_exit.as_ref().map(|(gen, _, _)| *gen))
                        .unwrap_or_else(|| registry.next_generation.saturating_sub(1));
                    let failure = registry.quarantines.record(
                        agent_id,
                        incarnation,
                        generation,
                        QuarantineStage::StartupRecovery,
                        QuarantineReason::CommittedPublicationRequiresPreparation,
                        None,
                        tokio::time::Instant::now(),
                    );
                    (
                        previous_entry,
                        failure,
                        generation,
                        removed_entry,
                        draining_exit,
                    )
                };

                let mut resources_joined = false;
                let fencing_result: Result<()> = async {
                    runtime
                        .retire_instance_locally("startup_post_commit_quarantine")
                        .await;

                    if let Some(mut entry) = removed_entry {
                        let original_monitor = entry.task.abort_handle();
                        if tokio::time::timeout(Duration::from_secs(2), &mut entry.task)
                            .await
                            .is_err()
                        {
                            entry.task.abort();
                            let _ = entry.task.await;
                        }
                        host.acknowledge_registered_loop_exit(&entry.runtime, &original_monitor)
                            .await?;
                        let exit_proof = entry
                            .runtime
                            .join_retiring_resources_with_process_exit()
                            .await?;
                        anyhow::ensure!(
                            exit_proof.is_some(),
                            "failed to prove retiring runtime producers exited before quarantine"
                        );
                        resources_joined = true;
                    } else if let Some((_, abort, mut phase)) = draining_exit {
                        if *phase.borrow_and_update() != super::AgentRuntimePhase::Terminated {
                            let wait = async {
                                while *phase.borrow_and_update()
                                    != super::AgentRuntimePhase::Terminated
                                {
                                    if phase.changed().await.is_err() {
                                        break;
                                    }
                                }
                            };
                            if tokio::time::timeout(Duration::from_secs(2), wait)
                                .await
                                .is_err()
                            {
                                abort.abort();
                                while *phase.borrow_and_update()
                                    != super::AgentRuntimePhase::Terminated
                                {
                                    if phase.changed().await.is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                        host.acknowledge_registered_loop_exit(&runtime, &abort)
                            .await?;
                        let exit_proof =
                            runtime.join_retiring_resources_with_process_exit().await?;
                        anyhow::ensure!(
                            exit_proof.is_some(),
                            "failed to prove draining runtime producers exited before quarantine"
                        );
                        resources_joined = true;
                    } else {
                        anyhow::bail!(
                            "post-commit quarantine target instance is missing from registry"
                        );
                    }

                    #[cfg(any(test, feature = "http-test-support"))]
                    if let Some(injected) = host
                        .inner
                        .post_commit_quarantine_fencing_faults
                        .lock()
                        .unwrap()
                        .get(agent_id)
                        .cloned()
                    {
                        anyhow::bail!(
                            "injected post-commit quarantine fencing failure: {injected}"
                        );
                    }

                    host.inner
                        .mutation_owners
                        .fence_owner(agent_id, incarnation, owner_epoch)
                        .await?;
                    Ok(())
                }
                .await;

                match fencing_result {
                    Ok(()) => {
                        let snapshot = {
                            let mut registry = host.inner.runtimes.write().await;
                            if registry.phase == super::HostRuntimePhase::Open {
                                registry.unloading_mutations.remove(&generation);
                                registry.unloading_exits.remove(&generation);
                            }
                            registry.quarantines.snapshot_boot()
                        };
                        persist_quarantine_snapshot(&host, snapshot).await;
                        let domains = summary.domains_csv();
                        tracing::warn!(
                            agent_id,
                            incarnation,
                            generation,
                            quarantine_reason = "committed_publication_requires_preparation",
                            commit_certainty = summary.commit_certainty.as_str(),
                            phase = summary.phase.as_str(),
                            domains = %domains,
                            rebuild_attempts = summary.rebuild_attempts,
                            rebuild_outcome = summary.rebuild_outcome.as_str(),
                            reason_chain = ?summary.reason_chain,
                            "isolated agent into post-commit startup quarantine after fencing incarnation"
                        );
                        Err(failure.into())
                    }
                    Err(_) => {
                        if let Some(stop) = stop_admitting.as_ref() {
                            stop.store(true, std::sync::atomic::Ordering::SeqCst);
                        }
                        let snapshot = {
                            let mut registry = host.inner.runtimes.write().await;
                            registry.quarantines.restore_raw_entry(
                                agent_id,
                                previous_entry,
                                incarnation,
                                generation,
                            );
                            if resources_joined && registry.phase == super::HostRuntimePhase::Open {
                                registry.unloading_mutations.remove(&generation);
                                registry.unloading_exits.remove(&generation);
                            }
                            registry.quarantines.snapshot_boot()
                        };
                        persist_quarantine_snapshot(&host, snapshot).await;
                        let domains = summary.domains_csv();
                        let hard_error = summary.into_fencing_hard_error();
                        tracing::error!(
                            agent_id,
                            incarnation,
                            generation,
                            commit_certainty = hard_error.commit_certainty.as_str(),
                            phase = hard_error.phase.as_str(),
                            domains = %domains,
                            rebuild_attempts = hard_error.rebuild_attempts,
                            rebuild_outcome = hard_error.rebuild_outcome.as_str(),
                            disposition = "hard_failure",
                            hard_error_reason = "fencing_failed",
                            reason_chain = ?hard_error.reason_chain,
                            "post-commit startup quarantine fencing failed; escalating to hard failure"
                        );
                        Err(anyhow::Error::new(hard_error))
                    }
                }
            }
            .with_current_subscriber(),
        )
        .await;
        match result {
            Ok(outcome) => outcome,
            Err(join_error) => Err(anyhow::Error::new(join_error)),
        }
    }

    /// Record a per-agent startup-recovery timeout quarantine (#4713).
    ///
    /// The candidate's bootstrap wait exceeded its budget, so the agent is
    /// isolated from further non-operator activation for the quarantine
    /// cooldown while its runtime keeps booting in the background. The
    /// returned claim lets the caller route the timeout through the same
    /// `AgentQuarantined` handling as certified local failures.
    pub(crate) async fn quarantine_startup_recovery_timeout(
        &self,
        agent_id: &str,
        incarnation: u64,
    ) -> AgentQuarantined {
        let (failure, snapshot) = {
            let mut registry = self.inner.runtimes.write().await;
            let generation = registry.next_generation.saturating_sub(1);
            let failure = registry.quarantines.record(
                agent_id,
                incarnation,
                generation,
                QuarantineStage::StartupRecovery,
                QuarantineReason::StartupRecoveryTimeout,
                None,
                tokio::time::Instant::now(),
            );
            let snapshot = registry.quarantines.snapshot_boot();
            (failure, snapshot)
        };
        persist_quarantine_snapshot(self, snapshot).await;
        tracing::warn!(
            agent_id,
            incarnation,
            "quarantined agent after startup recovery wait timeout"
        );
        failure
    }

    pub(crate) async fn agent_is_quarantined(&self, agent_id: &str, incarnation: u64) -> bool {
        self.inner
            .runtimes
            .read()
            .await
            .quarantines
            .contains(agent_id, incarnation)
    }

    pub(super) async fn cold_lifecycle_hint(
        &self,
        agent_id: &str,
        incarnation: u64,
        status: crate::types::AgentStatus,
    ) -> crate::types::AgentLifecycleHint {
        if self.agent_is_quarantined(agent_id, incarnation).await {
            return crate::types::AgentLifecycleHint {
                accepts_external_messages: false,
                operator_hint: Some(
                    "agent quarantined this boot; see holon daemon quarantine".into(),
                ),
            };
        }
        crate::types::AgentLifecycleHint::from_status(agent_id, status)
    }
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests {
    use super::*;

    #[test]
    fn provider_recovery_constructor_quarantine_requires_explicit_retry_and_bootstrap_success() {
        let mut state = AgentQuarantines::default();
        let now = Instant::now();
        let reason = QuarantineReason::CurrentProviderRecoveryEvidenceUnproven;
        state.record(
            "isolated",
            3,
            5,
            QuarantineStage::StorageConstructor,
            reason,
            None,
            now,
        );
        for activation in [
            RuntimeActivationReason::OperatorControl,
            RuntimeActivationReason::ExternalIngress,
            RuntimeActivationReason::StartupRecovery,
            RuntimeActivationReason::SchedulerDispatch,
            RuntimeActivationReason::Wake,
        ] {
            assert!(state.blocks_activation("isolated", 3, activation, now + COOLDOWN));
        }
        assert!(!state.blocks_activation(
            "isolated",
            3,
            RuntimeActivationReason::OperatorQuarantineRetry,
            now
        ));
        assert!(!state.clear_on_install("isolated"));
        assert!(!state.clear_after_bootstrap("isolated", 2));
        assert!(state.clear_after_bootstrap("isolated", 3));
        assert!(!state.contains("isolated", 3));
    }

    #[test]
    fn bounded_cooldown_fences_incarnations_and_resets_on_failure() {
        let demand = RuntimeActivationReason::OperatorControl;
        let mut state = AgentQuarantines::default();
        let start = Instant::now();
        state.record(
            "operator",
            1,
            4,
            QuarantineStage::StorageConstructor,
            QuarantineReason::ProjectionChanged,
            None,
            start,
        );
        assert!(state.blocks_activation(
            "operator",
            1,
            demand,
            start + Duration::from_millis(14_999)
        ));
        assert!(!state.blocks_activation("operator", 2, demand, start));
        assert!(!state.blocks_activation("operator", 1, demand, start + COOLDOWN));
        for reason in [
            RuntimeActivationReason::StartupRecovery,
            RuntimeActivationReason::AgentLifecycle,
            RuntimeActivationReason::SchedulerDispatch,
            RuntimeActivationReason::Wake,
            RuntimeActivationReason::ChildSupervision,
        ] {
            assert!(state.blocks_activation("operator", 1, reason, start + COOLDOWN));
        }
        assert!(state.contains("operator", 1));
        let retry = start + COOLDOWN;
        state.record(
            "operator",
            1,
            5,
            QuarantineStage::StorageConstructor,
            QuarantineReason::ProjectionChanged,
            None,
            retry,
        );
        assert!(state.blocks_activation("operator", 1, demand, retry));
        assert!(!state.blocks_activation("operator", 1, demand, retry + COOLDOWN));
        assert!(state.clear_on_install("operator"));
        assert!(!state.contains("operator", 1));
    }

    #[test]
    fn startup_recovery_isolation_survives_install_until_bootstrap() {
        let mut state = AgentQuarantines::default();
        let start = Instant::now();
        state.record(
            "recovery",
            7,
            3,
            QuarantineStage::StartupRecovery,
            QuarantineReason::DispatchMemoryMissingStart,
            None,
            start,
        );
        // A retry install must not release admission before bootstrap succeeds.
        assert!(!state.clear_on_install("recovery"));
        assert!(state.contains("recovery", 7));
        // A different incarnation never inherits the old isolation.
        assert!(!state.contains("recovery", 8));
        assert!(!state.clear_after_bootstrap("recovery", 8));
        assert!(state.contains("recovery", 7));
        assert!(state.clear_after_bootstrap("recovery", 7));
        assert!(!state.contains("recovery", 7));
    }

    #[test]
    fn bootstrap_state_inconsistent_shares_explicit_retry_semantics() {
        let mut state = AgentQuarantines::default();
        let now = Instant::now();
        state.record(
            "inconsistent",
            2,
            4,
            QuarantineStage::StorageConstructor,
            QuarantineReason::BootstrapStateInconsistent,
            Some(QuarantineDetailCode::InputEvidenceReferenceMissing),
            now,
        );
        // Like #4962, only an explicit retry may pass; cooldown expiry
        // never releases durable input inconsistency.
        for activation in [
            RuntimeActivationReason::OperatorControl,
            RuntimeActivationReason::ExternalIngress,
            RuntimeActivationReason::StartupRecovery,
            RuntimeActivationReason::SchedulerDispatch,
            RuntimeActivationReason::Wake,
        ] {
            assert!(state.blocks_activation("inconsistent", 2, activation, now + COOLDOWN));
        }
        assert!(!state.blocks_activation(
            "inconsistent",
            2,
            RuntimeActivationReason::OperatorQuarantineRetry,
            now
        ));
        // Install does not clear a durable input inconsistency (#4976).
        assert!(!state.clear_on_install("inconsistent"));
        assert!(state.clear_after_bootstrap("inconsistent", 2));
        assert!(!state.contains("inconsistent", 2));
    }

    #[test]
    fn activity_snapshot_is_sorted_capped_and_explains_omission() {
        let mut state = AgentQuarantines::default();
        let now = Instant::now();
        state.record(
            "agent-b",
            1,
            1,
            QuarantineStage::StorageConstructor,
            QuarantineReason::BootstrapStateInconsistent,
            Some(QuarantineDetailCode::InputEvidenceReferenceMissing),
            now,
        );
        state.record(
            "agent-a",
            1,
            2,
            QuarantineStage::StartupRecovery,
            QuarantineReason::StartupRecoveryTimeout,
            None,
            now,
        );
        let (agents, omitted) = state.activity_wire_snapshot();
        assert_eq!(omitted, 0);
        assert_eq!(
            agents,
            vec![
                RuntimeActivityQuarantinedAgent {
                    agent_id: "agent-a".into(),
                    stage: RuntimeActivityQuarantineStage::StartupRecovery,
                    reason: RuntimeActivityQuarantineReason::StartupRecoveryTimeout,
                    detail_code: None,
                },
                RuntimeActivityQuarantinedAgent {
                    agent_id: "agent-b".into(),
                    stage: RuntimeActivityQuarantineStage::StorageConstructor,
                    reason: RuntimeActivityQuarantineReason::BootstrapStateInconsistent,
                    detail_code: Some(
                        RuntimeActivityQuarantineDetailCode::InputEvidenceReferenceMissing
                    ),
                },
            ]
        );

        // The persisted report's entry cap bounds the live list too, and
        // the omitted remainder keeps the truncation explainable (#4976).
        for index in 0..=MAX_ENTRIES {
            state.record(
                &format!("agent-{index:03}"),
                1,
                index as u64,
                QuarantineStage::StorageConstructor,
                QuarantineReason::ProjectionChanged,
                None,
                now,
            );
        }
        let (capped, omitted) = state.activity_wire_snapshot();
        assert_eq!(capped.len(), MAX_ENTRIES);
        // 35 recorded (agent-a, agent-b, agent-000..=agent-032), 32 shown.
        assert_eq!(omitted, 3);
        assert_eq!(
            capped.last().expect("capped list is full").agent_id,
            format!("agent-{:03}", MAX_ENTRIES - 1)
        );
    }
}
