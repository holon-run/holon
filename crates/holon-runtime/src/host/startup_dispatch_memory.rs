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
                            && root.input_evidence.is_none()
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
mod tests {
    use super::*;
    use crate::{
        provider::StubProvider,
        runtime_db::{
            dispatch_memory::{DispatchMemoryStart, DISPATCH_MEMORY_SCHEMA},
            episode_memory::{EpisodeMemoryInvocation, EpisodeMemoryKey},
            evidence::{append_message_tx, upsert_agent_identity_tx, upsert_agent_state_tx},
            input_evidence_snapshot::{
                register_committed_input_evidence_tx, CanonicalInputEvidence,
            },
            repositories::{
                committed_turn_record_tx, upsert_queue_entry_tx, upsert_turn_record_tx,
            },
        },
        types::{
            ClosureDecision, ClosureOutcome, QueueEntryRecord, RuntimePosture, TurnTriggerSummary,
            WorkItemExecutionBinding,
        },
    };
    use chrono::DateTime;

    fn host() -> Result<(tempfile::TempDir, RuntimeHost)> {
        let home = tempfile::tempdir()?;
        fs::write(
            home.path().join("config.json"),
            r#"{"model":{"default":"openai/gpt-5.4"}}"#,
        )?;
        let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
        config.user_home_dir = Some(home.path().to_path_buf());
        let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))?;
        host.ensure_default_agent_identity()?;
        Ok((home, host))
    }
    fn scope(host: &RuntimeHost) -> Result<InputEvidenceScope> {
        let identity = host.ensure_default_agent_identity()?;
        Ok(InputEvidenceScope {
            agent_id: identity.agent_id,
            identity_incarnation: identity.incarnation,
        })
    }
    fn posture(
        host: &RuntimeHost,
        scope: &InputEvidenceScope,
        nonce: &str,
    ) -> Result<PreparedInputTransition> {
        let before = host
            .runtime_db()
            .agent_states()
            .latest(&scope.agent_id)?
            .context("fixture State missing")?;
        let mut next = before.clone();
        next.status = AgentStatus::Stopped;
        PreparedInputTransition::posture(
            scope.clone(),
            nonce.into(),
            Utc::now(),
            AgentPostureTransitionCommand {
                agent_id: scope.agent_id.clone(),
                expected_incarnation: Some(scope.identity_incarnation),
                agent_state: AgentStateMutation {
                    expected: Some(Box::new(before)),
                    record: Box::new(next),
                },
                audit_events: vec![crate::types::AuditEvent::legacy(
                    "startup_phase_fixture",
                    serde_json::json!({"nonce":nonce}),
                )],
                fault: None,
            },
            None,
        )
    }
    fn phase_witness(prepared: &PreparedInputTransition) -> Result<MutationWitness> {
        MutationWitness::input_mutation(
            prepared.descriptor().command_nonce().into(),
            OriginalInputMutationAttempt::new(prepared.descriptor().clone()),
        )
    }
    async fn state_only_root(
        host: &RuntimeHost,
        scope: &InputEvidenceScope,
    ) -> Result<MutationOwner> {
        let identity = host
            .runtime_db()
            .agent_identities()
            .latest(&scope.agent_id)?
            .unwrap();
        let state = host
            .runtime_db()
            .agent_states()
            .latest(&scope.agent_id)?
            .unwrap();
        let owner = host
            .inner
            .mutation_owners
            .current_owner(&scope.agent_id, scope.identity_incarnation)?;
        let mut reservations = MutationOwner::reserve_all(vec![owner.clone()]).await?;
        MutationReservation::begin_all(&mut reservations, ids::audit_event_id())?;
        MutationReservation::committed_all(
            &mut reservations,
            vec![KnownCommit::Metadata(Arc::new(IdentityMutationFacts {
                identity: Some(Arc::new(identity)),
                state: Some(Arc::new(state)),
            }))],
        )?;
        MutationReservation::publish_all_known(&mut reservations)?;
        assert!(reservations[0].capture_ready_snapshot()?.is_some());
        Ok(owner)
    }

    #[tokio::test]
    async fn startup_phase_lost_ack_uses_original_receipt_and_keeps_state_only_root_cold(
    ) -> Result<()> {
        let (_home, host) = host()?;
        let scope = scope(&host)?;
        host.runtime_db()
            .agent_states()
            .upsert_for_fixture(&AgentState::new(&scope.agent_id))?;
        let owner = state_only_root(&host, &scope).await?;
        let prepared = posture(&host, &scope, "startup-phase-lost-ack")?;
        let witness = phase_witness(&prepared)?;
        {
            let mut reservations = MutationOwner::reserve_all(vec![owner.clone()]).await?;
            host.register_startup_phase(&scope, &witness)?;
            MutationReservation::begin_all_with_witness(
                &mut reservations,
                prepared.descriptor().command_nonce().into(),
                witness.clone(),
            )?;
            host.runtime_db()
                .transitions_in_scope(&scope)
                .commit_prepared_transition(&prepared)?;
            witness.finish_original_attempt();
            assert!(reservations[0].recovery()?.unwrap().known.is_none());
        }
        let reservations = host
            .reserve_startup_phase_scopes(
                &[(scope.agent_id.clone(), scope.identity_incarnation)],
                None,
            )
            .await?;
        assert!(reservations[0].recovery()?.is_none());
        assert!(
            reservations[0].capture_ready_snapshot()?.is_none(),
            "phase recovery must not install a prepared or obsolete State"
        );
        assert_eq!(
            host.runtime_db()
                .agent_states()
                .latest(&scope.agent_id)?
                .unwrap()
                .status,
            AgentStatus::Stopped
        );
        assert!(host
            .inner
            .startup_recovery_report
            .lock()
            .unwrap()
            .phases
            .is_empty());
        let receipts: usize = host.runtime_db().connection()?.query_row(
            "SELECT count(*) FROM input_mutation_receipts WHERE command_nonce=?1",
            [prepared.descriptor().command_nonce()],
            |r| r.get(0),
        )?;
        assert_eq!(receipts, 1);
        drop(reservations);
        Ok(())
    }

    #[tokio::test]
    async fn startup_phase_absence_clears_only_finished_registered_attempt() -> Result<()> {
        let (_home, host) = host()?;
        let scope = scope(&host)?;
        host.runtime_db()
            .agent_states()
            .upsert_for_fixture(&AgentState::new(&scope.agent_id))?;
        let owner = state_only_root(&host, &scope).await?;
        let prepared = posture(&host, &scope, "startup-phase-no-sql")?;
        let witness = phase_witness(&prepared)?;
        {
            let mut reservations = MutationOwner::reserve_all(vec![owner.clone()]).await?;
            host.register_startup_phase(&scope, &witness)?;
            MutationReservation::begin_all_with_witness(
                &mut reservations,
                prepared.descriptor().command_nonce().into(),
                witness.clone(),
            )?;
            // Original future disappeared before entering SQL; unfinished attempts
            // cannot acquire negative evidence even though no receipt exists.
        }
        assert!(host
            .reserve_startup_phase_scopes(
                &[(scope.agent_id.clone(), scope.identity_incarnation)],
                None
            )
            .await
            .is_err());
        assert!(owner.capture().is_err());
        witness.finish_original_attempt();
        let reservations = host
            .reserve_startup_phase_scopes(
                &[(scope.agent_id.clone(), scope.identity_incarnation)],
                None,
            )
            .await?;
        assert!(reservations[0].recovery()?.is_none());
        assert!(
            reservations[0].capture_ready_snapshot()?.is_some(),
            "absence preserves the original State-only observation"
        );
        assert!(host
            .inner
            .startup_recovery_report
            .lock()
            .unwrap()
            .phases
            .is_empty());
        drop(reservations);
        // A different family/no-witness attempt is never cleared by the private
        // phase registry or by a later phase's definitely-not-committed outcome.
        let mut unrelated = MutationOwner::reserve_all(vec![owner]).await?;
        MutationReservation::begin_all(&mut unrelated, "unrelated-global-unknown".into())?;
        drop(unrelated);
        assert!(host
            .reserve_startup_phase_scopes(
                &[(scope.agent_id.clone(), scope.identity_incarnation)],
                None
            )
            .await
            .is_err());
        Ok(())
    }

    #[tokio::test]
    async fn startup_phase_same_inc_deleting_receipt_is_cold_but_successor_is_rejected(
    ) -> Result<()> {
        let (_home, host) = host()?;
        let scope = scope(&host)?;
        let mut identity = host
            .runtime_db()
            .agent_identities()
            .latest(&scope.agent_id)?
            .unwrap();
        identity.status = AgentRegistryStatus::Deleting;
        host.runtime_db().transaction(|tx| {
            upsert_agent_identity_tx(tx, &identity)?;
            upsert_agent_state_tx(tx, &AgentState::new(&scope.agent_id))?;
            Ok(())
        })?;
        let owner = state_only_root(&host, &scope).await?;
        let prepared = posture(&host, &scope, "startup-deleting-phase")?;
        let witness = phase_witness(&prepared)?;
        {
            let mut reservations = MutationOwner::reserve_all(vec![owner.clone()]).await?;
            host.register_startup_phase(&scope, &witness)?;
            MutationReservation::begin_all_with_witness(
                &mut reservations,
                prepared.descriptor().command_nonce().into(),
                witness.clone(),
            )?;
            host.runtime_db()
                .transitions_in_scope(&scope)
                .commit_prepared_transition(&prepared)?;
            witness.finish_original_attempt();
        }
        let reservations = host
            .reserve_startup_phase_scopes(
                &[(scope.agent_id.clone(), scope.identity_incarnation)],
                None,
            )
            .await?;
        assert!(reservations[0].capture_ready_snapshot()?.is_none());
        assert!(reservations[0].recovery()?.is_none());
        drop(reservations);
        // The resolver's original-incarnation fence remains strict even when
        // the SQL receipt is valid. Deliberate corruption models a successor
        // arriving without the required original-owner retirement boundary.
        let other = posture(&host, &scope, "startup-successor-phase")?;
        let other_witness = phase_witness(&other)?;
        {
            let mut reservations = MutationOwner::reserve_all(vec![owner.clone()]).await?;
            host.register_startup_phase(&scope, &other_witness)?;
            MutationReservation::begin_all_with_witness(
                &mut reservations,
                other.descriptor().command_nonce().into(),
                other_witness.clone(),
            )?;
            host.runtime_db()
                .transitions_in_scope(&scope)
                .commit_prepared_transition(&other)?;
            other_witness.finish_original_attempt();
            identity.incarnation += 1;
            host.runtime_db().connection()?.execute(
                "UPDATE agent_identities SET payload_json=?1 WHERE agent_id=?2",
                params![serde_json::to_string(&identity)?, scope.agent_id],
            )?;
        }
        assert!(host
            .reserve_startup_phase_scopes(
                &[(scope.agent_id.clone(), scope.identity_incarnation)],
                None
            )
            .await
            .is_err());
        assert!(owner.capture().is_err());
        assert_eq!(
            host.inner
                .startup_recovery_report
                .lock()
                .unwrap()
                .phases
                .len(),
            1
        );
        Ok(())
    }

    #[tokio::test]
    async fn startup_inventory_does_not_charge_unreserved_retired_history() -> Result<()> {
        let (_home, host) = host()?;
        let original = seed_started_dispatch(&host)?;
        host.runtime_db().connection()?.execute_batch(
            "WITH RECURSIVE old(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM old WHERE n<65537)
             INSERT INTO dispatch_memory_checkpoints(agent_id,identity_incarnation,turn_id,source_message_id,turn_index,state,seed_digest,record_digest,payload_json)
             SELECT 'retired-agent-'||n,1,'retired-turn-'||n,'retired-source-'||n,1,'started',printf('%064d',n),printf('%064d',n),'{}' FROM old;"
        )?;
        let total: usize = host.runtime_db().connection()?.query_row(
            "SELECT count(*) FROM dispatch_memory_checkpoints WHERE state!='done'",
            [],
            |r| r.get(0),
        )?;
        assert!(total > 1);
        // Historical addresses outside the original owner group cannot become
        // activation targets or be hydrated.
        let (reservations, _handoff) = host.reserve_startup_mutations().await?;
        let scopes = reservations
            .iter()
            .map(|r| InputEvidenceScope {
                agent_id: r.agent_id().to_owned(),
                identity_incarnation: r.identity_incarnation(),
            })
            .collect::<Vec<_>>();
        assert_eq!(scopes, [original.scope()]);
        let addresses = host.startup_memory_addresses(&scopes)?;
        assert_eq!(addresses.len(), 1);
        assert_eq!(addresses[0].turn_id, original.key().actual_dispatch_turn_id);
        assert_eq!(addresses[0].scope, original.scope());
        Ok(())
    }

    #[test]
    fn unfinished_startup_address_accepts_only_absent_legacy_incarnation() -> Result<()> {
        let (_home, host) = host()?;
        let original = seed_started_dispatch(&host)?;
        let scope = original.scope();
        host.runtime_db().connection()?.execute(
            "UPDATE agent_identities SET payload_json=json_remove(payload_json,'$.incarnation') WHERE agent_id=?1", [&scope.agent_id],
        )?;
        let addresses = host.startup_memory_addresses(std::slice::from_ref(&scope))?;
        assert_eq!(addresses.len(), 1);
        assert_eq!(addresses[0].scope, scope);
        for value in ["null", "\"1\"", "0", "2"] {
            host.runtime_db().connection()?.execute(
                "UPDATE agent_identities SET payload_json=json_set(payload_json,'$.incarnation',json(?2)) WHERE agent_id=?1", params![scope.agent_id, value],
            )?;
            assert!(host
                .startup_memory_addresses(std::slice::from_ref(&scope))
                .is_err());
        }
        Ok(())
    }

    fn seed_started_dispatch(host: &RuntimeHost) -> Result<DispatchMemoryBinding> {
        seed_started_dispatch_with_attempt(host, true)
    }

    fn seed_started_dispatch_with_attempt(
        host: &RuntimeHost,
        with_execution_attempt: bool,
    ) -> Result<DispatchMemoryBinding> {
        use crate::domain::execution_protocol::*;
        use crate::runtime_db::transitions::execution_protocol_repository as protocol;
        let scope = scope(host)?;
        let at: DateTime<Utc> = "2026-10-01T01:00:00Z".parse()?;
        let (start, source, turn) = host.runtime_db().transaction(|tx| {
            tx.execute_batch(DISPATCH_MEMORY_SCHEMA)?;
            let mut source = MessageEnvelope::new(
                &scope.agent_id,
                MessageKind::Control,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "start".into(),
                },
            );
            source.id = "host-startup-original-source".into();
            source.created_at = at;
            let (source, inserted) = append_message_tx(tx, &source)?;
            assert!(inserted);
            let mut turn = TurnRecord::new(&scope.agent_id, "host-startup-original-turn", 1);
            turn.run_id = Some("host-startup-original-run".into());
            turn.created_at = at;
            turn.input_message_ids = vec![source.id.clone()];
            turn.trigger = Some(TurnTriggerSummary::from_message(&source));
            upsert_turn_record_tx(tx, &turn)?;
            let turn = committed_turn_record_tx(tx, &scope.agent_id, &turn.turn_id)?.record;
            let mut state = AgentState::new(&scope.agent_id);
            state.status = AgentStatus::AwakeRunning;
            state.turn_index = 1;
            state.current_turn_id = Some(turn.turn_id.clone());
            state.current_run_id = turn.run_id.clone();
            let baseline = crate::types::WorkingMemorySnapshot {
                objective: Some("original startup dispatch memory".into()),
                ..Default::default()
            };
            let mut builder =
                crate::types::ActiveEpisodeBuilder::new_with_start(&scope.agent_id, &baseline, 1);
            builder.id = "host-startup-original-episode".into();
            builder.started_at = at;
            builder.source_turn_ids = vec![turn.turn_id.clone()];
            state.working_memory.current_working_memory = baseline;
            state.working_memory.active_episode_id = Some(builder.id.clone());
            state.working_memory.active_episode_builder = Some(builder);
            state.current_execution_binding = Some(WorkItemExecutionBinding {
                activation_id: None,
                admission_provenance: None,
                source_message_id: source.id.clone(),
                turn_id: turn.turn_id.clone(),
                owner: None,
                work_item_id: None,
                claimed_work_revision: None,
            });
            upsert_agent_state_tx(tx, &state)?;
            upsert_queue_entry_tx(
                tx,
                &QueueEntryRecord {
                    message_id: source.id.clone(),
                    agent_id: scope.agent_id.clone(),
                    priority: source.priority.clone(),
                    status: QueueEntryStatus::Dequeued,
                    created_at: at,
                    updated_at: at,
                },
            )?;
            register_committed_input_evidence_tx(
                tx,
                &scope,
                &[
                    CanonicalInputEvidence::Message(source.clone()),
                    CanonicalInputEvidence::Turn(turn.clone()),
                ],
            )?;
            let start = DispatchMemoryStart::new(
                EpisodeMemoryKey {
                    agent_id: scope.agent_id.clone(),
                    identity_incarnation: scope.identity_incarnation,
                    actual_dispatch_turn_id: turn.turn_id.clone(),
                },
                EpisodeMemoryInvocation {
                    message_id: source.id.clone(),
                    turn_index: 1,
                },
                &source,
                ClosureDecision {
                    outcome: ClosureOutcome::Completed,
                    waiting_reason: None,
                    work_signal: None,
                    runtime_posture: RuntimePosture::Awake,
                    evidence: vec![],
                },
                state.working_memory,
            )?;
            Ok((start, source, turn))
        })?;
        let state = host
            .runtime_db()
            .agent_states()
            .latest(&scope.agent_id)?
            .unwrap();
        let prepared = PreparedInputTransition::posture(
            scope.clone(),
            "host-startup-original-start".into(),
            at,
            AgentPostureTransitionCommand {
                agent_id: scope.agent_id.clone(),
                expected_incarnation: Some(scope.identity_incarnation),
                agent_state: AgentStateMutation {
                    expected: Some(Box::new(state.clone())),
                    record: Box::new(state),
                },
                audit_events: vec![],
                fault: None,
            },
            Some(turn),
        )?
        .with_dispatch_memory(DispatchMemoryIntent::Started {
            start: Box::new(start.clone()),
        })?;
        host.runtime_db()
            .transitions_in_scope(&scope)
            .commit_prepared_transition(&prepared)?;
        if !with_execution_attempt {
            return Ok(DispatchMemoryBinding::from_start(&start));
        }
        host.runtime_db().transaction(|tx| {
            let authority = protocol::authority_fences_tx(tx, &scope.agent_id)?;
            let sequence = source.message_seq.unwrap();
            let attempt = ExecutionAttempt {
                input_projection: None,
                attempt_id: format!("activation:message:{}", source.id),
                agent_id: scope.agent_id.clone(),
                source_message_id: Some(source.id.clone()),
                source: ExecutionSource {
                    identity: ExecutionSourceIdentity::QueueMessage {
                        message_id: source.id.clone(),
                    },
                    generation: sequence,
                },
                binding: ExecutionBinding::AgentLifecycle {
                    agent_id: scope.agent_id.clone(),
                },
                provenance: ExecutionProvenance {
                    origin: ExecutionOrigin::Operator,
                    trust: ExecutionTrust::OperatorInstruction,
                    priority: ExecutionPriority::Normal,
                    correlation_id: None,
                    causation_id: None,
                },
                admitted_fences: AdmittedFences {
                    source_revision: sequence,
                    work_item_source_revision: None,
                    work_item_generation: None,
                    rejoin: None,
                    agent_control_revision: authority.agent_control_revision,
                    host_registry_revision: authority.host_registry_revision,
                },
                state: ExecutionAttemptState::Open,
                run_id: Some("host-startup-original-run".into()),
                turn_id: Some(start.key().actual_dispatch_turn_id.clone()),
                recovery_of_attempt_id: None,
                terminal_outcome_id: None,
                admitted_at: at.to_rfc3339(),
                terminal_at: None,
            };
            let commands = [ExecutionProtocolCommand::Admit(Box::new(AdmitExecution {
                attempt,
            }))];
            let prepared = protocol::validate_execution_commands_tx(
                tx,
                &scope.agent_id,
                Some(&ExecutionProtocolState::empty(&scope.agent_id)),
                &commands,
                &[],
                &[],
                &[],
            )?;
            let (_, actual) =
                protocol::persist_execution_commands_with_touched_facts_tx(tx, prepared)?;
            register_committed_input_evidence_tx(tx, &scope, &actual)?;
            Ok(())
        })?;
        Ok(DispatchMemoryBinding::from_start(&start))
    }

    #[tokio::test]
    async fn startup_finishes_started_dispatch_with_no_execution_attempt() -> Result<()> {
        let (_home, host) = host()?;
        let binding = seed_started_dispatch_with_attempt(&host, false)?;
        let db = host.runtime_db();
        let agent_id = &binding.scope().agent_id;
        let turn_id = &binding.key().actual_dispatch_turn_id;
        let message_id = &binding.invocation().message_id;
        let read = || -> Result<(String, Option<String>, String, usize, usize)> {
            Ok(db.connection()?.query_row(
                "SELECT c.state, t.terminal_kind, q.status,
                        (SELECT COUNT(*) FROM execution_protocol_attempts WHERE agent_id = ?1),
                        (SELECT COUNT(*) FROM episode_memory_results WHERE agent_id = ?1)
                 FROM dispatch_memory_checkpoints c
                 JOIN turn_records t ON t.agent_id = c.agent_id AND t.turn_id = c.turn_id
                 JOIN queue_entries q ON q.agent_id = c.agent_id AND q.message_id = ?3
                 WHERE c.agent_id = ?1 AND c.turn_id = ?2",
                params![agent_id, turn_id, message_id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )?)
        };
        assert_eq!(read()?, ("started".into(), None, "dequeued".into(), 0, 0));

        let admission = AcceptedStartupRecovery {
            host: Arc::downgrade(&host.inner),
        };
        let report = host
            .recover_startup_dispatch_memory_inner(&admission, None)
            .await?;
        assert_eq!(report.interrupted_execution_attempts, 0);
        assert_eq!(report.orphaned_claim_turns, 1);
        assert!(report.recovered_queue_agent_ids.contains(agent_id));
        assert_eq!(
            read()?,
            (
                "done".into(),
                Some("interrupted".into()),
                "interrupted".into(),
                0,
                1,
            ),
        );
        Ok(())
    }

    #[derive(Clone, Copy, Debug)]
    enum OfflineZeroAttemptEntry {
        TurnSettlement,
        SchedulerRecovery,
    }

    #[derive(Clone, Copy, Debug)]
    enum OfflineZeroAttemptShape {
        Historical,
        InFlight,
        ForeignBinding,
        ReceiptMismatch,
    }

    #[tokio::test]
    async fn offline_zero_attempt_repairs_and_refusals() -> Result<()> {
        use crate::runtime::{
            apply_scheduler_recovery_plan_with_maintenance, scheduler_recovery_report,
            SchedulerRecoveryBackupPolicy,
        };
        use crate::runtime_db::{OfflineInputMaintenance, RuntimeDbLock};
        use crate::storage::AppStorage;

        for entry in [
            OfflineZeroAttemptEntry::TurnSettlement,
            OfflineZeroAttemptEntry::SchedulerRecovery,
        ] {
            for shape in [
                OfflineZeroAttemptShape::Historical,
                OfflineZeroAttemptShape::InFlight,
                OfflineZeroAttemptShape::ForeignBinding,
                OfflineZeroAttemptShape::ReceiptMismatch,
            ] {
                let (home, host) = host()?;
                let binding = seed_started_dispatch_with_attempt(&host, false)?;
                let key = binding.key();
                let agent_id = &key.agent_id;
                let turn_id = &key.actual_dispatch_turn_id;
                let message_id = &binding.invocation().message_id;
                let config = host.config().clone();
                let state = host.runtime_db().agent_states().latest(agent_id)?.unwrap();
                host.runtime_db().transaction(|tx| {
                    match shape {
                        OfflineZeroAttemptShape::InFlight => {}
                        OfflineZeroAttemptShape::ForeignBinding => {
                            // Idle cleanup of a newer dispatch moved the durable
                            // pointers on; this orphan stays manual review.
                            let mut residual = state.clone();
                            residual.status = AgentStatus::AwakeIdle;
                            residual.current_run_id = None;
                            residual.current_turn_id = Some("host-startup-newer-turn".into());
                            residual.current_execution_binding = Some(WorkItemExecutionBinding {
                                activation_id: None,
                                admission_provenance: None,
                                source_message_id: "host-startup-newer-source".into(),
                                turn_id: "host-startup-newer-turn".into(),
                                owner: None,
                                work_item_id: None,
                                claimed_work_revision: None,
                            });
                            upsert_agent_state_tx(tx, &residual)?;
                        }
                        _ => {
                            // Real post-settlement residue: the idle projection
                            // cleared the run pointer while the historical
                            // turn and execution binding stayed populated.
                            let mut residual = state.clone();
                            residual.status = AgentStatus::AwakeIdle;
                            residual.current_run_id = None;
                            upsert_agent_state_tx(tx, &residual)?;
                        }
                    }
                    if matches!(shape, OfflineZeroAttemptShape::ReceiptMismatch) {
                        tx.execute(
                            "INSERT INTO episode_memory_results
                             (agent_id, identity_incarnation, turn_id, phase_version,
                              command_digest, invocation_json, result_json, committed_at)
                             VALUES (?1, ?2, ?3, ?4, 'inconsistent', '{}', '{}', ?5)",
                            params![
                                agent_id,
                                key.identity_incarnation,
                                turn_id,
                                crate::runtime_db::episode_memory::EPISODE_MEMORY_PHASE,
                                Utc::now().to_rfc3339()
                            ],
                        )?;
                    }
                    Ok(())
                })?;
                drop(host);

                let db_path = config.runtime_db_path();
                let db_lock_path = config.runtime_db_lock_path();
                let maintenance_path = config.runtime_db_maintenance_lock_path();
                let lease = RuntimeDbLock::try_lock(&maintenance_path)?;
                let (db, applied, refusal) = match entry {
                    OfflineZeroAttemptEntry::TurnSettlement => {
                        let plan = home.path().join("offline-turn-settlement.json");
                        let report = RuntimeDb::prepare_turn_settlement_repair_read_only(
                            &db_path,
                            Some(&plan),
                            Some(agent_id),
                            Some(turn_id),
                            10,
                            |_| {},
                        )?;
                        let db =
                            RuntimeDb::open_for_turn_settlement_repair(&db_path, &db_lock_path)?;
                        let maintenance =
                            OfflineInputMaintenance::for_database(&db, &lease, &maintenance_path)?;
                        let applied = db.apply_turn_settlement_repair_plan_with_maintenance(
                            &plan,
                            None,
                            10,
                            |_| {},
                            &maintenance,
                        )?;
                        if matches!(shape, OfflineZeroAttemptShape::Historical) {
                            let replay = db.apply_turn_settlement_repair_plan_with_maintenance(
                                &plan,
                                None,
                                10,
                                |_| {},
                                &maintenance,
                            )?;
                            assert_eq!(replay.repaired_turns, 0);
                            assert_eq!(replay.already_settled_turns, 1);
                        }
                        (
                            db,
                            applied.repaired_turns,
                            report
                                .diagnostics
                                .into_iter()
                                .find(|row| row.status != "repairable")
                                .map(|row| row.reason),
                        )
                    }
                    OfflineZeroAttemptEntry::SchedulerRecovery => {
                        let db = RuntimeDb::open_for_scheduler_recovery(&db_path, &db_lock_path)?;
                        let storage = AppStorage::new_for_agent(
                            config.agent_root_dir().join(agent_id),
                            agent_id.clone(),
                            db.clone(),
                        )?;
                        let maintenance =
                            OfflineInputMaintenance::for_database(&db, &lease, &maintenance_path)?;
                        let report = scheduler_recovery_report(&storage, &db, agent_id)?;
                        let refusal = report
                            .candidates
                            .iter()
                            .find(|row| &row.message_id == message_id && !row.eligible)
                            .map(|row| row.reason.clone());
                        let (applied, _) = apply_scheduler_recovery_plan_with_maintenance(
                            &storage,
                            &db,
                            agent_id,
                            &report,
                            SchedulerRecoveryBackupPolicy::SkipApproved,
                            &maintenance,
                        )?;
                        if matches!(shape, OfflineZeroAttemptShape::Historical) {
                            let (replayed, _) = apply_scheduler_recovery_plan_with_maintenance(
                                &storage,
                                &db,
                                agent_id,
                                &report,
                                SchedulerRecoveryBackupPolicy::SkipApproved,
                                &maintenance,
                            )?;
                            assert_eq!(replayed, 0);
                        }
                        (db, applied, refusal)
                    }
                };
                let (checkpoint, terminal, queue, attempts, receipts): (
                    String, Option<String>, String, usize, usize,
                ) = db.connection()?.query_row(
                    "SELECT c.state, t.terminal_kind, q.status,
                            (SELECT COUNT(*) FROM execution_protocol_attempts WHERE agent_id = ?1),
                            (SELECT COUNT(*) FROM episode_memory_results WHERE agent_id = ?1 AND turn_id = ?2)
                     FROM dispatch_memory_checkpoints c
                     JOIN turn_records t ON t.agent_id = c.agent_id AND t.turn_id = c.turn_id
                     JOIN queue_entries q ON q.agent_id = c.agent_id AND q.message_id = ?3
                     WHERE c.agent_id = ?1 AND c.turn_id = ?2",
                    params![agent_id, turn_id, message_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
                )?;
                assert_eq!(attempts, 0, "{entry:?} {shape:?}");
                match shape {
                    OfflineZeroAttemptShape::Historical => {
                        assert_eq!(applied, 1, "{entry:?} refused: {refusal:?}");
                        assert_eq!(checkpoint, "done");
                        assert_eq!(terminal.as_deref(), Some("interrupted"));
                        assert_eq!(queue, "interrupted");
                        assert_eq!(receipts, 1);
                        drop(db);
                        drop(lease);
                        let restarted = RuntimeHost::new_with_provider(
                            config.as_ref().clone(),
                            Arc::new(StubProvider::new("done")),
                        )?;
                        let admission = AcceptedStartupRecovery {
                            host: Arc::downgrade(&restarted.inner),
                        };
                        let report = restarted
                            .recover_startup_dispatch_memory_inner(&admission, None)
                            .await?;
                        assert_eq!(report.interrupted_execution_attempts, 0);
                        let after_restart: usize = restarted.runtime_db().connection()?.query_row(
                            "SELECT count(*) FROM episode_memory_results WHERE agent_id=?1 AND turn_id=?2",
                            params![agent_id, turn_id],
                            |row| row.get(0),
                        )?;
                        assert_eq!(after_restart, 1, "{entry:?} duplicated the receipt");
                    }
                    _ => {
                        let refusal = refusal.context("expected an offline repair refusal")?;
                        let reason = match shape {
                            OfflineZeroAttemptShape::InFlight
                            | OfflineZeroAttemptShape::ForeignBinding => "in-flight",
                            _ => "receipt",
                        };
                        assert!(refusal.contains(reason), "{entry:?} {shape:?}: {refusal}");
                        assert_eq!(applied, 0);
                        assert_eq!(checkpoint, "started");
                        assert_eq!(terminal, None);
                        assert_eq!(queue, "dequeued");
                        assert_eq!(
                            receipts,
                            usize::from(matches!(shape, OfflineZeroAttemptShape::ReceiptMismatch))
                        );
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn started_checkpoint_with_open_attempt_keeps_attempt_repair() -> Result<()> {
        use crate::runtime_db::{OfflineInputMaintenance, RuntimeDbLock};
        use crate::types::{AuthorityClass, ToolExecutionRecord, ToolExecutionStatus};

        let (home, host) = host()?;
        let binding = seed_started_dispatch_with_attempt(&host, true)?;
        let key = binding.key();
        let agent_id = &key.agent_id;
        let turn_id = &key.actual_dispatch_turn_id;
        let message_id = &binding.invocation().message_id;
        // The mainline attempt inspector requires exactly one successful
        // terminal intent tool and no durable wait evidence.
        let now = chrono::Utc::now();
        host.runtime_db()
            .evidence()
            .append_tool_execution(&ToolExecutionRecord {
                id: "tool-wait-started-open-attempt".into(),
                agent_id: agent_id.clone(),
                work_item_id: None,
                turn_index: 1,
                turn_id: Some(turn_id.clone()),
                tool_name: "WaitFor".into(),
                created_at: now,
                completed_at: Some(now),
                duration_ms: 1,
                authority_class: AuthorityClass::RuntimeInstruction,
                status: ToolExecutionStatus::Success,
                input: serde_json::json!({ "wake": "external" }),
                output: serde_json::json!({
                    "envelope": {
                        "tool_name": "WaitFor",
                        "status": "success",
                        "result": { "wait_condition": { "id": "wait-started-open-attempt" } }
                    },
                    "is_error": false,
                    "should_sleep": true,
                    "sleep_duration_ms": null,
                    "error": null
                }),
                summary: "prepared external wait".into(),
                call_binding: None,
                invocation_surface: None,
            })?;
        let config = host.config().clone();
        drop(host);

        let db_path = config.runtime_db_path();
        let db_lock_path = config.runtime_db_lock_path();
        let maintenance_path = config.runtime_db_maintenance_lock_path();
        let lease = RuntimeDbLock::try_lock(&maintenance_path)?;
        let plan_path = home
            .path()
            .join("offline-turn-settlement-open-attempt.json");
        let audit = RuntimeDb::prepare_turn_settlement_repair_read_only(
            &db_path,
            Some(&plan_path),
            Some(agent_id),
            Some(turn_id),
            10,
            |_| {},
        )?;
        assert_eq!(audit.scanned_turns, 1);
        assert_eq!(audit.skipped_turns, 0);
        assert_eq!(audit.repairable_turns, 1);
        assert_eq!(
            audit.diagnostics.first().map(|row| row.reason.as_str()),
            Some("unique orphaned terminal settlement evidence"),
            "attempt-bearing turns must keep the snapshot/attempt repair path"
        );
        let db = RuntimeDb::open_for_turn_settlement_repair(&db_path, &db_lock_path)?;
        let maintenance = OfflineInputMaintenance::for_database(&db, &lease, &maintenance_path)?;
        let applied = db.apply_turn_settlement_repair_plan_with_maintenance(
            &plan_path,
            None,
            10,
            |_| {},
            &maintenance,
        )?;
        assert_eq!(applied.repaired_turns, 1);
        // The attempt path settles the execution facts; the started dispatch
        // checkpoint stays for startup memory recovery, which requires the
        // canonically interrupted Turn this repair just wrote.
        let (checkpoint, terminal, queue, attempt_state): (String, Option<String>, String, String) =
            db.connection()?.query_row(
                "SELECT c.state, t.terminal_kind, q.status,
                    (SELECT lifecycle_state FROM execution_protocol_attempts
                     WHERE agent_id = c.agent_id
                       AND json_extract(payload_json, '$.turn_id') = c.turn_id)
             FROM dispatch_memory_checkpoints c
             JOIN turn_records t ON t.agent_id = c.agent_id AND t.turn_id = c.turn_id
             JOIN queue_entries q ON q.agent_id = c.agent_id AND q.message_id = ?3
             WHERE c.agent_id = ?1 AND c.turn_id = ?2",
                params![agent_id, turn_id, message_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?;
        assert_eq!(checkpoint, "started");
        assert_eq!(terminal.as_deref(), Some("interrupted"));
        assert_eq!(queue, "interrupted");
        assert_eq!(attempt_state, "interrupted");
        Ok(())
    }

    #[tokio::test]
    async fn startup_interrupt_posture_finish_survive_restart_without_volatile_activation_report(
    ) -> Result<()> {
        let (_home, host) = host()?;
        let binding = seed_started_dispatch(&host)?;
        let admission = AcceptedStartupRecovery {
            host: Arc::downgrade(&host.inner),
        };
        let report = host
            .recover_startup_dispatch_memory_inner(&admission, None)
            .await?;
        assert_eq!(report.interrupted_execution_attempts, 1);
        assert!(report
            .recovered_queue_agent_ids
            .contains(&binding.scope().agent_id));
        let state = host
            .runtime_db()
            .agent_states()
            .latest(&binding.scope().agent_id)?
            .unwrap();
        assert_eq!(state.status, AgentStatus::AwakeIdle);
        assert!(state.current_run_id.is_none());
        assert!(state.current_execution_binding.is_none());
        let checkpoint: String = host.runtime_db().connection()?.query_row(
            "SELECT state FROM dispatch_memory_checkpoints WHERE agent_id=?1 AND turn_id=?2",
            params![
                binding.scope().agent_id,
                binding.key().actual_dispatch_turn_id
            ],
            |r| r.get(0),
        )?;
        assert_eq!(checkpoint, "done");
        host.finish_startup_recovery_report();
        let config = host.config().as_ref().clone();
        drop(report);
        drop(host);
        let restarted =
            RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))?;
        assert!(restarted
            .runtime_db()
            .queue_entries()
            .recovery_candidate_agent_ids()?
            .contains(&binding.scope().agent_id));
        let admission = AcceptedStartupRecovery {
            host: Arc::downgrade(&restarted.inner),
        };
        let report = restarted
            .recover_startup_dispatch_memory_inner(&admission, None)
            .await?;
        assert_eq!(report.interrupted_execution_attempts, 0);
        let receipts: usize = restarted.runtime_db().connection()?.query_row(
            "SELECT count(*) FROM episode_memory_results WHERE agent_id=?1",
            [&binding.scope().agent_id],
            |r| r.get(0),
        )?;
        assert_eq!(receipts, 1, "original dispatch finishes memory once");
        Ok(())
    }

    #[tokio::test]
    async fn startup_finish_lost_ack_recovers_after_session_drop_without_erasing_global_report(
    ) -> Result<()> {
        interrupt_checkpoint(false).await
    }

    #[tokio::test]
    async fn startup_restart_after_posture_only_finishes_the_original_checkpoint() -> Result<()> {
        interrupt_checkpoint(true).await
    }

    async fn interrupt_checkpoint(stop_after_posture: bool) -> Result<()> {
        let (_home, host) = host()?;
        let binding = seed_started_dispatch(&host)?;
        let mut published = host.subscribe_events();
        let scope = binding.scope();
        let owner = host
            .inner
            .mutation_owners
            .current_owner(&scope.agent_id, scope.identity_incarnation)?;
        let mut reservations = MutationOwner::reserve_all(vec![owner.clone()]).await?;
        let handoff = host.inner.bootstrap_handoff_lock.lock().await;
        {
            let mut lease = host.inner.runtime_db_maintenance_lock.lock().unwrap();
            *lease = Some(crate::runtime_db::RuntimeDbLock::try_lock(
                host.config().runtime_db_maintenance_lock_path(),
            )?);
            let capability = ExclusiveStartupInputRecovery::for_pre_activation_host(
                host.runtime_db(),
                lease.as_ref().unwrap(),
                &host.config().runtime_db_maintenance_lock_path(),
                &handoff,
            )?;
            let session = StartupEndedMemorySession::new(host.runtime_db(), &capability)?;
            let cold = host.startup_identity_facts(&reservations, false)?;
            MutationReservation::begin_all(&mut reservations, "actual-global-interrupt".into())?;
            let input_scopes = host
                .runtime_db()
                .startup_input_recovery_scopes(&[scope.agent_id.clone()])?;
            let committed = host
                .runtime_db()
                .recover_interrupted_runtime_state_at_startup_in_scopes(
                    &input_scopes,
                    &capability,
                )?;
            MutationReservation::committed_all(&mut reservations, metadata_commits(cold.facts))?;
            host.inner
                .startup_recovery_report
                .lock()
                .unwrap()
                .merge(committed.report)?;
            host.publish_startup_cold_phase(&mut reservations)?;
            let selected = host
                .select_startup_checkpoint(
                    &CheckpointAddress {
                        scope: scope.clone(),
                        turn_id: binding.key().actual_dispatch_turn_id.clone(),
                        source_message_id: binding.invocation().message_id.clone(),
                        turn_index: binding.invocation().turn_index,
                    },
                    &session,
                )?
                .unwrap();
            let mut cleared = selected.state.clone();
            cleared.current_run_id = None;
            cleared.current_turn_id = None;
            cleared.current_execution_binding = None;
            cleared.status = AgentStatus::AwakeIdle;
            let posture = PreparedInputTransition::posture(
                scope.clone(),
                "startup-before-finish".into(),
                Utc::now(),
                AgentPostureTransitionCommand {
                    agent_id: scope.agent_id.clone(),
                    expected_incarnation: Some(scope.identity_incarnation),
                    agent_state: AgentStateMutation {
                        expected: Some(Box::new(selected.state)),
                        record: Box::new(cleared),
                    },
                    audit_events: vec![],
                    fault: None,
                },
                None,
            )?;
            let request = WorkDomainLoadRequest {
                capture: WorkCaptureRequest::current(),
                record_limit: 512,
                byte_limit: 64 * 1024 * 1024,
            };
            let actual = host
                .commit_startup_phase(&mut reservations, &posture, &selected.identity, &request)?
                .unwrap();
            if stop_after_posture {
                drop(session);
                drop(lease);
                drop(handoff);
                drop(reservations);
                let config = host.config().as_ref().clone();
                drop(host);
                let restarted =
                    RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))?;
                let admission = AcceptedStartupRecovery {
                    host: Arc::downgrade(&restarted.inner),
                };
                let connection = restarted.runtime_db().connection()?;
                let counts = || {
                    connection.query_row(
                        "SELECT (SELECT count(*) FROM input_mutation_receipts),
                         (SELECT count(*) FROM episode_memory_results WHERE agent_id=?1),
                         (SELECT state FROM dispatch_memory_checkpoints WHERE agent_id=?1 AND turn_id=?2)",
                        params![scope.agent_id, binding.key().actual_dispatch_turn_id],
                        |r| Ok((r.get::<_,usize>(0)?, r.get::<_,usize>(1)?, r.get::<_,String>(2)?)),
                    )
                };
                let (before, results, checkpoint) = counts()?;
                assert_eq!(results, 0);
                assert_ne!(checkpoint, "done");
                for _ in 0..2 {
                    let report = restarted
                        .recover_startup_dispatch_memory_inner(&admission, None)
                        .await?;
                    assert_eq!(report.interrupted_execution_attempts, 0);
                    assert_eq!(counts()?, (before + 1, 1, "done".into()));
                    restarted.finish_startup_recovery_report();
                }
                return Ok(());
            }
            let frozen = frozen_memory();
            let audit_event_id = frozen.audit_event_id.clone();
            let finish = PreparedInputTransition::terminal(
                scope.clone(),
                "startup-actual-finish-lost-ack".into(),
                Utc::now(),
                TurnTerminalTransitionCommand {
                    agent_id: scope.agent_id.clone(),
                    agent_state: AgentStateMutation {
                        expected: Some(Box::new(actual.clone())),
                        record: Box::new(actual),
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
                    frozen,
                },
                EndedDispatchAuthorization::from_startup(selected.authorization),
            )?;
            let witness = phase_witness(&finish)?;
            host.register_startup_phase(&scope, &witness)?;
            MutationReservation::begin_all_with_witness(
                &mut reservations,
                finish.descriptor().command_nonce().into(),
                witness.clone(),
            )?;
            let execution = host
                .runtime_db()
                .transitions_in_scope(&scope)
                .commit_prepared_transition_with_work_request_and_memory_budget(
                    &finish,
                    &request,
                    &host.inner.input_evidence_budget,
                    &crate::runtime_db::task_snapshot::TaskDomainLoadRequest {
                        recovery_at: None,
                        query: Default::default(),
                        capture: crate::runtime::resident_task::TaskCaptureRequest::current(),
                        record_limit: request.record_limit,
                        byte_limit: request.byte_limit,
                    },
                )?;
            let InputMutationExecution::Committed { value, .. } = &execution else {
                panic!("original startup Finish must commit");
            };
            let event = value
                .effects
                .audit_events
                .iter()
                .find(|event| event.id == audit_event_id)
                .context("original Memory Audit ACK")?;
            let body = value
                .effects
                .current_read_writes
                .as_ref()
                .context("original Current ACK")?
                .record(&(
                    crate::runtime_db::current_read_writes::CurrentFamily::Event,
                    event.id.clone(),
                ))
                .context("Current Memory Event")?;
            let crate::runtime_db::current_read_writes::CurrentRecord::Event(current) =
                body.record()
            else {
                panic!("expected Event");
            };
            assert!(std::ptr::eq::<crate::types::AuditEvent>(
                &**event, &**current
            ));
            drop(execution);
            let revision: u64 = host.runtime_db().connection()?.query_row(
                "SELECT current_read_revision FROM audit_events WHERE agent_id=?1 AND identity_incarnation=?2 AND audit_event_id=?3",
                params![scope.agent_id, scope.identity_incarnation, audit_event_id],
                |row| row.get(0),
            )?;
            assert!(revision > 0);
            witness.finish_original_attempt();
            // Actual Finish ACK was lost. Session goes away, but the original
            // immutable whole receipt is sufficient for this phase's recovery.
        }
        drop(handoff);
        drop(reservations);
        assert!(owner.capture().is_err());
        assert_eq!(
            host.inner
                .startup_recovery_report
                .lock()
                .unwrap()
                .report
                .interrupted_execution_attempts,
            1
        );
        let reservations = host
            .reserve_startup_phase_scopes(
                &[(scope.agent_id.clone(), scope.identity_incarnation)],
                None,
            )
            .await?;
        assert!(reservations[0].recovery()?.is_none());
        assert!(reservations[0].capture_ready_snapshot()?.is_none());
        let retained = host.inner.startup_recovery_report.lock().unwrap();
        assert!(retained.phases.is_empty());
        assert_eq!(retained.report.interrupted_execution_attempts, 1);
        drop(retained);
        drop(reservations);
        let checkpoint: String = host.runtime_db().connection()?.query_row(
            "SELECT state FROM dispatch_memory_checkpoints WHERE agent_id=?1 AND turn_id=?2",
            params![scope.agent_id, binding.key().actual_dispatch_turn_id],
            |r| r.get(0),
        )?;
        assert_eq!(checkpoint, "done");
        let receipts: usize = host.runtime_db().connection()?.query_row(
            "SELECT count(*) FROM episode_memory_results WHERE agent_id=?1",
            [&scope.agent_id],
            |r| r.get(0),
        )?;
        assert_eq!(receipts, 1);
        assert_original_memory_notifications_once(&host, &mut published).await?;
        let again = host
            .reserve_startup_phase_scopes(
                &[(scope.agent_id.clone(), scope.identity_incarnation)],
                None,
            )
            .await?;
        drop(again);
        assert!(
            published.try_recv().is_err(),
            "resolved original notifications cannot fire again"
        );
        assert!(tokio::time::timeout(
            std::time::Duration::from_millis(10),
            host.inner.memory_index_notify.notified()
        )
        .await
        .is_err());
        Ok(())
    }

    async fn assert_original_memory_notifications_once(
        host: &RuntimeHost,
        published: &mut tokio::sync::broadcast::Receiver<PublishedAuditEvent>,
    ) -> Result<()> {
        let mut original = Vec::new();
        while let Ok(event) = published.try_recv() {
            if event.event.kind == "episode_memory_finalized" {
                original.push(event.event);
            }
        }
        assert_eq!(
            original.len(),
            1,
            "original D1 audit must be published exactly once"
        );
        let (agent_id, payload): (String, String) = host.runtime_db().connection()?.query_row(
            "SELECT agent_id, data_json FROM audit_events WHERE audit_event_id=?1",
            [&original[0].id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(original[0].data["agent_id"], agent_id);
        let actual: crate::types::AuditEvent = serde_json::from_str(&payload)?;
        assert_eq!(
            original[0], actual,
            "publication must preserve allocated original id/seq/epoch"
        );
        tokio::time::timeout(
            std::time::Duration::from_millis(100),
            host.inner.memory_index_notify.notified(),
        )
        .await
        .context("original D1 index notification missing")?;
        Ok(())
    }

    #[tokio::test]
    async fn startup_phase_storage_replay_never_reissues_original_notifications() -> Result<()> {
        let (_home, host) = host()?;
        let scope = scope(&host)?;
        host.runtime_db()
            .agent_states()
            .upsert_for_fixture(&AgentState::new(&scope.agent_id))?;
        let _owner = state_only_root(&host, &scope).await?;
        let prepared = posture(&host, &scope, "startup-observed-replay")?;
        let first = host
            .runtime_db()
            .transitions_in_scope(&scope)
            .commit_prepared_transition(&prepared)?;
        let InputMutationExecution::Committed { receipt, .. } = first else {
            anyhow::bail!("first phase must commit");
        };
        assert!(!receipt.outcome.scopes[0].audit_events.is_empty());
        let mut published = host.subscribe_events();
        {
            let mut reservations = host
                .reserve_startup_phase_scopes(
                    &[(scope.agent_id.clone(), scope.identity_incarnation)],
                    None,
                )
                .await?;
            let witness = phase_witness(&prepared)?;
            host.register_startup_phase(&scope, &witness)?;
            MutationReservation::begin_all_with_witness(
                &mut reservations,
                prepared.descriptor().command_nonce().into(),
                witness.clone(),
            )?;
            let replay = host
                .runtime_db()
                .transitions_in_scope(&scope)
                .commit_prepared_transition(&prepared)?;
            assert!(matches!(replay, InputMutationExecution::Replayed { .. }));
            witness.mark_input_storage_replayed()?;
            witness.finish_original_attempt();
            // Lose the typed replay ACK; the shared observation still fences
            // historical event responsibility in the fresh original resolver.
        }
        let reservations = host
            .reserve_startup_phase_scopes(
                &[(scope.agent_id.clone(), scope.identity_incarnation)],
                None,
            )
            .await?;
        assert!(reservations[0].recovery()?.is_none());
        drop(reservations);
        let replay = host
            .runtime_db()
            .transitions_in_scope(&scope)
            .commit_prepared_transition(&prepared)?;
        assert!(matches!(replay, InputMutationExecution::Replayed { .. }));
        for event in &receipt.outcome.scopes[0].audit_events {
            let count: usize = host.runtime_db().connection()?.query_row(
                "SELECT COUNT(*) FROM audit_events WHERE audit_event_id=?1",
                [&event.id],
                |row| row.get(0),
            )?;
            assert_eq!(count, 1);
        }
        assert!(published.try_recv().is_err());
        assert!(tokio::time::timeout(
            std::time::Duration::from_millis(10),
            host.inner.memory_index_notify.notified()
        )
        .await
        .is_err());
        Ok(())
    }

    #[tokio::test]
    async fn startup_memory_finish_keeps_stopped_owner_unactivated() -> Result<()> {
        let (_home, host) = host()?;
        let binding = seed_started_dispatch(&host)?;
        let mut published = host.subscribe_events();
        let scope = binding.scope();
        let before = host
            .runtime_db()
            .agent_states()
            .latest(&scope.agent_id)?
            .unwrap();
        let mut stopped = before.clone();
        stopped.status = AgentStatus::Stopped;
        stopped.current_run_id = None;
        stopped.current_turn_id = None;
        stopped.current_execution_binding = None;
        host.runtime_db()
            .transitions_in_scope(&scope)
            .commit_agent_posture(&AgentPostureTransitionCommand {
                agent_id: scope.agent_id.clone(),
                expected_incarnation: Some(scope.identity_incarnation),
                agent_state: AgentStateMutation {
                    expected: Some(Box::new(before)),
                    record: Box::new(stopped),
                },
                audit_events: vec![],
                fault: None,
            })?;
        host.recover_orphaned_queue_claims_at_startup().await?;
        assert_eq!(
            host.runtime_db()
                .agent_states()
                .latest(&scope.agent_id)?
                .unwrap()
                .status,
            AgentStatus::Stopped
        );
        let registry = host.inner.runtimes.read().await;
        assert!(!registry.ever_activated);
        assert!(registry.agents.is_empty());
        drop(registry);
        let checkpoint: String = host.runtime_db().connection()?.query_row(
            "SELECT state FROM dispatch_memory_checkpoints WHERE agent_id=?1 AND turn_id=?2",
            params![scope.agent_id, binding.key().actual_dispatch_turn_id],
            |r| r.get(0),
        )?;
        assert_eq!(checkpoint, "done");
        assert_original_memory_notifications_once(&host, &mut published).await?;
        Ok(())
    }

    struct CaptureLogWriter(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for CaptureLogWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn seed_started_dispatch_for_agent(
        host: &RuntimeHost,
        agent_id: &str,
        suffix: &str,
    ) -> Result<DispatchMemoryBinding> {
        use crate::domain::execution_protocol::*;
        use crate::runtime_db::transitions::execution_protocol_repository as protocol;
        let identity =
            if let Some(existing) = host.runtime_db().agent_identities().latest(agent_id)? {
                existing
            } else {
                let record = AgentIdentityRecord::new(
                    agent_id,
                    AgentKind::Named,
                    AgentVisibility::Public,
                    AgentOwnership::SelfOwned,
                    AgentProfilePreset::PublicNamed,
                    None,
                    None,
                );
                host.runtime_db()
                    .agent_identities()
                    .create_with_relations(&record, &Default::default())?;
                host.runtime_db()
                    .agent_identities()
                    .latest(agent_id)?
                    .expect("created peer identity")
            };
        let scope = InputEvidenceScope {
            agent_id: identity.agent_id,
            identity_incarnation: identity.incarnation,
        };
        let at: DateTime<Utc> = "2026-10-01T01:00:00Z".parse()?;
        let (start, source, turn) = host.runtime_db().transaction(|tx| {
            tx.execute_batch(DISPATCH_MEMORY_SCHEMA)?;
            let mut source = MessageEnvelope::new(
                &scope.agent_id,
                MessageKind::Control,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: format!("secret-body-{suffix}"),
                },
            );
            source.id = format!("host-startup-source-{suffix}");
            source.created_at = at;
            let (source, inserted) = append_message_tx(tx, &source)?;
            assert!(inserted);
            let mut turn =
                TurnRecord::new(&scope.agent_id, format!("host-startup-turn-{suffix}"), 1);
            turn.run_id = Some(format!("host-startup-run-{suffix}"));
            turn.created_at = at;
            turn.input_message_ids = vec![source.id.clone()];
            turn.trigger = Some(TurnTriggerSummary::from_message(&source));
            upsert_turn_record_tx(tx, &turn)?;
            let turn = committed_turn_record_tx(tx, &scope.agent_id, &turn.turn_id)?.record;
            let mut state = AgentState::new(&scope.agent_id);
            state.status = AgentStatus::AwakeRunning;
            state.turn_index = 1;
            state.current_turn_id = Some(turn.turn_id.clone());
            state.current_run_id = turn.run_id.clone();
            let baseline = crate::types::WorkingMemorySnapshot {
                objective: Some(format!("objective-{suffix}")),
                ..Default::default()
            };
            let mut builder =
                crate::types::ActiveEpisodeBuilder::new_with_start(&scope.agent_id, &baseline, 1);
            builder.id = format!("host-startup-episode-{suffix}");
            builder.started_at = at;
            builder.source_turn_ids = vec![turn.turn_id.clone()];
            state.working_memory.current_working_memory = baseline;
            state.working_memory.active_episode_id = Some(builder.id.clone());
            state.working_memory.active_episode_builder = Some(builder);
            state.current_execution_binding = Some(WorkItemExecutionBinding {
                activation_id: None,
                admission_provenance: None,
                source_message_id: source.id.clone(),
                turn_id: turn.turn_id.clone(),
                owner: None,
                work_item_id: None,
                claimed_work_revision: None,
            });
            upsert_agent_state_tx(tx, &state)?;
            upsert_queue_entry_tx(
                tx,
                &QueueEntryRecord {
                    message_id: source.id.clone(),
                    agent_id: scope.agent_id.clone(),
                    priority: source.priority.clone(),
                    status: QueueEntryStatus::Dequeued,
                    created_at: at,
                    updated_at: at,
                },
            )?;
            register_committed_input_evidence_tx(
                tx,
                &scope,
                &[
                    CanonicalInputEvidence::Message(source.clone()),
                    CanonicalInputEvidence::Turn(turn.clone()),
                ],
            )?;
            let start = DispatchMemoryStart::new(
                EpisodeMemoryKey {
                    agent_id: scope.agent_id.clone(),
                    identity_incarnation: scope.identity_incarnation,
                    actual_dispatch_turn_id: turn.turn_id.clone(),
                },
                EpisodeMemoryInvocation {
                    message_id: source.id.clone(),
                    turn_index: 1,
                },
                &source,
                ClosureDecision {
                    outcome: ClosureOutcome::Completed,
                    waiting_reason: None,
                    work_signal: None,
                    runtime_posture: RuntimePosture::Awake,
                    evidence: vec![],
                },
                state.working_memory,
            )?;
            Ok((start, source, turn))
        })?;
        let state = host
            .runtime_db()
            .agent_states()
            .latest(&scope.agent_id)?
            .unwrap();
        let prepared = PreparedInputTransition::posture(
            scope.clone(),
            format!("host-startup-start-{suffix}"),
            at,
            AgentPostureTransitionCommand {
                agent_id: scope.agent_id.clone(),
                expected_incarnation: Some(scope.identity_incarnation),
                agent_state: AgentStateMutation {
                    expected: Some(Box::new(state.clone())),
                    record: Box::new(state),
                },
                audit_events: vec![],
                fault: None,
            },
            Some(turn),
        )?
        .with_dispatch_memory(DispatchMemoryIntent::Started {
            start: Box::new(start.clone()),
        })?;
        host.runtime_db()
            .transitions_in_scope(&scope)
            .commit_prepared_transition(&prepared)?;
        host.runtime_db().transaction(|tx| {
            let authority = protocol::authority_fences_tx(tx, &scope.agent_id)?;
            let sequence = source.message_seq.unwrap();
            let attempt = ExecutionAttempt {
                input_projection: None,
                attempt_id: format!("activation:message:{}", source.id),
                agent_id: scope.agent_id.clone(),
                source_message_id: Some(source.id.clone()),
                source: ExecutionSource {
                    identity: ExecutionSourceIdentity::QueueMessage {
                        message_id: source.id.clone(),
                    },
                    generation: sequence,
                },
                binding: ExecutionBinding::AgentLifecycle {
                    agent_id: scope.agent_id.clone(),
                },
                provenance: ExecutionProvenance {
                    origin: ExecutionOrigin::Operator,
                    trust: ExecutionTrust::OperatorInstruction,
                    priority: ExecutionPriority::Normal,
                    correlation_id: None,
                    causation_id: None,
                },
                admitted_fences: AdmittedFences {
                    source_revision: sequence,
                    work_item_source_revision: None,
                    work_item_generation: None,
                    rejoin: None,
                    agent_control_revision: authority.agent_control_revision,
                    host_registry_revision: authority.host_registry_revision,
                },
                state: ExecutionAttemptState::Open,
                run_id: Some(format!("host-startup-run-{suffix}")),
                turn_id: Some(start.key().actual_dispatch_turn_id.clone()),
                recovery_of_attempt_id: None,
                terminal_outcome_id: None,
                admitted_at: at.to_rfc3339(),
                terminal_at: None,
            };
            let commands = [ExecutionProtocolCommand::Admit(Box::new(AdmitExecution {
                attempt,
            }))];
            let prepared = protocol::validate_execution_commands_tx(
                tx,
                &scope.agent_id,
                Some(&ExecutionProtocolState::empty(&scope.agent_id)),
                &commands,
                &[],
                &[],
                &[],
            )?;
            let (_, actual) =
                protocol::persist_execution_commands_with_touched_facts_tx(tx, prepared)?;
            register_committed_input_evidence_tx(tx, &scope, &actual)?;
            Ok(())
        })?;
        Ok(DispatchMemoryBinding::from_start(&start))
    }

    fn find_startup_line<'a>(logs: &'a str, phase: &str, state: &str) -> Option<&'a str> {
        logs.lines().find(|line| {
            line.contains(&format!("phase=\"{phase}\""))
                && line.contains(&format!("state=\"{state}\""))
        })
    }

    #[tokio::test(flavor = "current_thread")]
    async fn startup_checkpoint_settlement_no_checkpoint_distinguishes_unexecuted_from_zero_ms(
    ) -> Result<()> {
        let (_home, host) = host()?;
        let clock = crate::startup::ManualStartupClock::new();
        let obs =
            crate::startup::StartupObservation::with_id("startup-no-ckpt".into()).with_clock(clock);
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let writer_buf = buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(move || CaptureLogWriter(writer_buf.clone()))
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let (_report, summary) = host
            .durable_reconcile_for_fixture_with_observation(obs)
            .await?;
        drop(_guard);
        let logs = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();

        assert_eq!(summary.elapsed_ms, 0);
        assert_eq!(summary.attributed_ms, 0);
        assert_eq!(summary.counters.checkpoints, 0);
        assert_eq!(summary.counters.settled, 0);
        assert_eq!(summary.counters.skipped, 0);
        assert_eq!(summary.counters.failed, 0);
        assert_eq!(summary.counters.queue_entries_changed, 0);
        assert_eq!(summary.counters.max_item_ms, None);

        let discovery = find_startup_line(&logs, "startup_checkpoint_discovery", "counters")
            .expect("discovery executed in 0ms");
        assert!(
            discovery.contains("elapsed_ms=0") && discovery.contains("candidates=0"),
            "{discovery}"
        );
        let final_read = find_startup_line(&logs, "startup_checkpoint_final_read", "counters")
            .expect("final_read executed in 0ms");
        assert!(final_read.contains("elapsed_ms=0"), "{final_read}");
        assert!(
            find_startup_line(&logs, "startup_checkpoint_select", "finished").is_none(),
            "select must remain unexecuted with zero checkpoints:\n{logs}"
        );
        assert!(
            find_startup_line(&logs, "startup_checkpoint_finish", "finished").is_none(),
            "finish must remain unexecuted with zero checkpoints:\n{logs}"
        );
        let settlement = find_startup_line(&logs, "startup_checkpoint_settlement", "counters")
            .expect("settlement counters");
        assert!(
            settlement.contains("checkpoints=0")
                && settlement.contains("settled=0")
                && !settlement.contains("max_item_ms="),
            "{settlement}"
        );
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn startup_checkpoint_settlement_multi_checkpoint_tracks_cumulative_slowest_and_separates_counts(
    ) -> Result<()> {
        let (_home, host) = host()?;
        let default_agent = host.config().default_agent_id.clone();
        let _first = seed_started_dispatch_for_agent(&host, &default_agent, "one")?;
        let _second = seed_started_dispatch_for_agent(&host, "checkpoint-peer-02", "two")?;

        let clock = crate::startup::ManualStartupClock::new();
        let listener_clock = clock.clone();
        let select_seq = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let finish_seq = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let select_seq_l = select_seq.clone();
        let finish_seq_l = finish_seq.clone();
        let obs = crate::startup::StartupObservation::with_id("startup-multi-ckpt".into())
            .with_clock(clock)
            .with_phase_listener(Arc::new(move |phase, state| match (phase, state) {
                ("startup_checkpoint_settlement", "started") => listener_clock.advance_ms(2),
                ("startup_checkpoint_discovery", "started") => listener_clock.advance_ms(4),
                ("startup_checkpoint_select", "item") => {
                    let idx = select_seq_l.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    listener_clock.advance_ms(if idx == 0 { 3 } else { 9 });
                }
                ("startup_checkpoint_finish", "item") => {
                    let idx = finish_seq_l.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    listener_clock.advance_ms(if idx == 0 { 11 } else { 27 });
                }
                ("startup_checkpoint_final_read", "started") => listener_clock.advance_ms(6),
                ("startup_recovery_tx", "started") => listener_clock.advance_ms(5),
                _ => {}
            }));

        let buffer = Arc::new(Mutex::new(Vec::new()));
        let writer_buf = buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(move || CaptureLogWriter(writer_buf.clone()))
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        let (report, summary) = host
            .durable_reconcile_for_fixture_with_observation(obs)
            .await?;
        drop(_guard);
        let logs = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();

        assert_eq!(report.interrupted_turns, 2);
        assert_eq!(report.queue_entries_changed, 2);
        assert_eq!(summary.counters.checkpoints, 2);
        assert_eq!(summary.counters.settled, 2);
        assert_eq!(summary.counters.skipped, 0);
        assert_eq!(summary.counters.failed, 0);
        assert_eq!(summary.counters.queue_entries_changed, 2);
        assert_eq!(summary.counters.batches, 4);
        assert_eq!(summary.counters.write_tx_count, 4);
        assert_eq!(summary.counters.max_write_tx_ms, 27);
        assert_eq!(summary.counters.max_item_ms, Some(27));
        // durable_reconcile attributes direct children once: recovery_tx(5) + settlement(62) = 67.
        assert_eq!(summary.elapsed_ms, 67);
        assert_eq!(summary.attributed_ms, 67);

        // Select and finish must each emit once (stage-aggregated, never per-agent).
        let select_lines: Vec<_> = logs
            .lines()
            .filter(|l| {
                l.contains("phase=\"startup_checkpoint_select\"")
                    && l.contains("state=\"counters\"")
            })
            .collect();
        assert_eq!(select_lines.len(), 1, "{logs}");
        assert!(
            select_lines[0].contains("elapsed_ms=12")
                && select_lines[0].contains("candidates=2")
                && select_lines[0].contains("max_item_ms=9")
                && select_lines[0].contains("skipped=0")
                && select_lines[0].contains("failed=0"),
            "{}",
            select_lines[0]
        );

        let finish_lines: Vec<_> = logs
            .lines()
            .filter(|l| {
                l.contains("phase=\"startup_checkpoint_finish\"")
                    && l.contains("state=\"counters\"")
            })
            .collect();
        assert_eq!(finish_lines.len(), 1, "{logs}");
        assert!(
            finish_lines[0].contains("elapsed_ms=38")
                && finish_lines[0].contains("candidates=2")
                && finish_lines[0].contains("max_item_ms=27")
                && finish_lines[0].contains("settled=2")
                && finish_lines[0].contains("checkpoints=2")
                && finish_lines[0].contains("failed=0"),
            "{}",
            finish_lines[0]
        );

        let settlement = find_startup_line(&logs, "startup_checkpoint_settlement", "counters")
            .expect("settlement counters");
        assert!(
            settlement.contains("elapsed_ms=62")
                && settlement.contains("attributed_ms=60")
                && settlement.contains("unattributed_ms=2")
                && settlement.contains("candidates=2")
                && settlement.contains("settled=2")
                && settlement.contains("checkpoints=2"),
            "{settlement}"
        );

        // Never leak identities, turn IDs, or message bodies on holon::startup lines.
        for line in logs.lines().filter(|l| l.contains("holon::startup")) {
            assert!(
                !line.contains("agent_id=")
                    && !line.contains("checkpoint-peer-02")
                    && !line.contains("secret-body-")
                    && !line.contains("host-startup-turn-"),
                "startup log leaked sensitive/high-cardinality field: {line}"
            );
        }
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn startup_checkpoint_settlement_failures_locate_step_without_misrecording_success(
    ) -> Result<()> {
        // Case 1: second checkpoint fails during select after first checkpoint settles.
        {
            let (_home, host) = host()?;
            let default_agent = host.config().default_agent_id.clone();
            let _first = seed_started_dispatch_for_agent(&host, &default_agent, "ok-first")?;
            let second = seed_started_dispatch_for_agent(&host, "zz-fail-select", "bad-second")?;
            // Corrupt turn_index in the checkpoint inventory so select_startup_checkpoint fails.
            host.runtime_db().connection()?.execute(
                "UPDATE dispatch_memory_checkpoints SET turn_index = 999 WHERE agent_id = ?1 AND turn_id = ?2",
                params![second.scope().agent_id, second.key().actual_dispatch_turn_id],
            )?;

            let clock = crate::startup::ManualStartupClock::new();
            let listener_clock = clock.clone();
            let obs = crate::startup::StartupObservation::with_id("startup-fail-select".into())
                .with_clock(clock)
                .with_phase_listener(Arc::new(move |phase, state| {
                    if state == "item" && phase == "startup_checkpoint_select" {
                        listener_clock.advance_ms(4);
                    } else if state == "item" && phase == "startup_checkpoint_finish" {
                        listener_clock.advance_ms(7);
                    }
                }));

            let buffer = Arc::new(Mutex::new(Vec::new()));
            let writer_buf = buffer.clone();
            let subscriber = tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_writer(move || CaptureLogWriter(writer_buf.clone()))
                .finish();
            let _guard = tracing::subscriber::set_default(subscriber);
            let res = host
                .durable_reconcile_for_fixture_with_observation(obs)
                .await;
            drop(_guard);
            let logs = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
            assert!(res.is_err(), "corrupted checkpoint must fail select");

            let select_finished = find_startup_line(&logs, "startup_checkpoint_select", "finished")
                .expect("select finished");
            assert!(
                select_finished.contains("outcome=\"error\"")
                    && select_finished.contains("error_class=\"startup_checkpoint_select\""),
                "{select_finished}"
            );
            let select_counters = find_startup_line(&logs, "startup_checkpoint_select", "counters")
                .expect("select counters");
            assert!(
                select_counters.contains("candidates=2")
                    && select_counters.contains("failed=1")
                    && select_counters.contains("max_item_ms=4"),
                "{select_counters}"
            );
            // First item settled cleanly before second item failed; failed item is never counted as settled.
            let settlement_counters =
                find_startup_line(&logs, "startup_checkpoint_settlement", "counters")
                    .expect("settlement counters");
            assert!(
                settlement_counters.contains("candidates=2")
                    && settlement_counters.contains("failed=1")
                    && !settlement_counters.contains("settled=2"),
                "{settlement_counters}"
            );
            assert!(
                find_startup_line(&logs, "startup_checkpoint_final_read", "started").is_none(),
                "final_read must stay unexecuted after select failure:\n{logs}"
            );
            let settlement_finished =
                find_startup_line(&logs, "startup_checkpoint_settlement", "finished")
                    .expect("settlement finished");
            assert!(
                settlement_finished.contains("outcome=\"error\""),
                "{settlement_finished}"
            );
        }

        // Case 2: discovery fails on an orphan retired handoff; select/finish/final_read stay unexecuted.
        {
            let (_home, host) = host()?;
            let binding = seed_started_dispatch(&host)?;
            let digest = "0".repeat(64);
            host.runtime_db().connection()?.execute(
                "INSERT INTO dispatch_memory_retired_handoffs(
                    agent_id, identity_incarnation, turn_id, source_message_id, turn_index,
                    seed_digest, checkpoint_digest, control_command_id, control_digest,
                    run_id, runtime_lease_id, record_digest, payload_json
                 ) VALUES (?1, ?2, 'orphan-retired-turn', 'orphan-source', 1, ?3, ?3, 'cmd-orphan', ?3, 'run-orphan', 'lease-orphan', ?3, '{\"physical_stop\":{\"owner_epoch\":1}}')",
                params![
                    binding.scope().agent_id,
                    binding.scope().identity_incarnation,
                    digest
                ],
            )?;
            let obs = crate::startup::StartupObservation::with_id("startup-fail-disc".into())
                .with_clock(crate::startup::ManualStartupClock::new());
            let buffer = Arc::new(Mutex::new(Vec::new()));
            let writer_buf = buffer.clone();
            let subscriber = tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_writer(move || CaptureLogWriter(writer_buf.clone()))
                .finish();
            let _guard = tracing::subscriber::set_default(subscriber);
            let res = host
                .durable_reconcile_for_fixture_with_observation(obs)
                .await;
            drop(_guard);
            let logs = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
            assert!(res.is_err(), "orphan retired handoff must fail discovery");

            let discovery_finished =
                find_startup_line(&logs, "startup_checkpoint_discovery", "finished")
                    .expect("discovery finished");
            assert!(
                discovery_finished.contains("outcome=\"error\"")
                    && discovery_finished.contains("error_class=\"startup_checkpoint_discovery\""),
                "{discovery_finished}"
            );
            assert!(
                find_startup_line(&logs, "startup_checkpoint_select", "finished").is_none()
                    && find_startup_line(&logs, "startup_checkpoint_finish", "finished").is_none()
                    && find_startup_line(&logs, "startup_checkpoint_final_read", "started").is_none(),
                "downstream settlement stages must stay unexecuted after discovery failure:\n{logs}"
            );
        }

        // Case 3: finish fails on second checkpoint after first checkpoint settles.
        {
            let (_home, host) = host()?;
            let default_agent = host.config().default_agent_id.clone();
            let _first = seed_started_dispatch_for_agent(&host, &default_agent, "finish-ok")?;
            let second = seed_started_dispatch_for_agent(&host, "zz-fail-finish", "finish-bad")?;
            host.runtime_db().connection()?.execute_batch(&format!(
                "CREATE TRIGGER fail_second_checkpoint_finish
                 BEFORE UPDATE ON dispatch_memory_checkpoints
                 WHEN NEW.agent_id = '{}' AND NEW.state = 'done'
                 BEGIN
                     SELECT RAISE(ABORT, 'injected checkpoint finish failure');
                 END;",
                second.scope().agent_id
            ))?;

            let clock = crate::startup::ManualStartupClock::new();
            let listener_clock = clock.clone();
            let finish_seq = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let finish_seq_l = finish_seq.clone();
            let obs = crate::startup::StartupObservation::with_id("startup-fail-finish".into())
                .with_clock(clock)
                .with_phase_listener(Arc::new(move |phase, state| {
                    if state == "item" && phase == "startup_checkpoint_select" {
                        listener_clock.advance_ms(2);
                    } else if state == "item" && phase == "startup_checkpoint_finish" {
                        let idx = finish_seq_l.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        listener_clock.advance_ms(if idx == 0 { 5 } else { 13 });
                    }
                }));

            let buffer = Arc::new(Mutex::new(Vec::new()));
            let writer_buf = buffer.clone();
            let subscriber = tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_writer(move || CaptureLogWriter(writer_buf.clone()))
                .finish();
            let _guard = tracing::subscriber::set_default(subscriber);
            let res = host
                .durable_reconcile_for_fixture_with_observation(obs)
                .await;
            drop(_guard);
            let logs = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
            assert!(res.is_err(), "trigger must fail second checkpoint finish");

            let select_finished = find_startup_line(&logs, "startup_checkpoint_select", "finished")
                .expect("select finished");
            assert!(
                select_finished.contains("outcome=\"ok\""),
                "{select_finished}"
            );

            let finish_finished = find_startup_line(&logs, "startup_checkpoint_finish", "finished")
                .expect("finish finished");
            assert!(
                finish_finished.contains("outcome=\"error\"")
                    && finish_finished.contains("error_class=\"startup_checkpoint_finish\"")
                    && finish_finished.contains("elapsed_ms=18"),
                "{finish_finished}"
            );
            let finish_counters = find_startup_line(&logs, "startup_checkpoint_finish", "counters")
                .expect("finish counters");
            assert!(
                finish_counters.contains("candidates=2")
                    && finish_counters.contains("settled=1")
                    && finish_counters.contains("checkpoints=1")
                    && finish_counters.contains("failed=1")
                    && finish_counters.contains("max_item_ms=13"),
                "{finish_counters}"
            );
            let settlement_counters =
                find_startup_line(&logs, "startup_checkpoint_settlement", "counters")
                    .expect("settlement counters");
            assert!(
                settlement_counters.contains("candidates=2")
                    && settlement_counters.contains("settled=1")
                    && settlement_counters.contains("failed=1"),
                "{settlement_counters}"
            );
            assert!(
                find_startup_line(&logs, "startup_checkpoint_final_read", "started").is_none(),
                "final_read must stay unexecuted after finish failure:\n{logs}"
            );
        }
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn startup_recovery_tx_preserves_original_boundary_on_lock_session_failures_and_success(
    ) -> Result<()> {
        // Case 1: maintenance lock acquisition fails inside startup_recovery_tx ->
        // startup_recovery_tx must record the error and elapsed setup time instead of disappearing.
        {
            let (_home, host) = host()?;
            let held_lease = Arc::new(Mutex::new(None::<crate::runtime_db::RuntimeDbLock>));
            let held_lease_l = held_lease.clone();
            let host_for_listener = host.clone();
            let clock = crate::startup::ManualStartupClock::new();
            let listener_clock = clock.clone();
            let obs = crate::startup::StartupObservation::with_id("startup-lock-fail".into())
                .with_clock(clock)
                .with_phase_listener(Arc::new(move |phase, state| match (phase, state) {
                    ("startup_scope_selection", "finished") => {
                        // Drop any lease cached during scope selection, then hold the lock file
                        // externally so startup_recovery_tx hits maintenance lock contention.
                        host_for_listener
                            .inner
                            .runtime_db_maintenance_lock
                            .lock()
                            .unwrap()
                            .take();
                        let lock = crate::runtime_db::RuntimeDbLock::try_lock(
                            host_for_listener
                                .config()
                                .runtime_db_maintenance_lock_path(),
                        )
                        .expect("acquire external maintenance lock before startup_recovery_tx");
                        *held_lease_l.lock().unwrap() = Some(lock);
                    }
                    ("startup_recovery_tx", "started") => {
                        listener_clock.advance_ms(9);
                    }
                    _ => {}
                }));

            let buffer = Arc::new(Mutex::new(Vec::new()));
            let writer_buf = buffer.clone();
            let subscriber = tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_writer(move || CaptureLogWriter(writer_buf.clone()))
                .finish();
            let _guard = tracing::subscriber::set_default(subscriber);
            let res = host
                .durable_reconcile_for_fixture_with_observation(obs)
                .await;
            drop(_guard);
            drop(held_lease);
            let logs = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
            assert!(res.is_err(), "held maintenance lease must fail recovery");

            let recovery_finished = find_startup_line(&logs, "startup_recovery_tx", "finished")
                .expect("startup_recovery_tx must be recorded when maintenance lock fails");
            assert!(
                recovery_finished.contains("outcome=\"error\"")
                    && recovery_finished.contains("error_class=\"startup_recovery_tx\"")
                    && recovery_finished.contains("elapsed_ms=9"),
                "{recovery_finished}"
            );
            let durable_counters = find_startup_line(&logs, "durable_reconcile", "counters")
                .expect("durable_reconcile counters");
            assert!(
                durable_counters.contains("elapsed_ms=9")
                    && durable_counters.contains("attributed_ms=9")
                    && durable_counters.contains("unattributed_ms=0")
                    && durable_counters.contains("failed=1")
                    && durable_counters.contains("queue_entries_changed=0"),
                "{durable_counters}"
            );
        }

        // Case 2: maintenance lease succeeds, then StartupEndedMemorySession::new fails ->
        // startup_recovery_tx must record the error and elapsed setup time.
        {
            let (_home, host) = host()?;
            let db_path = host.runtime_db().path().to_path_buf();
            let moved_path = db_path.with_extension("sqlite.moved");
            let move_db = db_path.clone();
            let move_target = moved_path.clone();

            let clock = crate::startup::ManualStartupClock::new();
            let listener_clock = clock.clone();
            let obs = crate::startup::StartupObservation::with_id("startup-session-fail".into())
                .with_clock(clock)
                .with_phase_listener(Arc::new(move |phase, state| match (phase, state) {
                    ("startup_scope_selection", "finished") => {
                        std::fs::rename(&move_db, &move_target)
                            .expect("move runtime db aside before session setup");
                    }
                    ("startup_recovery_tx", "started") => {
                        listener_clock.advance_ms(11);
                    }
                    _ => {}
                }));

            let buffer = Arc::new(Mutex::new(Vec::new()));
            let writer_buf = buffer.clone();
            let subscriber = tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_writer(move || CaptureLogWriter(writer_buf.clone()))
                .finish();
            let _guard = tracing::subscriber::set_default(subscriber);
            let res = host
                .durable_reconcile_for_fixture_with_observation(obs)
                .await;
            drop(_guard);
            let _ = std::fs::rename(&moved_path, &db_path);
            let logs = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
            assert!(res.is_err(), "missing db path must fail session setup");

            let recovery_finished = find_startup_line(&logs, "startup_recovery_tx", "finished")
                .expect("startup_recovery_tx must be recorded when session setup fails");
            assert!(
                recovery_finished.contains("outcome=\"error\"")
                    && recovery_finished.contains("error_class=\"startup_recovery_tx\"")
                    && recovery_finished.contains("elapsed_ms=11"),
                "{recovery_finished}"
            );
            let durable_counters = find_startup_line(&logs, "durable_reconcile", "counters")
                .expect("durable_reconcile counters");
            assert!(
                durable_counters.contains("elapsed_ms=11")
                    && durable_counters.contains("attributed_ms=11")
                    && durable_counters.contains("unattributed_ms=0")
                    && durable_counters.contains("failed=1")
                    && durable_counters.contains("queue_entries_changed=0"),
                "{durable_counters}"
            );
        }

        // Case 3: success path includes lease + session setup inside startup_recovery_tx rather
        // than leaking that time into durable_reconcile.unattributed_ms.
        {
            let (_home, host) = host()?;
            let _binding = seed_started_dispatch(&host)?;
            let clock = crate::startup::ManualStartupClock::new();
            let listener_clock = clock.clone();
            let events = Arc::new(Mutex::new(Vec::<(&'static str, &'static str)>::new()));
            let listener_events = events.clone();
            let obs = crate::startup::StartupObservation::with_id("startup-boundary-ok".into())
                .with_clock(clock)
                .with_phase_listener(Arc::new(move |phase, state| {
                    listener_events.lock().unwrap().push((phase, state));
                    match (phase, state) {
                        ("startup_recovery_tx", "started") => listener_clock.advance_ms(4),
                        ("startup_recovery_tx", "session_ready") => listener_clock.advance_ms(6),
                        _ => {}
                    }
                }));

            let buffer = Arc::new(Mutex::new(Vec::new()));
            let writer_buf = buffer.clone();
            let subscriber = tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_writer(move || CaptureLogWriter(writer_buf.clone()))
                .finish();
            let _guard = tracing::subscriber::set_default(subscriber);
            let (_report, summary) = host
                .durable_reconcile_for_fixture_with_observation(obs)
                .await?;
            drop(_guard);
            let logs = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();

            let recorded = events.lock().unwrap().clone();
            let started_pos = recorded
                .iter()
                .position(|e| *e == ("startup_recovery_tx", "started"))
                .expect("startup_recovery_tx started");
            let session_pos = recorded
                .iter()
                .position(|e| *e == ("startup_recovery_tx", "session_ready"))
                .expect("session_ready");
            assert!(
                started_pos < session_pos,
                "startup_recovery_tx must start before session setup completes: {recorded:?}"
            );
            let recovery_finished = find_startup_line(&logs, "startup_recovery_tx", "finished")
                .expect("startup_recovery_tx finished");
            assert!(
                recovery_finished.contains("outcome=\"ok\"")
                    && recovery_finished.contains("elapsed_ms=10"),
                "{recovery_finished}"
            );
            assert_eq!(summary.elapsed_ms, 10);
            assert_eq!(summary.attributed_ms, 10);
            assert_eq!(summary.counters.max_write_tx_ms, 10);
            let durable_counters = find_startup_line(&logs, "durable_reconcile", "counters")
                .expect("durable_reconcile counters");
            assert!(
                durable_counters.contains("elapsed_ms=10")
                    && durable_counters.contains("attributed_ms=10")
                    && durable_counters.contains("unattributed_ms=0"),
                "{durable_counters}"
            );
        }
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn startup_recovery_tx_retains_committed_queue_changes_on_post_commit_failure_without_double_counting(
    ) -> Result<()> {
        // Case 1: SQL recovery commits 2 queue changes, then cold publication fails.
        {
            let (_home, host) = host()?;
            let default_agent = host.config().default_agent_id.clone();
            let _first = seed_started_dispatch_for_agent(&host, &default_agent, "pub-fail-one")?;
            let _second =
                seed_started_dispatch_for_agent(&host, "pub-fail-peer-02", "pub-fail-two")?;
            host.inner
                .startup_cold_publication_error
                .store(true, Ordering::SeqCst);

            let clock = crate::startup::ManualStartupClock::new();
            let listener_clock = clock.clone();
            let obs = crate::startup::StartupObservation::with_id("startup-pub-fail".into())
                .with_clock(clock)
                .with_phase_listener(Arc::new(move |phase, state| {
                    if phase == "startup_recovery_tx" && state == "started" {
                        listener_clock.advance_ms(7);
                    }
                }));

            let buffer = Arc::new(Mutex::new(Vec::new()));
            let writer_buf = buffer.clone();
            let subscriber = tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_writer(move || CaptureLogWriter(writer_buf.clone()))
                .finish();
            let _guard = tracing::subscriber::set_default(subscriber);
            let res = host
                .durable_reconcile_for_fixture_with_observation(obs)
                .await;
            drop(_guard);
            let logs = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
            assert!(res.is_err(), "injected cold publication error must fail");

            let recovery_finished = find_startup_line(&logs, "startup_recovery_tx", "finished")
                .expect("startup_recovery_tx finished");
            assert!(
                recovery_finished.contains("outcome=\"error\"")
                    && recovery_finished.contains("error_class=\"startup_recovery_tx\"")
                    && recovery_finished.contains("elapsed_ms=7"),
                "{recovery_finished}"
            );
            let durable_finished = find_startup_line(&logs, "durable_reconcile", "finished")
                .expect("durable_reconcile finished");
            assert!(
                durable_finished.contains("outcome=\"error\""),
                "{durable_finished}"
            );
            let durable_counters = find_startup_line(&logs, "durable_reconcile", "counters")
                .expect("durable_reconcile counters");
            assert!(
                durable_counters.contains("queue_entries_changed=2")
                    && durable_counters.contains("batches=2")
                    && durable_counters.contains("write_tx_count=1")
                    && durable_counters.contains("failed=1"),
                "post-commit publication failure must preserve committed queue changes once and record failed=1:\n{durable_counters}"
            );
            assert!(
                find_startup_line(&logs, "startup_checkpoint_settlement", "started").is_none(),
                "settlement must stay unexecuted after startup_recovery_tx failure:\n{logs}"
            );
        }

        // Case 2: SQL recovery commits 1 queue change, then report merge overflows and fails.
        {
            let (_home, host) = host()?;
            let _binding = seed_started_dispatch(&host)?;
            host.inner
                .startup_recovery_report
                .lock()
                .expect("startup recovery report poisoned")
                .report
                .interrupted_turns = usize::MAX;

            let obs = crate::startup::StartupObservation::with_id("startup-merge-fail".into())
                .with_clock(crate::startup::ManualStartupClock::new());
            let buffer = Arc::new(Mutex::new(Vec::new()));
            let writer_buf = buffer.clone();
            let subscriber = tracing_subscriber::fmt()
                .without_time()
                .with_ansi(false)
                .with_writer(move || CaptureLogWriter(writer_buf.clone()))
                .finish();
            let _guard = tracing::subscriber::set_default(subscriber);
            let res = host
                .durable_reconcile_for_fixture_with_observation(obs)
                .await;
            drop(_guard);
            let logs = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
            assert!(res.is_err(), "report merge overflow must fail");

            let recovery_finished = find_startup_line(&logs, "startup_recovery_tx", "finished")
                .expect("startup_recovery_tx finished");
            assert!(
                recovery_finished.contains("outcome=\"error\"")
                    && recovery_finished.contains("error_class=\"startup_recovery_tx\""),
                "{recovery_finished}"
            );
            let durable_counters = find_startup_line(&logs, "durable_reconcile", "counters")
                .expect("durable_reconcile counters");
            assert!(
                durable_counters.contains("queue_entries_changed=1")
                    && durable_counters.contains("batches=1")
                    && durable_counters.contains("write_tx_count=1")
                    && durable_counters.contains("failed=1"),
                "report merge failure must still retain committed queue changes once:\n{durable_counters}"
            );
        }
        Ok(())
    }
}
