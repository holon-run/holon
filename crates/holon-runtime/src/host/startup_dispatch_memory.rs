//! Synchronous preactivation phases keep each original SQL responsibility.
use super::*;
use holon_storage::dispatch_memory as checkpoint_storage;
use std::ops::Deref;

use crate::{
    memory::episode_transition::FrozenEpisodeMemoryValues,
    runtime::{
        ended_dispatch::EndedDispatchAuthorization, mutation_witness::MutationWitness,
        resident_input_evidence::InputEvidenceScope, resident_work::WorkCaptureRequest,
    },
    runtime_db::{
        context_inputs::ContextDurableRead,
        control_transition::{find_committed_control_stop_for_run_tx, ControlStoppedRun},
        dispatch_memory::{
            load_dispatch_memory_binding_by_turn_tx, DispatchMemoryBinding, DispatchMemoryIntent,
        },
        input_evidence_snapshot::legacy_recovery::ExclusiveStartupInputRecovery,
        input_mutation_receipts::{
            with_fresh_input_mutation_resolution, InputMutationResolution,
            InputMutationScopeOutcome, OriginalInputMutationAttempt,
        },
        startup_ended_memory::{StartupEndedDispatchAuthorization, StartupEndedMemorySession},
        transitions::{
            AgentPostureTransitionCommand, AgentStateMutation, InputMutationExecution,
            PostCommitEffects, PreparedInputTransition, StartupRuntimeRecoveryReport,
            TurnTerminalTransitionCommand,
        },
        work_snapshot::WorkDomainLoadRequest,
    },
    types::{TurnRecord, TurnTerminalKind},
};
use rusqlite::{params, OptionalExtension};

/// Only metadata survives a later-phase error. It cannot retain a resident root,
/// physical lease, startup capability or body.
#[derive(Default)]
pub(super) struct RetainedStartupRecoveryReport {
    report: StartupRuntimeRecoveryReport,
    phases: BTreeMap<String, StartupPhaseAttempt>,
}
struct StartupPhaseAttempt {
    witness: MutationWitness,
    notifications: Option<StartupPhaseNotifications>,
}
#[derive(serde::Serialize, PartialEq)]
struct StartupPhaseNotifications {
    scope: InputEvidenceScope,
    audit_events: Vec<crate::runtime_db::transitions::AuditEventAck>,
    notify_memory_index: bool,
    notify_scheduler: bool,
}
impl StartupPhaseNotifications {
    fn from_outcome(outcome: InputMutationScopeOutcome) -> Self {
        Self {
            scope: outcome.scope,
            audit_events: outcome.audit_events,
            notify_memory_index: outcome.notify_memory_index,
            notify_scheduler: outcome.notify_scheduler,
        }
    }
    fn from_effects(scope: InputEvidenceScope, effects: &mut PostCommitEffects) -> Self {
        Self {
            scope,
            audit_events: std::mem::take(&mut effects.audit_events),
            notify_memory_index: effects.notify_memory_index,
            notify_scheduler: effects.notify_scheduler,
        }
    }
}
pub(super) struct ObservedStartupRecoveryReport {
    report: StartupRuntimeRecoveryReport,
}
impl Deref for ObservedStartupRecoveryReport {
    type Target = StartupRuntimeRecoveryReport;
    fn deref(&self) -> &Self::Target {
        &self.report
    }
}
impl RetainedStartupRecoveryReport {
    fn merge(&mut self, incoming: StartupRuntimeRecoveryReport) -> Result<()> {
        // The caller invokes this in the ACK span before any later phase. Keep
        // targets even if reporting/observation fails after canonical commit.
        self.report
            .recovered_queue_agent_ids
            .extend(incoming.recovered_queue_agent_ids);
        self.report
            .recovered_execution_agent_ids
            .extend(incoming.recovered_execution_agent_ids);
        self.report.recovered_queue_agent_ids.sort();
        self.report.recovered_queue_agent_ids.dedup();
        self.report.recovered_execution_agent_ids.sort();
        self.report.recovered_execution_agent_ids.dedup();
        macro_rules! add {
            ($field:ident) => {
                self.report.$field = self
                    .report
                    .$field
                    .checked_add(incoming.$field)
                    .context("startup recovery report counter overflow")?;
            };
        }
        add!(queue_entries_changed);
        add!(interrupted_turns);
        add!(superseded_turns);
        add!(orphaned_claim_turns);
        add!(daemon_restart_turns);
        add!(interrupted_execution_attempts);
        add!(interrupted_attempts_finalized);
        add!(historical_admissions_settled);
        add!(work_item_source_revisions_reconciled);
        self.report
            .resolved_wait_recovery
            .extend(incoming.resolved_wait_recovery);
        self.report
            .invariant_violations
            .extend(incoming.invariant_violations);
        self.report.invariant_violations.sort();
        self.report.invariant_violations.dedup();
        Ok(())
    }
    fn snapshot(&self) -> ObservedStartupRecoveryReport {
        ObservedStartupRecoveryReport {
            report: self.report.clone(),
        }
    }
}

#[derive(Debug)]
struct CheckpointAddress {
    scope: InputEvidenceScope,
    turn_id: String,
    source_message_id: String,
    turn_index: u64,
}
struct StartupIdentityFacts {
    facts: Vec<IdentityMutationFacts>,
}
struct SelectedCheckpoint {
    binding: DispatchMemoryBinding,
    identity: Arc<AgentIdentityRecord>,
    state: AgentState,
    turn: TurnRecord,
    authorization: StartupEndedDispatchAuthorization,
}

impl RuntimeHost {
    pub(super) async fn reserve_startup_phase_scopes(
        &self,
        scopes: &[(String, u64)],
        admission: Option<&AcceptedStartupRecovery>,
    ) -> Result<Vec<MutationReservation>> {
        loop {
            let owners = scopes
                .iter()
                .map(|(agent, inc)| self.inner.mutation_owners.current_owner(agent, *inc))
                .collect::<Result<Vec<_>>>()?;
            let mut reservations = match MutationOwner::reserve_all(owners).await {
                Ok(reservations) => reservations,
                Err(MutationOwnerError::Replaced) => continue,
                Err(error) => return Err(error.into()),
            };
            {
                let handoff = self.inner.bootstrap_handoff_lock.lock().await;
                let registry = self.inner.runtimes.read().await;
                anyhow::ensure!(
                    !registry.ever_activated
                        && (registry.phase == HostRuntimePhase::Open
                            || (registry.phase == HostRuntimePhase::Closing
                                && admission.is_some_and(|a| a.permits_closing(self))))
                        && registry.agents.is_empty()
                        && registry.constructing.is_empty()
                        && registry.temporary_runtimes.is_empty()
                        && registry.unloading_mutations.is_empty(),
                    "startup phase recovery requires a never-activated Host"
                );
                drop(registry);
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
                let capability = ExclusiveStartupInputRecovery::for_pre_activation_host(
                    self.runtime_db(),
                    lease.as_ref().expect("startup lease installed"),
                    &self.config().runtime_db_maintenance_lock_path(),
                    &handoff,
                )?;
                self.reconcile_startup_phase_unknowns(&mut reservations, &capability)?;
            }
            // The physical capability is gone before generic reconciliation can
            // suspend. Other unknown families retain their existing resolver.
            self.reconcile_external_mutations(&mut reservations).await?;
            return Ok(reservations);
        }
    }

    fn reconcile_startup_phase_unknowns(
        &self,
        reservations: &mut [MutationReservation],
        capability: &ExclusiveStartupInputRecovery<'_>,
    ) -> Result<()> {
        for index in 0..reservations.len() {
            let Some(recovery) = reservations[index].recovery()? else {
                continue;
            };
            let Some(saved) = recovery.witness.as_ref() else {
                continue;
            };
            let entry = {
                let retained = self
                    .inner
                    .startup_recovery_report
                    .lock()
                    .expect("startup recovery report poisoned");
                retained
                    .phases
                    .get(&recovery.key.operation_id)
                    .map(|phase| phase.witness.clone())
            };
            let Some(witness) = entry else { continue };
            anyhow::ensure!(
                saved.same_attempt(&witness),
                "startup phase registry differs from original attempt"
            );
            let attempt = witness
                .input_attempt()
                .context("startup phase lacks original input attempt")?;
            let descriptor = attempt.prepared();
            anyhow::ensure!(
                descriptor.scopes() == [reservation_scope(&reservations[index])],
                "startup phase descriptor requires another owner group"
            );
            let single = &mut reservations[index..index + 1];
            if recovery.known.is_none() {
                MutationReservation::validate_input_unknown(single, &recovery.key, &witness)?;
                let current = with_fresh_input_mutation_resolution(
                    self.runtime_db(),
                    attempt,
                    |tx, resolution| {
                        let InputMutationResolution::Present(receipt) = resolution else {
                            return Ok(None);
                        };
                        anyhow::ensure!(
                            receipt.prepared == *descriptor,
                            "startup phase receipt differs from original descriptor"
                        );
                        let (agent,status,payload):(String,String,String)=tx.query_row("SELECT agent_id,status,payload_json FROM agent_identities WHERE agent_id=?1",[single[0].agent_id()],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
                        let identity: AgentIdentityRecord = serde_json::from_str(&payload)?;
                        anyhow::ensure!(
                            agent == single[0].agent_id()
                                && identity.agent_id == agent
                                && identity.incarnation == single[0].identity_incarnation()
                                && matches!(
                                    identity.status,
                                    AgentRegistryStatus::Active | AgentRegistryStatus::Deleting
                                )
                                && serde_json::to_value(&identity.status)?.as_str()
                                    == Some(status.as_str()),
                            "startup phase identity changed"
                        );
                        if !witness.input_storage_replayed() {
                            anyhow::ensure!(
                                receipt.outcome.scopes.len() == 1,
                                "startup phase receipt has another owner group"
                            );
                            self.record_startup_notifications(
                                &witness,
                                StartupPhaseNotifications::from_outcome(
                                    receipt
                                        .outcome
                                        .scopes
                                        .into_iter()
                                        .next()
                                        .expect("validated single scope"),
                                ),
                            )?;
                        }
                        Ok(Some(vec![KnownCommit::Metadata(Arc::new(
                            IdentityMutationFacts {
                                identity: Some(Arc::new(identity)),
                                state: None,
                            },
                        ))]))
                    },
                )?;
                MutationReservation::validate_input_unknown(single, &recovery.key, &witness)?;
                MutationReservation::resolve_startup_input_unknown(
                    single,
                    &recovery.key,
                    &witness,
                    current,
                    capability,
                    self.runtime_db(),
                )?;
            }
            let known = MutationReservation::validate_group_known(single)?;
            if known.iter().any(Option::is_some) {
                anyhow::ensure!(known.iter().flatten().all(|facts|matches!(facts,KnownCommit::Metadata(metadata) if metadata.state.is_none())),"startup phase contains a prepared resident publication");
                MutationReservation::reconcile_all(single, known)?;
            }
            self.publish_startup_phase_notifications(&witness)?;
            self.remove_startup_phase(&witness)?;
        }
        Ok(())
    }

    fn register_startup_phase(
        &self,
        scope: &InputEvidenceScope,
        witness: &MutationWitness,
    ) -> Result<()> {
        let descriptor = witness
            .input_attempt()
            .context("startup phase lacks original input attempt")?
            .prepared();
        anyhow::ensure!(
            descriptor.scopes() == std::slice::from_ref(scope),
            "startup phase metadata differs from its original scope"
        );
        let mut retained = self
            .inner
            .startup_recovery_report
            .lock()
            .expect("startup recovery report poisoned");
        anyhow::ensure!(
            !retained.phases.contains_key(descriptor.command_nonce()),
            "startup phase nonce already registered"
        );
        retained.phases.insert(
            descriptor.command_nonce().into(),
            StartupPhaseAttempt {
                witness: witness.clone(),
                notifications: None,
            },
        );
        Ok(())
    }
    fn record_startup_notifications(
        &self,
        witness: &MutationWitness,
        notifications: StartupPhaseNotifications,
    ) -> Result<()> {
        let descriptor = witness
            .input_attempt()
            .context("startup phase lacks attempt")?
            .prepared();
        anyhow::ensure!(
            !witness.input_storage_replayed()
                && descriptor.scopes() == std::slice::from_ref(&notifications.scope),
            "startup notifications differ from original scope or observed replay"
        );
        let mut retained = self
            .inner
            .startup_recovery_report
            .lock()
            .expect("startup recovery report poisoned");
        let phase = retained
            .phases
            .get_mut(descriptor.command_nonce())
            .context("startup notification phase missing")?;
        anyhow::ensure!(
            phase.witness.same_attempt(witness),
            "startup notification attempt changed"
        );
        if let Some(original) = &phase.notifications {
            anyhow::ensure!(
                *original == notifications,
                "startup original notifications changed"
            );
            return Ok(());
        }
        phase.notifications = Some(notifications);
        Ok(())
    }
    fn publish_startup_phase_notifications(&self, witness: &MutationWitness) -> Result<()> {
        let descriptor = witness
            .input_attempt()
            .context("startup phase lacks attempt")?
            .prepared();
        let notifications = {
            let mut retained = self
                .inner
                .startup_recovery_report
                .lock()
                .expect("startup recovery report poisoned");
            let phase = retained
                .phases
                .get_mut(descriptor.command_nonce())
                .context("startup notification phase missing")?;
            anyhow::ensure!(
                phase.witness.same_attempt(witness),
                "startup notification attempt changed"
            );
            anyhow::ensure!(
                !witness.input_storage_replayed() || phase.notifications.is_none(),
                "observed replay cannot own original startup notifications"
            );
            phase.notifications.take()
        };
        let Some(notifications) = notifications else {
            return Ok(());
        };
        // Publication for the complete original cold group has already finished.
        // Cold schedulers see durable work only when the original activation
        // policy admits them; notification replay never starts a runtime.
        let agent_id = notifications.scope.agent_id;
        let effects = PostCommitEffects {
            audit_events: notifications.audit_events,
            notify_memory_index: notifications.notify_memory_index,
            notify_scheduler: notifications.notify_scheduler,
            ..Default::default()
        };
        match self.agent_storage(&agent_id) {
            Ok(storage) => {
                for warning in storage
                    .publish_transition_events(&effects)
                    .into_iter()
                    .chain(storage.notify_transition_memory_index(&effects))
                {
                    tracing::warn!(agent_id,effect=warning.effect,error=%warning.message,"startup phase committed with post-commit warning");
                }
            }
            Err(error) => {
                tracing::warn!(agent_id,error=%error,"startup phase notification storage unavailable")
            }
        }
        Ok(())
    }
    fn remove_startup_phase(&self, witness: &MutationWitness) -> Result<()> {
        let nonce = witness
            .input_attempt()
            .context("startup phase lacks attempt")?
            .prepared()
            .command_nonce();
        let mut retained = self
            .inner
            .startup_recovery_report
            .lock()
            .expect("startup recovery report poisoned");
        anyhow::ensure!(
            retained
                .phases
                .get(nonce)
                .is_some_and(|phase| phase.witness.same_attempt(witness)),
            "startup phase registry changed"
        );
        retained.phases.remove(nonce);
        Ok(())
    }
    /// Exercise the production preactivation phases without automatically
    /// activating recovered sources, so fixtures can inspect their original ACK.
    #[cfg(test)]
    pub(crate) async fn recover_startup_dispatch_memory_for_fixture(
        &self,
    ) -> Result<StartupRuntimeRecoveryReport> {
        self.recover_startup_dispatch_memory_for_fixture_at(Utc::now())
            .await
    }

    #[cfg(test)]
    pub(crate) async fn recover_startup_dispatch_memory_for_fixture_at(
        &self,
        recovered_at: chrono::DateTime<Utc>,
    ) -> Result<StartupRuntimeRecoveryReport> {
        let host = self.clone();
        self.run_owned_external_mutation(async move {
            let admission = AcceptedStartupRecovery {
                host: Arc::downgrade(&host.inner),
            };
            let report = host
                .recover_startup_dispatch_memory_at_inner(&admission, Some(recovered_at), None)
                .await?;
            let result = (*report).clone();
            host.finish_startup_recovery_report();
            Ok(result)
        })
        .await
    }

    pub(super) async fn recover_startup_dispatch_memory_inner(
        &self,
        admission: &AcceptedStartupRecovery,
        scope: Option<&crate::startup::StartupPhase>,
    ) -> Result<ObservedStartupRecoveryReport> {
        self.recover_startup_dispatch_memory_at_inner(admission, None, scope)
            .await
    }

    /// Run the complete pre-activation `durable_reconcile` scope once and
    /// return both the recovery report and the phase's attribution summary.
    /// Counters are observation-only; recovery behavior is unchanged.
    #[cfg(test)]
    pub(crate) async fn durable_reconcile_for_fixture_observed(
        &self,
    ) -> Result<(
        StartupRuntimeRecoveryReport,
        crate::startup::StartupPhaseSummary,
    )> {
        self.durable_reconcile_for_fixture_with_observation(
            crate::startup::StartupObservation::new(),
        )
        .await
    }

    #[cfg(test)]
    pub(crate) async fn durable_reconcile_for_fixture_with_observation(
        &self,
        observation: crate::startup::StartupObservation,
    ) -> Result<(
        StartupRuntimeRecoveryReport,
        crate::startup::StartupPhaseSummary,
    )> {
        let host = self.clone();
        self.run_owned_external_mutation(async move {
            let admission = AcceptedStartupRecovery {
                host: Arc::downgrade(&host.inner),
            };
            let scope = observation.scope("durable_reconcile");
            let (report, summary) = host
                .durable_reconcile_scope(&admission, &observation, scope)
                .await?;
            let result = (*report).clone();
            host.finish_startup_recovery_report();
            Ok((result, summary))
        })
        .await
    }

    async fn recover_startup_dispatch_memory_at_inner(
        &self,
        admission: &AcceptedStartupRecovery,
        recovered_at: Option<chrono::DateTime<Utc>>,
        scope: Option<&crate::startup::StartupPhase>,
    ) -> Result<ObservedStartupRecoveryReport> {
        let selection_span = scope.map(|s| s.child("startup_scope_selection"));
        let selection_result: Result<_> = async {
            let (reservations, handoff) = self
                .reserve_startup_mutations_inner(Some(admission))
                .await?;
            for reservation in &reservations {
                if let Some(root) = reservation.capture_ready_snapshot()? {
                    anyhow::ensure!(
                        root.episodes.is_none()
                            && root.scheduler_observer.is_none()
                            && root.work.is_none()
                            && root.tasks.is_none(),
                        "startup recovery cannot replace a prepared resident root"
                    );
                }
            }
            let scopes = reservations
                .iter()
                .map(reservation_scope)
                .collect::<Vec<_>>();
            let input_scopes = self.runtime_db().startup_input_recovery_scopes(
                &scopes
                    .iter()
                    .map(|s| s.agent_id.clone())
                    .collect::<Vec<_>>(),
            )?;
            Ok((reservations, handoff, scopes, input_scopes))
        }
        .await;
        if let Some(span) = selection_span {
            match &selection_result {
                Ok((reservations, _, scopes, _)) => {
                    span.counters().add_candidates(reservations.len() as u64);
                    span.counters().add_rows_scanned(scopes.len() as u64);
                }
                Err(_) => {
                    span.counters().add_failed(1);
                }
            }
            span.finish(&selection_result);
        }
        let (mut reservations, handoff, scopes, input_scopes) = selection_result?;
        fn finish_recovery_setup_error<T>(
            span: Option<crate::startup::StartupChildPhase>,
            error: anyhow::Error,
        ) -> Result<T> {
            let result: Result<T> = Err(error);
            if let Some(span) = span {
                span.counters().add_failed(1);
                span.finish(&result);
            }
            result
        }
        let recovery_span = scope.map(|s| s.child("startup_recovery_tx"));
        {
            // No suspension is allowed inside the borrowed physical capability.
            let mut lease = self
                .inner
                .runtime_db_maintenance_lock
                .lock()
                .expect("maintenance lease poisoned");
            if lease.is_none() {
                match crate::runtime_db::RuntimeDbLock::try_lock(
                    self.config().runtime_db_maintenance_lock_path(),
                ) {
                    Ok(lock) => *lease = Some(lock),
                    Err(error) => return finish_recovery_setup_error(recovery_span, error),
                }
            }
            let capability = match ExclusiveStartupInputRecovery::for_pre_activation_host(
                self.runtime_db(),
                lease.as_ref().expect("startup lease installed"),
                &self.config().runtime_db_maintenance_lock_path(),
                &handoff,
            ) {
                Ok(capability) => capability,
                Err(error) => return finish_recovery_setup_error(recovery_span, error),
            };
            let session = match StartupEndedMemorySession::new(self.runtime_db(), &capability) {
                Ok(session) => session,
                Err(error) => return finish_recovery_setup_error(recovery_span, error),
            };
            #[cfg(test)]
            if let Some(scope) = scope {
                scope
                    .observation()
                    .notify_test_event("startup_recovery_tx", "session_ready");
            }

            let recovery_result: Result<()> = (|| {
                let cold_facts = self.startup_identity_facts(&reservations, false)?;
                MutationReservation::begin_all(&mut reservations, ids::audit_event_id())?;
                #[cfg(test)]
                let global = if let Some(at) = recovered_at {
                    self.runtime_db()
                        .recover_interrupted_runtime_state_at_startup_with_tasks_in_scopes_at(
                            &input_scopes,
                            &capability,
                            &self.inner.input_evidence_budget,
                            Some(&scopes),
                            at,
                        )
                } else {
                    self.runtime_db()
                        .recover_interrupted_runtime_state_at_startup_with_tasks_in_scopes(
                            &input_scopes,
                            &capability,
                            &self.inner.input_evidence_budget,
                            Some(&scopes),
                        )
                };
                #[cfg(not(test))]
                let global = {
                    debug_assert!(recovered_at.is_none());
                    self.runtime_db()
                        .recover_interrupted_runtime_state_at_startup_with_tasks_in_scopes(
                            &input_scopes,
                            &capability,
                            &self.inner.input_evidence_budget,
                            Some(&scopes),
                        )
                };
                let global = match global {
                    Ok(global) => global,
                    Err(error) => {
                        clear_definite_failure(&mut reservations, &error)?;
                        return Err(error);
                    }
                };
                // The SQL ACK and exact cold publication are recorded before any
                // further proof preparation can fail. These old deltas are not roots.
                let recovered_rows = global.report.interrupted_turns
                    + global.report.interrupted_execution_attempts
                    + global.report.orphaned_claim_turns;
                let queue_entry_changes = global.report.queue_entries_changed;
                if let Some(span) = recovery_span.as_ref() {
                    let counters = span.counters();
                    counters.record_write_transaction(span.elapsed_ms());
                    counters.add_rows_decoded(recovered_rows as u64);
                    counters.add_batches(queue_entry_changes as u64);
                    counters.add_queue_entries_changed(queue_entry_changes as u64);
                }
                let report_result = self
                    .inner
                    .startup_recovery_report
                    .lock()
                    .expect("startup recovery report poisoned")
                    .merge(global.report);
                MutationReservation::committed_all(
                    &mut reservations,
                    metadata_commits(cold_facts.facts),
                )?;
                drop(global.input_deltas);
                self.publish_startup_cold_phase(&mut reservations)?;
                report_result?;
                Ok(())
            })();
            if let Some(span) = recovery_span {
                if recovery_result.is_err() {
                    span.counters().add_failed(1);
                }
                span.finish(&recovery_result);
            }
            recovery_result?;

            let settlement_scope = scope.map(|s| s.child_scope("startup_checkpoint_settlement"));
            let settlement_result: Result<()> = (|| {
                let discovery_span = settlement_scope
                    .as_ref()
                    .map(|s| s.child_counted("startup_checkpoint_discovery"));
                let addresses = self.startup_memory_addresses(&scopes);
                if let Some(span) = discovery_span {
                    if let Some(counters) = span.counters() {
                        match &addresses {
                            Ok(addresses) => {
                                counters.add_candidates(addresses.len() as u64);
                                counters.add_rows_scanned(scopes.len() as u64);
                            }
                            Err(_) => {
                                counters.add_failed(1);
                            }
                        }
                    }
                    span.finish(&addresses);
                }
                let addresses = addresses?;

                let mut select_stage =
                    crate::startup::AggregatedStartupStage::new("startup_checkpoint_select");
                let mut finish_stage =
                    crate::startup::AggregatedStartupStage::new("startup_checkpoint_finish");
                let loop_result: Result<()> = (|| {
                    for address in addresses {
                        let index = reservations
                            .iter()
                            .position(|r| {
                                r.agent_id() == address.scope.agent_id
                                    && r.identity_incarnation()
                                        == address.scope.identity_incarnation
                            })
                            .context("unfinished memory scope was not reserved")?;
                        let select_started =
                            settlement_scope.as_ref().map(|s| s.observation().now());
                        #[cfg(test)]
                        if let Some(scope) = settlement_scope.as_ref() {
                            scope
                                .observation()
                                .notify_test_event("startup_checkpoint_select", "item");
                        }
                        let selected = self.select_startup_checkpoint(&address, &session);
                        if let (Some(scope), Some(started)) =
                            (settlement_scope.as_ref(), select_started)
                        {
                            let elapsed_us = scope.observation().elapsed_us(started);
                            select_stage.record_attempt(elapsed_us, selected.is_ok());
                            if matches!(&selected, Ok(None)) {
                                select_stage.counters().add_skipped(1);
                            }
                        }
                        let Some(selected) = selected? else {
                            continue;
                        };
                        let finish_started =
                            settlement_scope.as_ref().map(|s| s.observation().now());
                        #[cfg(test)]
                        if let Some(scope) = settlement_scope.as_ref() {
                            scope
                                .observation()
                                .notify_test_event("startup_checkpoint_finish", "item");
                        }
                        let finished = self.finish_startup_checkpoint(
                            &mut reservations[index..index + 1],
                            selected,
                        );
                        if let (Some(scope), Some(started)) =
                            (settlement_scope.as_ref(), finish_started)
                        {
                            let elapsed_us = scope.observation().elapsed_us(started);
                            finish_stage.record_attempt(elapsed_us, finished.is_ok());
                            if finished.is_ok() {
                                let counters = finish_stage.counters();
                                counters.add_settled(1);
                                counters.add_checkpoints(1);
                                counters.add_batches(1);
                                counters.record_write_transaction(elapsed_us / 1000);
                            }
                        }
                        finished?;
                    }
                    Ok(())
                })();
                if let Some(scope) = settlement_scope.as_ref() {
                    let select_failed = select_stage.counters().snapshot().failed > 0;
                    let finish_failed = finish_stage.counters().snapshot().failed > 0;
                    select_stage.flush_into(scope);
                    finish_stage.flush_into(scope);
                    if loop_result.is_err() && !select_failed && !finish_failed {
                        if let Some(counters) = scope.counters() {
                            counters.add_failed(1);
                        }
                    }
                }
                loop_result?;

                // Capture final identity and State in one fresh view. Domains stay
                // cold until ordinary bootstrap, never carried through old metadata.
                let final_read_span = settlement_scope
                    .as_ref()
                    .map(|s| s.child_counted("startup_checkpoint_final_read"));
                let final_read_result: Result<()> = (|| {
                    MutationReservation::begin_all(&mut reservations, ids::audit_event_id())?;
                    match self.startup_identity_facts(&reservations, true) {
                        Ok(facts) => {
                            MutationReservation::committed_all(
                                &mut reservations,
                                metadata_commits(facts.facts),
                            )?;
                            Ok(())
                        }
                        Err(error) => {
                            // Read-only preparation has no canonical SQL write.
                            MutationReservation::definitely_not_committed_all(&mut reservations)?;
                            Err(error)
                        }
                    }
                })();
                if let Some(span) = final_read_span {
                    if let Some(counters) = span.counters() {
                        match &final_read_result {
                            Ok(()) => counters.add_rows_scanned(reservations.len() as u64),
                            Err(_) => counters.add_failed(1),
                        }
                    }
                    span.finish(&final_read_result);
                }
                final_read_result?;
                Ok(())
            })();
            if let Some(scope) = settlement_scope {
                scope.finish(&settlement_result);
            }
            settlement_result?;
        }
        // Session/maintenance borrow end before registry installation can await.
        drop(handoff);
        self.reconcile_external_mutations(&mut reservations).await?;
        Ok(self
            .inner
            .startup_recovery_report
            .lock()
            .expect("startup recovery report poisoned")
            .snapshot())
    }

    fn publish_startup_cold_phase(&self, reservations: &mut [MutationReservation]) -> Result<()> {
        #[cfg(test)]
        if self
            .inner
            .startup_cold_publication_error
            .swap(false, Ordering::SeqCst)
        {
            anyhow::bail!("injected startup cold publication failure");
        }
        #[cfg(test)]
        if self
            .inner
            .external_publication_fault
            .swap(false, Ordering::SeqCst)
        {
            // The injected first install fails; the original Known ACK remains
            // and is reconciled synchronously without decoding latest state.
            MutationReservation::validate_group_known(reservations)?;
        }
        MutationReservation::publish_all_known(reservations)?;
        Ok(())
    }

    pub(super) fn finish_startup_recovery_report(&self) {
        let mut retained = self
            .inner
            .startup_recovery_report
            .lock()
            .expect("startup recovery report poisoned");
        debug_assert!(retained.phases.is_empty());
        retained.report = Default::default();
    }

    fn startup_identity_facts(
        &self,
        reservations: &[MutationReservation],
        include_state: bool,
    ) -> Result<StartupIdentityFacts> {
        let mut connection = self.runtime_db().connection()?;
        let tx = connection.transaction()?;
        let mut facts = Vec::with_capacity(reservations.len());
        for reservation in reservations {
            let scope = reservation_scope(reservation);
            let read = if include_state {
                ContextDurableRead::new(&tx, &scope.agent_id).scope_facts()?
            } else {
                let payload: Option<String> = tx
                    .query_row(
                        "SELECT payload_json FROM agent_identities WHERE agent_id=?1",
                        [&scope.agent_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                crate::runtime_db::context_inputs::ContextScopeFacts {
                    identity: payload
                        .map(|p| serde_json::from_str::<AgentIdentityRecord>(&p))
                        .transpose()?,
                    state: None,
                    control_revision: None,
                }
            };
            anyhow::ensure!(
                read.identity
                    .as_ref()
                    .is_none_or(|id| id.agent_id == scope.agent_id
                        && id.incarnation == scope.identity_incarnation
                        && id.incarnation > 0),
                "startup metadata identity projection changed"
            );
            if let Some(identity) = &read.identity {
                let (agent, status): (String, String) = tx.query_row(
                    "SELECT agent_id,status FROM agent_identities WHERE agent_id=?1",
                    [&scope.agent_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?;
                anyhow::ensure!(
                    agent == identity.agent_id
                        && serde_json::to_value(&identity.status)?.as_str()
                            == Some(status.as_str()),
                    "startup metadata normalized identity differs from its payload"
                );
            }
            let same_identity = read
                .identity
                .as_ref()
                .is_some_and(|id| id.incarnation == scope.identity_incarnation);
            let state = if include_state
                && (same_identity || (read.identity.is_none() && scope.identity_incarnation == 1))
            {
                read.state
            } else {
                None
            };
            facts.push(IdentityMutationFacts {
                identity: read.identity.map(Arc::new),
                state,
            });
        }
        Ok(StartupIdentityFacts { facts })
    }

    fn startup_memory_addresses(
        &self,
        scopes: &[InputEvidenceScope],
    ) -> Result<Vec<CheckpointAddress>> {
        let mut connection = self.runtime_db().connection()?;
        let tx = connection.transaction()?;
        let mut current_scopes = Vec::new();
        for scope in scopes {
            if !checkpoint_storage::has_unfinished_checkpoint_on(&tx, scope)? {
                continue;
            }
            let current: Option<(String, String, u64, String)> = tx.query_row(
                "SELECT status,json_extract(payload_json,'$.agent_id'),CASE WHEN json_type(payload_json,'$.incarnation') IS NULL THEN 1 WHEN json_type(payload_json,'$.incarnation')='integer' AND json_extract(payload_json,'$.incarnation')>0 THEN json_extract(payload_json,'$.incarnation') END,json_extract(payload_json,'$.status') FROM agent_identities WHERE agent_id=?1",
                [&scope.agent_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
            let Some((status, agent, inc, payload_status)) = current else {
                anyhow::bail!("actual unfinished dispatch has no durable identity")
            };
            anyhow::ensure!(
                agent == scope.agent_id
                    && inc == scope.identity_incarnation
                    && inc > 0
                    && payload_status == status,
                "startup unfinished identity projection changed"
            );
            // A retired disposition has its own bounded address validator. It
            // is never unfinished work or an activation request for this actor.
            let mut handoffs = tx.prepare("SELECT run_id,runtime_lease_id,source_message_id,json_extract(payload_json,'$.physical_stop.owner_epoch') FROM dispatch_memory_retired_handoffs WHERE agent_id=?1 AND identity_incarnation=?2 ORDER BY turn_id")?;
            let mut rows = handoffs.query(params![scope.agent_id, scope.identity_incarnation])?;
            while let Some(row) = rows.next()? {
                let run: String = row.get(0)?;
                let lease: String = row.get(1)?;
                let source: String = row.get(2)?;
                let epoch: u64 = row.get(3)?;
                anyhow::ensure!(
                    crate::runtime_db::dispatch_memory::retired_physical_handoff_exists_tx(
                        &tx, scope, &run, &lease, epoch, &source
                    )?,
                    "retired startup disposition disappeared"
                );
            }
            if status == "deleted" {
                continue;
            }
            anyhow::ensure!(
                matches!(status.as_str(), "active" | "deleting"),
                "startup memory has an unsupported identity status"
            );
            current_scopes.push(scope);
        }
        let mut addresses = Vec::new();
        for scope in current_scopes {
            checkpoint_storage::visit_startup_checkpoint_addresses_on(
                &tx,
                scope,
                &mut |turn_id, invocation| {
                    let address = CheckpointAddress {
                        scope: scope.clone(),
                        turn_id,
                        source_message_id: invocation.message_id,
                        turn_index: invocation.turn_index,
                    };
                    anyhow::ensure!(
                        address.turn_index > 0
                            && !address.turn_id.is_empty()
                            && !address.source_message_id.is_empty(),
                        "invalid unfinished memory address"
                    );
                    addresses.push(address);
                    Ok(())
                },
            )?;
        }
        Ok(addresses)
    }

    fn select_startup_checkpoint(
        &self,
        address: &CheckpointAddress,
        session: &StartupEndedMemorySession<'_, '_>,
    ) -> Result<Option<SelectedCheckpoint>> {
        let mut connection = self.runtime_db().connection()?;
        let tx = connection.transaction()?;
        let binding =
            load_dispatch_memory_binding_by_turn_tx(&tx, &address.scope, &address.turn_id)?;
        let Some(binding) = binding else {
            return Ok(None);
        };
        anyhow::ensure!(
            binding.invocation().message_id == address.source_message_id
                && binding.invocation().turn_index == address.turn_index,
            "unfinished memory inventory differs from its immutable Start"
        );
        let read = ContextDurableRead::new(&tx, &address.scope.agent_id);
        let facts = read.scope_facts()?;
        let identity = Arc::new(facts.identity.context("startup memory identity missing")?);
        anyhow::ensure!(
            identity.incarnation == address.scope.identity_incarnation
                && matches!(
                    identity.status,
                    AgentRegistryStatus::Active | AgentRegistryStatus::Deleting
                ),
            "startup memory belongs to another incarnation"
        );
        let state = crate::runtime_db::context_inputs::own_state(
            facts
                .state
                .context("unfinished memory has no original State")?,
        )?;
        let turn = read
            .turn_by_id(&address.turn_id)?
            .context("unfinished memory actual Turn missing")?;
        let run = turn
            .run_id
            .as_deref()
            .context("unfinished memory actual Turn has no run")?;
        anyhow::ensure!(
            state.turn_index == address.turn_index
                && state
                    .current_run_id
                    .as_deref()
                    .is_none_or(|current| current == run),
            "startup memory cannot clear an advanced dispatch or new run"
        );
        anyhow::ensure!(
            state
                .current_turn_id
                .as_deref()
                .is_none_or(|id| id == address.turn_id)
                && state
                    .current_execution_binding
                    .as_ref()
                    .is_none_or(|binding| binding.turn_id == address.turn_id
                        && binding.source_message_id == address.source_message_id),
            "startup memory cannot clear another current dispatch binding"
        );
        let terminal = turn
            .terminal
            .as_ref()
            .context("global startup recovery did not end original Turn")?;
        anyhow::ensure!(
            terminal.kind == TurnTerminalKind::Interrupted
                || (terminal.kind == TurnTerminalKind::Aborted
                    && terminal.reason.as_deref() == Some("operator_aborted")),
            "startup memory original Turn has no canonical end"
        );
        let authorization = if terminal.kind == TurnTerminalKind::Aborted {
            session.authorize_aborted_tx(&tx, &binding)?
        } else if terminal.reason.as_deref() == Some("agent_stopped") {
            let source = read
                .message_by_id(&address.source_message_id)?
                .context("startup Stop source missing")?;
            // Only original persisted generations are candidates; no UUID or
            // owner epoch is synthesized for an absent original local lease.
            let mut query=tx.prepare("SELECT target_generation_json FROM control_cancellation_obligations WHERE agent_id=?1 AND identity_incarnation=?2 AND target_kind='run' AND target_identity=?3 ORDER BY command_id")?;
            let mut rows = query.query(params![
                address.scope.agent_id,
                address.scope.identity_incarnation,
                run
            ])?;
            let mut selected = None;
            while let Some(row) = rows.next()? {
                let generation: Value = serde_json::from_str(&row.get::<_, String>(0)?)?;
                let lease=generation.get("runtime_lease_id").and_then(Value::as_str).context("startup Stop has no original lease address; unfinished memory requires explicit repair")?;
                let epoch = generation
                    .get("owner_epoch")
                    .and_then(Value::as_u64)
                    .context("startup Stop owner epoch missing")?;
                let activation = generation.get("activation_id").and_then(Value::as_str);
                let original = ControlStoppedRun {
                    agent_id: &address.scope.agent_id,
                    identity_incarnation: address.scope.identity_incarnation,
                    owner_epoch: epoch,
                    run_id: run,
                    runtime_lease_id: lease,
                    activation_id: activation,
                    source: &source,
                };
                if let Some(proof) = find_committed_control_stop_for_run_tx(&tx, &original)? {
                    proof.matches_memory_dispatch(binding.key(), binding.invocation())?;
                    let key = proof.receipt().key.clone();
                    selected = Some(session.authorize_stopped_tx(&tx, &binding, &key, &original)?);
                    break;
                }
            }
            selected.context("startup original Stop proof missing")?
        } else {
            session.authorize_interrupted_tx(&tx, &binding)?
        };
        Ok(Some(SelectedCheckpoint {
            binding,
            identity,
            state,
            turn,
            authorization,
        }))
    }

    fn finish_startup_checkpoint(
        &self,
        reservations: &mut [MutationReservation],
        selected: SelectedCheckpoint,
    ) -> Result<()> {
        let scope = selected.binding.scope();
        let ledger = &self.inner.input_evidence_budget;
        let limits = ledger.limits();
        let mut capture = WorkCaptureRequest::current();
        capture
            .required_turn_ids
            .insert(selected.turn.turn_id.clone());
        capture
            .required_trigger_message_ids
            .insert(selected.binding.invocation().message_id.clone());
        let work_request = WorkDomainLoadRequest {
            capture,
            record_limit: usize::try_from(limits.record_limit)?,
            byte_limit: usize::try_from(
                limits
                    .history_per_agent_bytes
                    .checked_add(limits.pending_per_agent_bytes)
                    .context("startup memory acquisition limit overflow")?,
            )?,
        };
        let mut state = selected.state;
        if state.current_run_id.is_some()
            || state.current_turn_id.is_some()
            || state.current_execution_binding.is_some()
            || state.status == AgentStatus::AwakeRunning
        {
            let mut cleared = state.clone();
            cleared.current_run_id = None;
            cleared.current_turn_id = None;
            cleared.current_execution_binding = None;
            if cleared.status == AgentStatus::AwakeRunning {
                cleared.status = AgentStatus::AwakeIdle;
            }
            let posture = PreparedInputTransition::posture(
                scope.clone(),
                ids::audit_event_id(),
                Utc::now(),
                AgentPostureTransitionCommand {
                    agent_id: scope.agent_id.clone(),
                    expected_incarnation: Some(scope.identity_incarnation),
                    agent_state: AgentStateMutation {
                        expected: Some(Box::new(state)),
                        record: Box::new(cleared.clone()),
                    },
                    audit_events: vec![],
                    fault: None,
                },
                None,
            )?;
            state = self
                .commit_startup_phase(reservations, &posture, &selected.identity, &work_request)?
                .context("startup posture ACK omitted its exact final State")?;
        }
        let finish = PreparedInputTransition::terminal(
            scope.clone(),
            ids::audit_event_id(),
            Utc::now(),
            TurnTerminalTransitionCommand {
                agent_id: scope.agent_id.clone(),
                agent_state: AgentStateMutation {
                    expected: Some(Box::new(state.clone())),
                    record: Box::new(state),
                },
                turn_record: selected.turn,
                terminal_tool_executions: vec![],
                audit_events: vec![],
                fault: None,
            },
        )?
        .with_ended_dispatch_memory(
            DispatchMemoryIntent::Finish {
                binding: selected.binding,
                frozen: frozen_memory(),
            },
            EndedDispatchAuthorization::from_startup(selected.authorization),
        )?;
        self.commit_startup_phase(reservations, &finish, &selected.identity, &work_request)
            .map(|_| ())
    }

    fn commit_startup_phase(
        &self,
        reservations: &mut [MutationReservation],
        prepared: &PreparedInputTransition,
        identity: &Arc<AgentIdentityRecord>,
        request: &WorkDomainLoadRequest,
    ) -> Result<Option<AgentState>> {
        let scope = reservation_scope(&reservations[0]);
        let operation = prepared.descriptor().command_nonce().to_owned();
        let witness = MutationWitness::input_mutation(
            operation.clone(),
            OriginalInputMutationAttempt::new(prepared.descriptor().clone()),
        )?;
        self.register_startup_phase(&scope, &witness)?;
        if let Err(error) =
            MutationReservation::begin_all_with_witness(reservations, operation, witness.clone())
        {
            self.remove_startup_phase(&witness)?;
            return Err(error.into());
        }
        let committed = self
            .runtime_db()
            .transitions_in_scope(&scope)
            .commit_prepared_transition_with_work_request_and_memory_budget(
                prepared,
                request,
                &self.inner.input_evidence_budget,
                &crate::runtime_db::task_snapshot::TaskDomainLoadRequest {
                    recovery_at: None,
                    query: Default::default(),
                    capture: crate::runtime::resident_task::TaskCaptureRequest::current(),
                    record_limit: request.record_limit,
                    byte_limit: request.byte_limit,
                },
            );
        let replay_observation =
            if matches!(&committed, Ok(InputMutationExecution::Replayed { .. })) {
                witness.mark_input_storage_replayed()
            } else {
                Ok(())
            };
        witness.finish_original_attempt();
        replay_observation?;
        match committed {
            Ok(execution) => {
                let actual = match execution {
                    InputMutationExecution::Committed { mut value, .. } => {
                        self.record_startup_notifications(
                            &witness,
                            StartupPhaseNotifications::from_effects(
                                scope.clone(),
                                &mut value.effects,
                            ),
                        )?;
                        value.effects.agent_state.map(|mutation| *mutation.record)
                    }
                    InputMutationExecution::Replayed { .. } => None,
                };
                MutationReservation::committed_all(
                    reservations,
                    vec![KnownCommit::Metadata(Arc::new(IdentityMutationFacts {
                        identity: Some(identity.clone()),
                        state: None,
                    }))],
                )?;
                self.publish_startup_cold_phase(reservations)?;
                self.publish_startup_phase_notifications(&witness)?;
                self.remove_startup_phase(&witness)?;
                let actual = match actual {
                    Some(actual) => Some(actual),
                    None => {
                        let facts = self.startup_identity_facts(reservations, true)?;
                        facts
                            .facts
                            .into_iter()
                            .next()
                            .and_then(|fact| fact.state)
                            .map(|state| (*state).clone())
                    }
                };
                Ok(actual)
            }
            Err(error) => {
                clear_definite_failure(reservations, &error)?;
                if crate::runtime_db::persistence_certainty(&error)
                    == Some(crate::runtime_db::PersistenceCertainty::DefinitelyNotCommitted)
                {
                    self.remove_startup_phase(&witness)?;
                }
                Err(error)
            }
        }
    }
}
fn metadata_commits(facts: Vec<IdentityMutationFacts>) -> Vec<KnownCommit> {
    facts
        .into_iter()
        .map(|facts| KnownCommit::Metadata(Arc::new(facts)))
        .collect()
}
fn reservation_scope(reservation: &MutationReservation) -> InputEvidenceScope {
    InputEvidenceScope {
        agent_id: reservation.agent_id().into(),
        identity_incarnation: reservation.identity_incarnation(),
    }
}
fn clear_definite_failure(
    reservations: &mut [MutationReservation],
    error: &anyhow::Error,
) -> Result<()> {
    if crate::runtime_db::persistence_certainty(error)
        == Some(crate::runtime_db::PersistenceCertainty::DefinitelyNotCommitted)
    {
        MutationReservation::definitely_not_committed_all(reservations)?;
    }
    Ok(())
}
fn frozen_memory() -> FrozenEpisodeMemoryValues {
    FrozenEpisodeMemoryValues {
        timestamp: Utc::now(),
        initial_builder_id: ids::episode_id(),
        fallback_builder_id: ids::episode_id(),
        next_builder_id: ids::episode_id(),
        audit_event_id: ids::audit_event_id(),
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[cfg(test)]
mod tests;
