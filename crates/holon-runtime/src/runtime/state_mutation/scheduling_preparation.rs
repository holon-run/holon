//! Explicit Scheduling/Input preparation under the existing owner reservation.
use super::*;
use crate::runtime::resident_scheduling::{
    CapturedScheduling, CommittedSchedulingDelta, SchedulingCaptureRequest, SchedulingReadError,
};

impl RuntimeMutation {
    pub(super) fn install_committed_scheduling_delta(
        &mut self,
        delta: &CommittedSchedulingDelta,
    ) -> Result<()> {
        let reservation = &self.reservations[self.primary_index];
        anyhow::ensure!(
            delta.scope.agent_id == reservation.agent_id()
                && delta.scope.identity_incarnation == reservation.identity_incarnation(),
            "committed Scheduling scope differs"
        );
        // An ACK cannot turn an unprepared domain into a complete publication.
        if let Some(domain) = &self.scheduling {
            if resident_behind_committed_delta(domain.coverage().revision, delta.base_revision) {
                // A concurrent committed write advanced the Scheduling domain
                // past this owner's projection. SQL is already committed
                // truth, so drop the stale resident; a named full preparation
                // republishes at the current revision instead of failing the
                // committed publication.
                self.scheduling = None;
                return Ok(());
            }
            self.scheduling = Some(Arc::new(domain.with_committed(delta)?));
        }
        Ok(())
    }

    pub(in crate::runtime) fn capture_scheduling_with_state(
        &self,
        request: &SchedulingCaptureRequest,
    ) -> Result<(
        super::super::mutation_owner::PublicationToken,
        Arc<AgentState>,
        CapturedScheduling,
    )> {
        let root = self.capture_published_root()?;
        let domain = root
            .scheduling
            .as_ref()
            .ok_or(SchedulingReadError::IncompleteLive)?;
        let reservation = &self.reservations[self.primary_index];
        anyhow::ensure!(
            domain.scope().agent_id == reservation.agent_id()
                && domain.scope().identity_incarnation == reservation.identity_incarnation()
                && root.state.id == domain.scope().agent_id,
            "Scheduling publication scope differs"
        );
        Ok((root.token, root.state.clone(), domain.capture(request)?))
    }

    #[inline(never)]
    pub(in crate::runtime) fn prepare_owner_scheduling_request<'a>(
        &'a mut self,
        capture: &'a SchedulingCaptureRequest,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(self.prepare_owner_scheduling_request_inner(capture))
    }

    async fn prepare_owner_scheduling_request_inner(
        &mut self,
        capture: &SchedulingCaptureRequest,
    ) -> Result<()> {
        let version = self.runtime.inner.config_snapshot.load_full();
        let config = if version.provider_reconfig.is_some() {
            version.model_catalog.resolved_context_config(
                &version.base_context_config,
                self.candidate.state.model_override.as_ref(),
            )
        } else {
            version.base_context_config.clone()
        };
        let model = version
            .model_catalog
            .effective_model(self.candidate.state.model_override.as_ref());
        let history =
            super::super::turn::context_history_preparation(&self.candidate.state.id, &model);
        let (roots, record_limit, byte_limit) = self.context_input_evidence_policy()?;
        let mut request = super::super::context_capture::context_input_evidence_request(
            &self.candidate.state,
            None,
            &config,
            history,
            roots,
            record_limit,
            byte_limit,
        )?;
        super::super::scheduler::include_scheduler_brief_window(&mut request.windows);
        self.prepare_owner_input_request_inner(
            &request,
            config.recent_episode_candidates,
            Some(capture),
        )
        .await
        .map(|_| ())
    }

    #[inline(never)]
    pub(in crate::runtime) fn prepare_owner_scheduling_only_request<'a>(
        &'a mut self,
        capture: &'a SchedulingCaptureRequest,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let root = self.capture_published_root()?;
            let scope = self.input_evidence_scope();
            if let Some(scheduling) = &root.scheduling {
                anyhow::ensure!(
                    scheduling.scope() == &scope,
                    "published Scheduling scope differs"
                );
                match scheduling.validate_capture_request(capture) {
                    Ok(()) => return Ok(()),
                    Err(error) if error.downcast_ref::<SchedulingReadError>().is_some() => {}
                    Err(error) => return Err(error),
                }
            }
            drop(root);
            self.reload_owner_scheduling_request(capture).await
        })
    }

    #[inline(never)]
    pub(in crate::runtime) fn reload_owner_scheduling_request<'a>(
        &'a mut self,
        capture: &'a SchedulingCaptureRequest,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(self.reload_owner_scheduling_request_inner(capture))
    }

    async fn reload_owner_scheduling_request_inner(
        &mut self,
        capture: &SchedulingCaptureRequest,
    ) -> Result<()> {
        use crate::runtime_db::{
            context_inputs::ContextDurableRead,
            scheduling_snapshot::{
                prepare_original_scheduling_recovery_snapshot_tx,
                prepare_scheduling_domain_snapshot_tx, SchedulingDomainLoadRequest,
            },
        };

        let root = self.capture_published_root()?;
        let scope = self.input_evidence_scope();
        if let Some(scheduling) = &root.scheduling {
            anyhow::ensure!(
                scheduling.scope() == &scope,
                "published Scheduling scope differs"
            );
        }
        let (_, record_limit, byte_limit) = self.context_input_evidence_policy()?;
        let load_request = SchedulingDomainLoadRequest {
            capture: capture.clone(),
            record_limit,
            byte_limit,
        };
        let scheduling = self.runtime.inner.runtime_db.transaction(|tx| {
            let facts = ContextDurableRead::new(tx, &scope.agent_id).scope_facts()?;
            anyhow::ensure!(
                facts.state.as_deref() == Some(root.state.as_ref())
                    && facts.control_revision.is_some(),
                "Scheduling reload canonical State differs from the published root"
            );
            let identity = facts
                .identity
                .as_ref()
                .context("Scheduling reload identity missing")?;
            anyhow::ensure!(
                identity.agent_id == scope.agent_id
                    && identity.incarnation == scope.identity_incarnation,
                "Scheduling reload incarnation differs"
            );
            let prepared = if identity.status == crate::types::AgentRegistryStatus::Deleting {
                prepare_original_scheduling_recovery_snapshot_tx(
                    tx,
                    &scope,
                    &load_request,
                    &self.runtime.inner.input_evidence_budget,
                )?
            } else {
                prepare_scheduling_domain_snapshot_tx(
                    tx,
                    &scope,
                    &load_request,
                    &self.runtime.inner.input_evidence_budget,
                )?
            }
            .require_current()?;
            anyhow::ensure!(
                prepared.facts.identity == facts.identity
                    && prepared.facts.state == facts.state
                    && prepared.facts.control_revision == facts.control_revision,
                "Scheduling reload domains differ from the same read view"
            );
            Ok(prepared.resident)
        })?;
        let current = self.reservations[self.primary_index]
            .capture_ready_snapshot()?
            .context("Scheduling reload lost its published root")?;
        anyhow::ensure!(
            current.token == root.token
                && current.state == root.state
                && current.token.owner_epoch == self.reservations[self.primary_index].owner_epoch(),
            "Scheduling reload reservation/publication generation differs"
        );
        self.scheduling = Some(Arc::new(scheduling));
        let facts = Arc::new(self.facts(Default::default()));
        let reservation = &mut self.reservations[self.primary_index];
        reservation.begin(crate::ids::audit_event_id())?;
        MutationReservation::committed_all(
            std::slice::from_mut(reservation),
            vec![KnownCommit::State {
                state: facts.state.clone(),
                episodes: facts.episodes.clone(),
                input_evidence: facts.input_evidence.clone(),
                work: facts.work.clone(),
                tasks: facts.tasks.clone(),
                scheduling: facts.scheduling.clone(),
                runtime: Some(facts.clone()),
            }],
        )?;
        self.runtime.install_mutation_facts(&facts).await?;
        for observation in MutationReservation::publish_all_known(std::slice::from_mut(
            &mut self.reservations[self.primary_index],
        ))?
        .into_iter()
        .flatten()
        {
            trace_publication(observation.token);
        }
        self.refresh_baseline()?;
        Ok(())
    }
}

impl RuntimeMutation {
    pub(in crate::runtime) fn capture_timer_producer_read(
        &self,
        previous: &crate::types::TimerRecord,
    ) -> Result<super::super::timer_producer_reads::OwnedTimerProducerRead> {
        let request = SchedulingCaptureRequest::current();
        let captured = self.capture_scheduling_read(&request)?;
        super::super::timer_producer_reads::OwnedTimerProducerRead::from_selected(
            &captured.scheduling,
            &previous.id,
            Some(previous),
        )
    }
}
