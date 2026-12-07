use std::{collections::BTreeMap, time::Duration};

use anyhow::{Context, Result};
use holon_client::wire::{
    RuntimeActivityQuarantineDetailCode, RuntimeActivityQuarantineReason,
    RuntimeActivityQuarantineStage, RuntimeActivityQuarantinedAgent,
};
use holon_daemon::quarantine::{QuarantineDetailCode, MAX_ENTRIES};
use tokio::time::Instant;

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

    pub(super) async fn persist(&self, host: &RuntimeHost) {
        let Some(observation) = &self.boot else {
            return;
        };
        let run_dir = host.config().run_dir();
        let boot = QuarantineBoot::new(
            &observation.startup_id,
            observation.started_at(),
            self.entries.values().map(|(_, entry)| entry),
        );
        if !matches!(
            tokio::task::spawn_blocking(move || persist_quarantine_boot(&run_dir, boot)).await,
            Ok(Ok(()))
        ) {
            tracing::warn!(startup_id = %observation.startup_id, "could not persist agent quarantine report");
        }
    }
}

impl RuntimeHost {
    /// Retry this incarnation's production constructor quarantine through
    /// normal activation. No durable evidence is repaired or bypassed.
    pub async fn retry_constructor_quarantine(
        &self,
        agent_id: &str,
    ) -> std::result::Result<u64, super::PublicAgentError> {
        let identity = self.active_agent_identity(agent_id)?;
        let incarnation = identity.incarnation;
        if !matches!(
            self.inner
                .runtimes
                .read()
                .await
                .quarantines
                .entry(agent_id, incarnation),
            Some((QuarantineStage::StorageConstructor, reason))
                if reason.requires_explicit_retry()
        ) {
            return Err(super::PublicAgentError::Runtime(
                crate::runtime_error::RuntimeError::policy(
                    "agent_not_constructor_quarantined",
                    "this agent incarnation has no constructor quarantine requiring an explicit retry",
                )
                .into(),
            ));
        }
        let host = self.clone();
        let agent_id = agent_id.to_owned();
        self.run_owned_external_mutation(async move {
            let runtime = host
                .activate_agent_observed_for_incarnation(
                    &agent_id,
                    RuntimeActivationReason::OperatorQuarantineRetry,
                    None,
                    Some(incarnation),
                )
                .await?;
            host.await_bootstrap_isolating_local_failure(&runtime, &agent_id, incarnation)
                .await?;
            Ok(incarnation)
        })
        .await
        .map_err(Self::public_activation_error)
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
        tokio::spawn(async move {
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
                    tracing::error!(
                        startup_id = %observation.startup_id,
                        error = %error,
                        "default agent activation failed after bootstrap serve bind"
                    );
                    // A certified local failure already persisted its
                    // quarantine entry inside `await_bootstrap_isolating_local_failure`;
                    // republish so the diagnostic report reflects this boot.
                    host.publish_quarantine_report().await;
                }
            }
        });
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
                if failure.reason == QuarantineReason::BootstrapStateInconsistent {
                    tracing::warn!(
                        startup_id = %observation.startup_id,
                        %agent_id,
                        warning_code = ?crate::startup_validation::WarningCode::NoActiveDefaultAgent,
                        "configured default agent is unavailable due to constructor quarantine"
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
            Err(error) if error.downcast_ref::<AgentQuarantined>().is_some() => Ok(()),
            Err(error) => Err(error),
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
        match runtime.wait_for_bootstrap().await {
            Ok(()) => {
                let mut registry = self.inner.runtimes.write().await;
                if matches!(
                    registry.quarantines.entry(agent_id, incarnation),
                    Some((QuarantineStage::StorageConstructor, reason))
                        if reason.requires_explicit_retry()
                ) {
                    let entry = registry
                        .agents
                        .get_mut(agent_id)
                        .filter(|entry| entry.runtime.same_instance(runtime))
                        .ok_or_else(|| anyhow::anyhow!("quarantine retry runtime was replaced"))?;
                    entry.quarantine_retry_pending = false;
                }
                if registry
                    .quarantines
                    .clear_after_bootstrap(agent_id, incarnation)
                {
                    registry.quarantines.persist(self).await;
                }
                Ok(())
            }
            Err(error) => {
                let Some(claim) = error.downcast_ref::<crate::runtime::AgentStartupQuarantine>()
                else {
                    return Err(error);
                };
                if claim.agent_id != agent_id || claim.incarnation != incarnation {
                    return Err(error);
                }
                let failure = {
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
                    registry.quarantines.persist(self).await;
                    failure
                };
                tracing::warn!(
                    agent_id,
                    incarnation,
                    "isolated agent during startup recovery"
                );
                Err(failure.into())
            }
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
        let failure = {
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
            registry.quarantines.persist(self).await;
            failure
        };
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
