//! One explicit cold query under its exact incarnation owner; no activation.
use super::*;
use crate::runtime_db::scheduling_snapshot::{ColdSchedulingQuery, SchedulingDomainLoadRequest};

pub(super) struct HeldColdSchedulingRead {
    pub identity: AgentIdentityRecord,
    pub state: Option<AgentState>,
    pub timers: Vec<crate::runtime::TimerRecordLoan>,
    pub triggers: Vec<crate::runtime::ExternalTriggerRecordLoan>,
    pub material: crate::runtime::SchedulingReadMaterial,
    pub reservations: Vec<MutationReservation>,
    pub observation: Option<super::cold_summary::ColdObserverCut>,
}
impl RuntimeHost {
    /// Cold State retains shared bodies before display grouping.
    pub(super) fn cold_scheduler_with_shared_scheduling(
        &self,
        storage: &AppStorage,
        state: &AgentState,
        queue: &crate::runtime::resident_work::StateWorkQueue,
        material: &crate::runtime::SchedulingReadMaterial,
    ) -> Result<crate::runtime::SchedulerProjection> {
        let active_timers = material.active_timer_count()?;
        crate::runtime::SchedulerProjection::from_state_with_shared_scheduling_observation(
            storage,
            state,
            queue,
            active_timers,
        )
    }

    pub(super) fn capture_cold_scheduling(
        &self,
        resident: &crate::runtime::resident_scheduling::ResidentSchedulingDomain,
        request: &crate::runtime::resident_scheduling::SchedulingCaptureRequest,
    ) -> Result<crate::runtime::resident_scheduling::CapturedScheduling> {
        resident.capture(request)
    }

    #[cfg(test)]
    pub(super) fn cold_work_queue_with_observed_scheduling(
        &self,
        storage: &AppStorage,
        state: &AgentState,
        triggers: &[crate::runtime::ExternalTriggerRecordLoan],
    ) -> Result<crate::work_item_scheduling::WorkQueueReadModel> {
        storage.work_queue_with_observed_scheduling(state, triggers.iter().map(|row| &**row))
    }

    /// Share each canonical body before constructing State display groups.
    pub(super) fn cold_state_work_queue_with_observed_scheduling(
        &self,
        storage: &AppStorage,
        state: &AgentState,
        triggers: &[crate::runtime::ExternalTriggerRecordLoan],
    ) -> Result<crate::runtime::resident_work::StateWorkQueue> {
        storage.state_work_queue_with_observed_scheduling(state, triggers.iter().map(|row| &**row))
    }

    pub(super) async fn acquire_cold_scheduling_query(
        &self,
        identity: &AgentIdentityRecord,
        timer_limit: usize,
    ) -> Result<HeldColdSchedulingRead> {
        self.acquire_cold_scheduling_query_in(identity, timer_limit, self.runtime_db(), false)
            .await
    }

    pub(super) async fn acquire_cold_scheduling_query_in(
        &self,
        identity: &AgentIdentityRecord,
        timer_limit: usize,
        db: &RuntimeDb,
        active_only: bool,
    ) -> Result<HeldColdSchedulingRead> {
        anyhow::ensure!(
            timer_limit <= crate::runtime::resident_scheduling::SCHEDULING_HISTORY_WINDOW,
            crate::runtime::resident_scheduling::SchedulingReadError::NeedsHistory
        );
        let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
            agent_id: identity.agent_id.clone(),
            identity_incarnation: identity.incarnation,
        };
        let observation = super::cold_summary::ColdObserverCut::capture(self, identity, db)?;
        let ledger = &self.inner.input_evidence_budget;
        let limits = ledger.limits();
        let request = SchedulingDomainLoadRequest {
            capture: crate::runtime::resident_scheduling::SchedulingCaptureRequest::current(),
            byte_limit: usize::try_from(
                limits
                    .history_per_agent_bytes
                    .checked_add(limits.pending_per_agent_bytes)
                    .context("cold Scheduling byte limit overflow")?,
            )?,
            record_limit: usize::try_from(limits.record_limit)?,
        };
        let project = |selected| {
            if active_only {
                crate::runtime::project_state_scheduling_records(selected, timer_limit, true)
            } else {
                crate::runtime::project_cold_scheduling_records(selected, timer_limit)
            }
        };
        let read = db.with_read(|connection| {
            let tx = connection.transaction()?;
            let read = crate::runtime_db::scheduling_snapshot::load_cold_scheduling_query_tx(
                &tx, &scope, &request, ledger,
            )?;
            tx.commit()?;
            Ok(read)
        });
        let (reservations, observation, ready, loaded) = match read {
            Ok(read) => {
                observation.validate_state(match &read {
                    ColdSchedulingQuery::Current(current) => current.facts.state.as_deref(),
                    ColdSchedulingQuery::ProvenEmptyNoState { .. } => None,
                })?;
                (Vec::new(), Some(observation), None, Some(read))
            }
            Err(error) if super::cold_summary::needs_query_preparation(&error) => {
                let reservations = self
                    .reserve_mutation_scopes_in(
                        &[(scope.agent_id.clone(), scope.identity_incarnation)],
                        db,
                    )
                    .await?;
                let ready = reservations[0].capture_ready_snapshot()?;
                (reservations, None, ready, None)
            }
            Err(error) => return Err(error),
        };
        let (identity, state, timers, triggers, material) = if let Some(root) = ready {
            anyhow::ensure!(
                root.state.id == scope.agent_id
                    && root.token.identity_incarnation == scope.identity_incarnation,
                "cold Scheduling published scope differs"
            );
            let resident = root
                .scheduling
                .as_ref()
                .ok_or(crate::runtime::resident_scheduling::SchedulingReadError::IncompleteLive)?;
            let selected = self.capture_cold_scheduling(resident, &request.capture)?;
            let mut facts = db.transaction(|tx| {
                crate::runtime_db::scheduling_snapshot::read_cold_scheduling_scope_tx(
                    tx, &scope, &request, ledger,
                )
            })?;
            anyhow::ensure!(
                facts.state.as_deref() == Some(root.state.as_ref()),
                "cold State and selected Scheduling publication differs"
            );
            let (timers, triggers, material) = project(selected)?;
            (
                facts
                    .identity
                    .take()
                    .context("cold Scheduling identity absent")?,
                facts.state.take(),
                timers,
                triggers,
                material,
            )
        } else {
            let read = match loaded {
                Some(read) => read,
                None => db.transaction(|tx| {
                    crate::runtime_db::scheduling_snapshot::prepare_cold_scheduling_query_tx(
                        tx, &scope, &request, ledger,
                    )
                })?,
            };
            match read {
                ColdSchedulingQuery::Current(current) => {
                    let crate::runtime_db::scheduling_snapshot::SchedulingCurrentSnapshot {
                        mut facts,
                        resident,
                        ..
                    } = *current;
                    let selected = self.capture_cold_scheduling(&resident, &request.capture)?;
                    let (timers, triggers, material) = project(selected)?;
                    (
                        facts
                            .identity
                            .take()
                            .context("cold Scheduling identity absent")?,
                        facts.state.take(),
                        timers,
                        triggers,
                        material,
                    )
                }
                ColdSchedulingQuery::ProvenEmptyNoState { identity } => {
                    let material = crate::runtime::SchedulingReadMaterial::proven_empty_cold();
                    (identity, None, Vec::new(), Vec::new(), material)
                }
            }
        };
        Ok(HeldColdSchedulingRead {
            identity,
            state: state
                .map(crate::runtime_db::context_inputs::own_state)
                .transpose()?,
            timers,
            triggers,
            material,
            reservations,
            observation,
        })
    }
}
