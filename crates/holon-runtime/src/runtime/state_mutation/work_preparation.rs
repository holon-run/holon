//! Named owner preparation. A capture never invokes this storage boundary.

use std::collections::BTreeMap;

use super::*;
use crate::{
    runtime::{
        resident_state::AgentSnapshot,
        resident_work::{
            CapturedWork, ResidentWorkDomain, WorkCaptureRequest, WorkCompletionDeliveries,
            WorkReadError,
        },
    },
    runtime_db::{
        context_inputs::ContextDurableRead,
        work_snapshot::{self, WorkDomainLoadRequest},
    },
};

impl RuntimeMutation {
    pub(in crate::runtime) fn owner_work_load_request(&self) -> Result<WorkDomainLoadRequest> {
        let (_, record_limit, byte_limit) = self.context_input_evidence_policy()?;
        Ok(WorkDomainLoadRequest {
            capture: WorkCaptureRequest::current(),
            record_limit,
            byte_limit,
        })
    }

    pub(super) fn install_committed_work_delta(
        &mut self,
        delta: &crate::runtime::resident_work::CommittedWorkDelta,
        requires_prepared_domain: bool,
    ) -> Result<()> {
        anyhow::ensure!(
            delta.scope == self.input_evidence_scope(),
            "committed Work scope differs"
        );
        if let Some(work) = &self.work {
            if resident_behind_committed_delta(work.coverage().revision, delta.base_revision) {
                // A concurrent committed write advanced the Work domain past
                // this owner's projection. SQL is already committed truth, so
                // drop the stale resident; a named full preparation
                // republishes at the current revision instead of failing the
                // committed publication.
                self.work = None;
            }
        }
        if requires_prepared_domain && self.work.is_none() {
            // SQL is known committed; only a named full preparation can
            // supply the missing bodies of this sparse acknowledgement.
            return Ok(());
        }
        let next = if let Some(work) = &self.work {
            work.with_committed(delta)?
        } else {
            let request = self.owner_work_load_request()?;
            crate::runtime::resident_work::ResidentWorkDomain::bootstrap(
                delta.scope.clone(),
                delta.coverage.clone(),
                delta.records.clone(),
                request.record_limit,
                request.byte_limit,
            )?
            .with_budget(self.runtime.inner.input_evidence_budget.clone())?
        };
        self.work = Some(Arc::new(next));
        Ok(())
    }

    #[inline(never)]
    pub(in crate::runtime) fn prepare_owner_work_request<'a>(
        &'a mut self,
        request: &'a WorkCaptureRequest,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(self.prepare_owner_work_request_inner(request, true))
    }

    #[inline(never)]
    pub(in crate::runtime) fn reload_owner_work_request<'a>(
        &'a mut self,
        request: &'a WorkCaptureRequest,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(self.prepare_owner_work_request_inner(request, false))
    }

    /// Settlement read boundary: read the published Work domain for an
    /// already-named request. A concurrent committed write may drop the
    /// stale resident between this mutation's preparation and this read
    /// (#5044); that state is an explicitly unprepared projection, not a
    /// business failure, so re-run the same named preparation once and
    /// re-read before any side effect. Never retried for other errors.
    pub(in crate::runtime) async fn capture_owner_work_prepared_once(
        &mut self,
        request: &WorkCaptureRequest,
    ) -> Result<crate::runtime::resident_work::CapturedWork> {
        match self.capture_work(request) {
            Ok(work) => Ok(work),
            Err(error) if super::work_read_incomplete(&error) => {
                self.reload_owner_work_request(request).await?;
                self.capture_work(request)
            }
            Err(error) => Err(error),
        }
    }

    async fn prepare_owner_work_request_inner(
        &mut self,
        request: &WorkCaptureRequest,
        reuse_published: bool,
    ) -> Result<()> {
        let root = self.capture_published_root()?;
        let scope = self.input_evidence_scope();
        if let Some(work) = &root.work {
            anyhow::ensure!(work.scope() == &scope, "published Work scope differs");
            if reuse_published {
                match work.capture(request) {
                    Ok(_) => return Ok(()),
                    Err(error) if error.downcast_ref::<WorkReadError>().is_some() => {}
                    Err(error) => return Err(error),
                }
            }
        }
        let (_, record_limit, byte_limit) = self.context_input_evidence_policy()?;
        let load_request = WorkDomainLoadRequest {
            capture: request.clone(),
            record_limit,
            byte_limit,
        };
        let work = self.runtime.inner.runtime_db.transaction(|tx| {
            let facts = ContextDurableRead::new(tx, &scope.agent_id).scope_facts()?;
            anyhow::ensure!(
                facts.state.as_deref() == Some(root.state.as_ref())
                    && facts.control_revision.is_some(),
                "Work preparation canonical State differs from the published root"
            );
            let identity = facts
                .identity
                .as_ref()
                .context("Work preparation identity missing")?;
            anyhow::ensure!(
                identity.agent_id == scope.agent_id
                    && identity.incarnation == scope.identity_incarnation,
                "Work preparation incarnation differs"
            );
            let prepared = if identity.status == crate::types::AgentRegistryStatus::Deleting {
                // This same held reservation can prepare already-admitted
                // cleanup facts; it grants no activation or fresh writer.
                work_snapshot::prepare_original_work_recovery_snapshot_tx(
                    tx,
                    &scope,
                    &load_request,
                )?
            } else {
                work_snapshot::prepare_work_domain_snapshot_tx(tx, &scope, &load_request)?
            }
            .require_current()?;
            anyhow::ensure!(
                prepared.facts.identity == facts.identity
                    && prepared.facts.state == facts.state
                    && prepared.facts.control_revision == facts.control_revision,
                "Work preparation domains differ from the same read view"
            );
            prepared
                .resident
                .with_budget(self.runtime.inner.input_evidence_budget.clone())
        })?;
        self.publish_prepared_work(&root, work).await
    }

    pub(in crate::runtime) async fn prepare_owner_completion_deliveries(
        &mut self,
        planned_work: &CapturedWork,
        work_item_ids: &BTreeSet<String>,
    ) -> Result<Option<Arc<WorkCompletionDeliveries>>> {
        let needed = work_item_ids.iter().filter_map(|id| {
            matches!(planned_work.latest_results.get(id), Some(None)).then_some(id.as_str())
        });
        if needed.clone().next().is_none() {
            return Ok(None);
        }
        let root = self.capture_published_root()?;
        let work = root.work.as_ref().context("Work domain is not published")?;
        anyhow::ensure!(
            work.scope() == &planned_work.scope
                && work.coverage().revision == planned_work.revision,
            "completion delivery scope or Work revision changed"
        );
        let db = &self.runtime.inner.runtime_db;
        // Read the generation before acquiring the SQLite view. An overlapping
        // append can invalidate this projection but cannot make it current.
        let generation = db.evidence().delivery_summary_generation();
        let prior = work
            .completion_deliveries
            .as_ref()
            .filter(|view| view.generation == generation);
        if let Some(view) = prior {
            if needed.clone().all(|id| view.summaries.contains_key(id)) {
                return Ok(Some(view.clone()));
            }
        }
        let mut summaries = BTreeMap::new();
        let retained = prior
            .into_iter()
            .flat_map(|view| view.summaries.keys().map(String::as_str))
            .filter(|id| matches!(work.coverage().latest_results.get(*id), Some(None)));
        for id in needed.chain(retained) {
            if !summaries.contains_key(id) {
                summaries.insert(id.to_owned(), None);
            }
        }
        let selected = db.read_for_preparation(|tx| {
            let read = ContextDurableRead::new(tx, &planned_work.scope.agent_id);
            let identity = read
                .identity_fact()?
                .context("completion delivery identity missing")?;
            anyhow::ensure!(
                Some(&identity) == root.identity.as_deref()
                    && identity.incarnation == planned_work.scope.identity_incarnation
                    && identity.status == crate::types::AgentRegistryStatus::Active,
                "completion delivery identity differs from the published Work scope"
            );
            read.completion_delivery_summaries(summaries.keys().map(String::as_str))
        })?;
        for summary in selected {
            let preview = crate::tool::helpers::truncate_text(
                &summary.text,
                crate::context::COMPLETION_SUMMARY_CHAR_LIMIT,
            );
            *summaries
                .get_mut(&summary.work_item_id)
                .context("unselected completion delivery")? = Some(preview);
        }
        let deliveries = Arc::new(WorkCompletionDeliveries {
            generation,
            summaries,
        });
        let next = work.with_completion_deliveries(deliveries.clone())?;
        self.publish_prepared_work(&root, next).await?;
        Ok(Some(deliveries))
    }

    async fn publish_prepared_work(
        &mut self,
        root: &AgentSnapshot,
        work: ResidentWorkDomain,
    ) -> Result<()> {
        let current = self.reservations[self.primary_index]
            .capture_ready_snapshot()?
            .context("Work preparation lost its published root")?;
        anyhow::ensure!(
            current.token == root.token
                && current.state == root.state
                && current.token.owner_epoch == self.reservations[self.primary_index].owner_epoch(),
            "Work preparation reservation/publication generation differs"
        );
        self.work = Some(Arc::new(work));
        let facts = Arc::new(self.facts(Default::default()));
        let reservation = &mut self.reservations[self.primary_index];
        reservation.begin(crate::ids::audit_event_id())?;
        MutationReservation::committed_all(
            std::slice::from_mut(reservation),
            vec![KnownCommit::State {
                state: facts.state.clone(),
                episodes: facts.episodes.clone(),
                scheduler_observer: facts.scheduler_observer.clone(),
                work: facts.work.clone(),
                tasks: facts.tasks.clone(),
                scheduling: facts.scheduling.clone(),
                runtime: Some(facts.clone()),
            }],
        )?;
        // Save known installation responsibility before the first await.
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

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "work_preparation/tests.rs"]
mod tests;
