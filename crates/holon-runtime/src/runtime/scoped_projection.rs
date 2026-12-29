//! Synchronous reads owned by the caller's registered blocking worker.

use super::*;
use crate::runtime_db::RuntimeDb;
use tokio::runtime::Handle;

impl RuntimeHandle {
    /// Availability-window errors produced by [`RuntimeHandle::observer_ready_root`].
    pub(super) const OBSERVER_PUBLICATION_OPERATION: &'static str = "observer publication";
    /// The window ends with the owner's next publication; interactive observer
    /// reads wait it out instead of surfacing retryable busy on first attempt.
    /// The bound must surface busy well inside existing caller deadlines:
    /// fleet activity snapshots assert a typed error within 1s, and the
    /// default summary exhaustion path asserts one within 2s.
    const OBSERVER_PUBLICATION_WAIT: std::time::Duration = std::time::Duration::from_millis(500);
    const OBSERVER_PUBLICATION_RETRY_DELAY: std::time::Duration =
        std::time::Duration::from_millis(20);

    /// Observers pin one Ready cut; they never reserve an execution owner.
    #[cfg(test)]
    pub(super) fn capture_observer_root(
        &self,
        db: &RuntimeDb,
    ) -> Result<Arc<resident_state::AgentSnapshot>> {
        let root = self.observer_ready_root(db)?;
        self.prepare_observer_root(root, db)
    }

    pub(super) async fn capture_observer_root_async(
        &self,
        db: &RuntimeDb,
    ) -> Result<Arc<resident_state::AgentSnapshot>> {
        let root = self.observer_ready_root_bounded(db).await?;
        if !Self::observer_needs_preparation(&root) {
            return Ok(root);
        }
        let runtime = self.clone();
        let db = db.clone();
        tokio::task::spawn_blocking(move || runtime.prepare_observer_root(root, &db)).await?
    }

    pub(super) fn observer_ready_root(
        &self,
        db: &RuntimeDb,
    ) -> Result<Arc<resident_state::AgentSnapshot>> {
        db.check_read_scope()?;
        let root = self
            .inner
            .mutation_owner
            .capture()
            .map_err(|error| match error {
                mutation_owner::MutationOwnerError::NeedsReconcile(_) => {
                    error.into_observer_busy(Self::OBSERVER_PUBLICATION_OPERATION, db)
                }
                error => error.into(),
            })?
            .ok_or_else(|| {
                crate::runtime_db::RuntimeDbRetryableError::new(
                    Self::OBSERVER_PUBLICATION_OPERATION,
                    db.path(),
                    "Ready publication is not available",
                )
            })?;
        anyhow::ensure!(
            root.state.id == self.inner.mutation_owner.agent_id()
                && root.token.identity_incarnation == self.inner.identity_incarnation,
            "observer publication scope differs"
        );
        Ok(root)
    }

    fn observer_publication_window(error: &anyhow::Error) -> bool {
        error
            .downcast_ref::<crate::runtime_db::RuntimeDbRetryableError>()
            .is_some_and(|error| error.operation() == Self::OBSERVER_PUBLICATION_OPERATION)
    }

    /// Bounded convergence for async observer reads. A claim or an input
    /// recovery unpublishes the Ready cut only until the next publication, so
    /// waiting briefly beats surfacing retryable busy on the first attempt.
    /// Other errors, and windows that outlive the bound, keep their original
    /// error contract. The check itself stays in memory; no SQL reader is used.
    pub(super) async fn observer_ready_root_bounded(
        &self,
        db: &RuntimeDb,
    ) -> Result<Arc<resident_state::AgentSnapshot>> {
        let deadline = tokio::time::Instant::now() + Self::OBSERVER_PUBLICATION_WAIT;
        loop {
            let error = match self.observer_ready_root(db) {
                Ok(root) => return Ok(root),
                Err(error) => error,
            };
            if !Self::observer_publication_window(&error)
                || tokio::time::Instant::now() + Self::OBSERVER_PUBLICATION_RETRY_DELAY > deadline
            {
                return Err(error);
            }
            tokio::time::sleep(Self::OBSERVER_PUBLICATION_RETRY_DELAY).await;
        }
    }

    fn observer_needs_preparation(root: &resident_state::AgentSnapshot) -> bool {
        root.scheduling.is_none()
            || root.scheduler_observer.is_none()
            || root
                .current
                .as_ref()
                .and_then(|current| current.query.as_ref())
                .is_none()
    }

    fn prepare_observer_root(
        &self,
        root: Arc<resident_state::AgentSnapshot>,
        db: &RuntimeDb,
    ) -> Result<Arc<resident_state::AgentSnapshot>> {
        if !Self::observer_needs_preparation(&root) {
            return Ok(root);
        }
        let scope = resident_input_evidence::InputEvidenceScope {
            agent_id: root.state.id.clone(),
            identity_incarnation: root.token.identity_incarnation,
        };
        let ledger = &self.inner.input_evidence_budget;
        let limits = ledger.limits();
        let records = usize::try_from(limits.record_limit)?;
        let bytes = usize::try_from(
            limits
                .history_per_agent_bytes
                .checked_add(limits.pending_per_agent_bytes)
                .context("observer material overflow")?,
        )?;
        let selected = db.with_read(|connection| {
            let tx = connection.transaction()?;
            let facts =
                crate::runtime_db::context_inputs::ContextDurableRead::new(&tx, &scope.agent_id)
                    .scope_facts()?;
            anyhow::ensure!(
                facts.state.as_deref() == Some(root.state.as_ref()),
                "observer canonical State differs from its publication"
            );
            let query = crate::runtime_db::current_query::prepare(
                &tx,
                &scope,
                None,
                ledger,
                (bytes, records),
            )?;
            let mut selected = root.as_ref().clone();
            if selected.scheduling.is_none() {
                let loaded =
                    crate::runtime_db::scheduling_snapshot::load_scheduling_domain_snapshot_tx(
                        &tx,
                        &scope,
                        &crate::runtime_db::scheduling_snapshot::SchedulingDomainLoadRequest {
                            capture: resident_scheduling::SchedulingCaptureRequest::current(),
                            record_limit: records,
                            byte_limit: bytes,
                        },
                        ledger,
                    )?
                    .require_current()?;
                anyhow::ensure!(
                    loaded.facts.state.as_deref() == Some(root.state.as_ref())
                        && loaded.facts.identity.as_ref() == Some(query.identity.as_ref())
                        && loaded.facts.control_revision.is_some(),
                    "observer Scheduling and State observations differ"
                );
                selected.scheduling = Some(Arc::new(loaded.resident));
            }
            if selected.scheduler_observer.is_none() {
                selected.scheduler_observer = Some(Arc::new(
                    crate::runtime_db::input_evidence_snapshot::load_scheduler_observer_facts_tx(
                        &tx, &scope,
                    )?,
                ));
            }
            selected.current = Some(Arc::new(
                crate::runtime_db::current_read_writes::CommittedCurrentWrites::prepared_query(
                    query,
                ),
            ));
            tx.commit()?;
            Ok(selected)
        });
        if selected.as_ref().err().is_some_and(|error| {
            error
                .downcast_ref::<crate::runtime_db::RuntimeDbProtectionError>()
                .is_some()
        }) {
            return selected.map(Arc::new);
        }
        // SQL-derived facts belong only to this response. A concurrent ACK or
        // pending recovery must not splice them into an older published cut.
        let current = self.observer_ready_root(db)?;
        if !Arc::ptr_eq(&current, &root) {
            return Err(crate::runtime_db::RuntimeDbRetryableError::new(
                "observer publication",
                db.path(),
                "publication changed during read",
            )
            .into());
        }
        Ok(Arc::new(selected?))
    }

    #[cfg(test)]
    fn with_scoped_ready_root<T>(
        &self,
        db: &RuntimeDb,
        handle: &Handle,
        read: impl FnOnce(&resident_state::AgentSnapshot) -> Result<T>,
    ) -> Result<T> {
        let _reservations = handle.block_on(db.wait_for_memory_lock(
            mutation_owner::MutationOwner::reserve_all(vec![self.inner.mutation_owner.clone()]),
        ))??;
        // Pending recovery and preparation debt remain explicit. Never run an
        // unscoped SQL/preparation future through the cancellable lock waiter.
        let root = self
            .inner
            .mutation_owner
            .capture()?
            .context("scoped read needs a Ready publication")?;
        anyhow::ensure!(
            root.state.id == self.inner.mutation_owner.agent_id()
                && root.token.identity_incarnation == self.inner.identity_incarnation,
            "scoped read publication scope differs"
        );
        let result = read(&root)?;
        db.check_read_scope()?;
        Ok(result)
    }

    #[cfg(test)]
    pub(crate) fn operator_state_read_projection_scoped(
        &self,
        task_limit: usize,
        timer_limit: usize,
        db: &RuntimeDb,
        handle: &Handle,
    ) -> Result<crate::host::AgentStateReadProjection> {
        db.check_read_scope()?;
        anyhow::ensure!(
            timer_limit <= resident_scheduling::SCHEDULING_HISTORY_WINDOW,
            resident_scheduling::SchedulingReadError::NeedsHistory
        );
        let projection = self.with_scoped_ready_root(db, handle, |root| {
            self.operator_state_from_root(root, task_limit, timer_limit)
        })?;
        db.check_read_scope()?;
        Ok(projection)
    }

    pub(crate) fn acquire_operator_state_read_projection_scoped(
        &self,
        task_limit: usize,
        timer_limit: usize,
        db: &RuntimeDb,
        _handle: &Handle,
    ) -> Result<crate::host::AgentStateReadProjection> {
        const STATE_PUBLICATION_CONVERGE_WAIT: std::time::Duration =
            std::time::Duration::from_millis(120);
        const STATE_PUBLICATION_CONVERGE_STEP: std::time::Duration =
            std::time::Duration::from_millis(15);

        db.check_read_scope()?;
        anyhow::ensure!(
            timer_limit <= resident_scheduling::SCHEDULING_HISTORY_WINDOW,
            resident_scheduling::SchedulingReadError::NeedsHistory
        );
        let deadline = std::time::Instant::now() + STATE_PUBLICATION_CONVERGE_WAIT;
        let projection = loop {
            match self.operator_state_observation(db, task_limit, timer_limit) {
                Ok(projection) => break projection,
                Err(error) => {
                    if self.inner.mutation_owner.has_published_identity_mismatch()
                        || !Self::observer_publication_window(&error)
                        || std::time::Instant::now() + STATE_PUBLICATION_CONVERGE_STEP > deadline
                    {
                        return Err(error);
                    }
                    db.check_read_scope()?;
                    std::thread::sleep(STATE_PUBLICATION_CONVERGE_STEP);
                }
            }
        };
        db.check_read_scope()?;
        Ok(projection)
    }

    #[cfg(test)]
    pub(crate) fn child_agent_summary_observation_scoped(
        &self,
        db: &RuntimeDb,
        handle: &Handle,
    ) -> Result<lifecycle::ChildAgentSummaryObservation> {
        self.with_scoped_ready_root(db, handle, |root| self.child_summary_from_root(root, db))
    }

    #[cfg(test)]
    pub(crate) fn acquire_child_agent_summary_observation_scoped(
        &self,
        db: &RuntimeDb,
        _handle: &Handle,
    ) -> Result<lifecycle::ChildAgentSummaryObservation> {
        let root = self.observer_ready_root(db)?;
        let root = if root.scheduling.is_none() || root.scheduler_observer.is_none() {
            self.prepare_observer_root(root, db)?
        } else {
            root
        };
        let summary = self.child_summary_from_root(&root, db)?;
        db.check_read_scope()?;
        Ok(summary)
    }

    pub(super) fn child_summary_from_root(
        &self,
        root: &resident_state::AgentSnapshot,
        db: &RuntimeDb,
    ) -> Result<lifecycle::ChildAgentSummaryObservation> {
        let read = self.capture_child_observer_scheduler_from_root(root, self.now(), db)?;
        let active_task_count = task_reads::active_task_count(&read.tasks)?;
        anyhow::ensure!(
            active_task_count == read.projection.active_tasks.len(),
            "scoped child Task metadata differs from selected active facts"
        );
        let closure = Self::closure_decision_from_projection(&read.state, &read.projection, None)?;
        let active_tasks = read.projection.active_tasks.iter().collect::<Vec<_>>();
        let briefs = read.observability_briefs.iter().map(Arc::as_ref);
        let observability = lifecycle::build_child_agent_observability_with_active_tasks(
            &read.state,
            closure.waiting_reason,
            &active_tasks,
            briefs,
        )?;
        Ok(lifecycle::ChildAgentSummaryObservation {
            state: read.state.clone(),
            active_task_count,
            observability,
        })
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
