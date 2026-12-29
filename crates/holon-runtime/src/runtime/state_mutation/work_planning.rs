//! Explicit scheduler acquisition; pure decisions use resident Work/input facts.
use super::super::context_capture;
use super::*;
use crate::runtime::resident_scheduling::CapturedScheduling;
use crate::runtime_db::{
    current_query::{queue_posture_tx, SchedulerEventFacts},
    repositories::scheduler_latest_runtime_error_on,
};
use crate::types::{AgentRegistryStatus, WaitConditionKind};
use crate::{
    runtime::{
        input_evidence_budget::InputEvidenceBudgetLedger,
        mutation_owner::MutationOwnerError,
        resident_input_evidence::{
            InputEvidenceFamily as Family, InputEvidenceKey as Key, InputWindowSelector,
            PreparedInputEvidence,
        },
        resident_work::{
            CanonicalWorkRecord, CapturedWork, WorkCaptureRequest, WorkFamily, WorkKey,
        },
        scheduler::{SchedulerAgentSnapshot, SchedulerObservations, SchedulerProjection},
        task_reads::active_task_records,
    },
    runtime_db::{
        context_inputs::ContextDurableRead, input_evidence_snapshot::InputEvidenceLoadRequest,
    },
};
use std::collections::{BTreeMap, BTreeSet};

const CHILD_OBSERVER_PUBLICATION_RETRIES: usize = 2;

pub(crate) struct PreparedSchedulerRead {
    pub state: Arc<AgentState>,
    pub projection: SchedulerProjection,
    pub(in crate::runtime) triggers: super::super::scheduling_reads::OwnedSchedulingTriggers,
    pub work: CapturedWork,
    pub inputs: super::super::resident_input_evidence::CapturedInputEvidence,
    pub scheduling: super::super::resident_scheduling::CapturedScheduling,
    pub tasks: super::super::resident_task::CapturedTasks,
    /// Original consumed-reply/owner predicate, acquired under this reservation.
    pub recovered_replies: BTreeSet<String>,
    pub scheduling_posture: crate::types::AgentPostureProjection,
    pub active_waits: Vec<WaitConditionRecord>,
    pub advisories: Vec<super::super::scheduler::SchedulingAdvisory>,
    pub observability_briefs: Vec<Arc<BriefRecord>>,
}

pub(crate) struct ObserverSchedulerRead {
    pub state: Arc<AgentState>,
    pub projection: SchedulerProjection,
    pub(in crate::runtime) triggers: super::super::scheduling_reads::OwnedSchedulingTriggers,
    pub work: CapturedWork,
    pub scheduling: super::super::resident_scheduling::CapturedScheduling,
    pub tasks: super::super::resident_task::CapturedTasks,
    pub scheduling_posture: crate::types::AgentPostureProjection,
    pub active_waits: Vec<WaitConditionRecord>,
    pub advisories: Vec<super::super::scheduler::SchedulingAdvisory>,
    pub observability_briefs: Vec<Arc<BriefRecord>>,
}

pub(crate) struct ColdSchedulerFacts {
    pub projection: SchedulerProjection,
    pub posture: crate::types::AgentPostureProjection,
    pub active_waits: Vec<WaitConditionRecord>,
    pub briefs: Vec<Arc<BriefRecord>>,
}

fn active_state_work_queue_for(
    state: &AgentState,
    work: &CapturedWork,
    triggers: &[ExternalTriggerRecord],
) -> Result<(super::super::resident_work::StateWorkQueue, usize)> {
    let mut ranked = work.active_state_work_ranks(state, triggers)?;
    let total = ranked.len();
    if let Some(index) = ranked
        .iter()
        .position(|rank| state.current_work_item_id.as_deref() == Some(rank.work_item.id.as_str()))
    {
        ranked[..=index].rotate_right(1);
    }
    ranked.truncate(super::super::resident_work::STATE_ACTIVE_WORK_ITEM_LIMIT);
    let queue = work.state_work_queue_from_ranks(state, triggers, &ranked)?;
    Ok((queue, total))
}

impl PreparedSchedulerRead {
    #[cfg(test)]
    pub(in crate::runtime) fn active_state_work_queue(
        &self,
    ) -> Result<(super::super::resident_work::StateWorkQueue, usize)> {
        active_state_work_queue_for(&self.state, &self.work, &self.triggers.records)
    }

    pub(crate) fn into_cold_facts(self) -> Result<(ColdSchedulerFacts, CapturedScheduling)> {
        Ok((
            ColdSchedulerFacts {
                projection: self.projection,
                active_waits: self.active_waits,
                posture: self.scheduling_posture,
                briefs: self.observability_briefs,
            },
            self.scheduling,
        ))
    }
}

impl ObserverSchedulerRead {
    pub(in crate::runtime) fn active_state_work_queue(
        &self,
    ) -> Result<(super::super::resident_work::StateWorkQueue, usize)> {
        active_state_work_queue_for(&self.state, &self.work, &self.triggers.records)
    }
}

// The original command preparation still checks its durable adapter view.
// Ordinary child observability already holds one published owner root.
#[derive(Clone, Copy)]
enum SchedulerAdapterRoot<'a> {
    Revalidate,
    HeldPublication,
    ObservedPublication(&'a RuntimeDb),
    PublishedCurrent,
    PublishedState,
    PreviewPublication,
}

impl RuntimeMutation {
    pub(in crate::runtime) fn accepts_ordinary_scheduler_preparation(&self) -> bool {
        // Cleanup closes admission under this same owner reservation. Checking
        // before acquiring it lets an old loop republish domains after retirement.
        self.runtime.accepts_execution_admission()
    }

    #[inline(never)]
    pub(in crate::runtime) fn prepare_scheduler_read<'a>(
        &'a mut self,
        message: Option<&'a MessageEnvelope>,
        input_roots: BTreeSet<Key>,
        interrupted_sources: BTreeSet<String>,
        now: chrono::DateTime<Utc>,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<PreparedSchedulerRead>> + Send + 'a>,
    > {
        Box::pin(self.prepare_scheduler_read_inner(message, input_roots, interrupted_sources, now))
    }

    async fn prepare_scheduler_read_inner(
        &mut self,
        message: Option<&MessageEnvelope>,
        input_roots: BTreeSet<Key>,
        interrupted_sources: BTreeSet<String>,
        now: chrono::DateTime<Utc>,
    ) -> Result<PreparedSchedulerRead> {
        use crate::{
            runtime::{
                resident_scheduling::SchedulingCaptureRequest, versioned_domain::ScopeLiveness,
            },
            runtime_db::{
                cached_scoped_evidence_reader::CachedScopedEvidenceReader,
                input_evidence_snapshot::prepare_narrow_scheduler_inputs_tx,
            },
        };

        let mut request = WorkCaptureRequest::current();
        let mut recovery_source_ids = BTreeSet::new();
        // A resident envelope is a cache, not an independent recovery root.
        // Cold and resident Prepare both qualify just the selected source and
        // the attached execution below. Task capture keeps its own obligations.
        if let Some(source) = message {
            anyhow::ensure!(
                source.agent_id == self.state.id,
                "scheduler input scope differs"
            );
            request
                .required_trigger_message_ids
                .insert(source.id.clone());
            if super::super::task_reads::scheduler_recovery_source_required(source) {
                recovery_source_ids.insert(source.id.clone());
            }
            if source.kind == MessageKind::TaskResult {
                if let MessageOrigin::Task { task_id } = &source.origin {
                    if source.task_id.as_ref() == Some(task_id) {
                        request.required_task_ids.insert(task_id.clone());
                    }
                }
            }
        }
        if let Some(source) = message.filter(|source| source.kind == MessageKind::TaskResult) {
            if let Some(task_id) = &source.task_id {
                request.required_task_ids.insert(task_id.clone());
            }
        }
        // Queue payloads can still retain isolated legacy caller hints. Only
        // the effective current message and validated protocol roots name Work.
        if let Some(id) = message.and_then(|source| source.work_item_id.as_ref()) {
            request
                .mandatory_roots
                .insert(WorkKey::new(WorkFamily::Work, id));
        }
        if let Some(binding) = self.state.current_execution_binding.clone() {
            request.required_turn_ids.insert(binding.turn_id.clone());
            request
                .required_trigger_message_ids
                .insert(binding.source_message_id.clone());
            // Episode receipt recovery can preserve this binding while
            // invalidating Input/Work. Read its qualified source through a
            // narrow scoped DEFERRED cut backed by VersionedEvidenceCache
            // without overwriting `AgentSnapshot.input_evidence` (#6049 Stage 4).
            let root = self.capture_published_root()?;
            anyhow::ensure!(
                root.state.as_ref() == &self.candidate.state,
                "scheduler preparation cannot inspect a private candidate"
            );
            let scope = self.input_evidence_scope();
            let current = self
                .runtime
                .inner
                .runtime_db
                .read_for_preparation_labelled("scheduler.current_binding_source", |tx| {
                    let scope_read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
                    anyhow::ensure!(
                        scope_read.facts().state.as_deref() == Some(root.state.as_ref())
                            && scope_read.facts().control_revision.is_some(),
                        "scheduler binding source canonical State differs from the published root"
                    );
                    let reader = CachedScopedEvidenceReader::new(
                        tx,
                        scope.clone(),
                        &scope_read,
                        ScopeLiveness::ActiveOnly,
                        scope_read.facts().control_revision,
                    )?;
                    reader
                        .message_by_id(&binding.source_message_id)?
                        .context("scheduler current source is unavailable")
                })?;
            let after_root = self.capture_published_root()?;
            anyhow::ensure!(
                after_root.token == root.token
                    && after_root.state == root.state
                    && after_root.token.owner_epoch
                        == self.reservations[self.primary_index].owner_epoch(),
                "scheduler binding source publication changed during read"
            );
            if super::super::task_reads::scheduler_recovery_source_required(&current) {
                recovery_source_ids.insert(current.id.clone());
            }
            if current.kind == MessageKind::TaskResult {
                if let MessageOrigin::Task { task_id } = &current.origin {
                    if current.task_id.as_ref() == Some(task_id)
                        && !request.required_task_ids.contains(task_id)
                    {
                        request.required_task_ids.insert(task_id.clone());
                    }
                }
            }
        }
        for key in &input_roots {
            if key.family == Family::WorkExecution {
                request
                    .mandatory_roots
                    .insert(WorkKey::new(WorkFamily::Work, &key.id));
            }
        }
        self.prepare_owner_scheduling_only_request(&SchedulingCaptureRequest::current())
            .await?;
        if self.scheduler_observer.is_none() {
            self.prepare_owner_scheduler_observer().await?;
        }
        {
            let tasks = super::super::task_reads::scheduler_task_request(
                &request,
                self.tasks.as_ref().map(|tasks| tasks.coverage()),
                Some(&recovery_source_ids),
            )?;
            // Explicit acquisition for this actual message's finite Task/Wait
            // addresses. Ordinary capture below never prepares on a miss.
            let recovery_at = (!tasks.recovery_source_ids.is_empty()).then_some(now);
            self.prepare_dispatch_tasks(&tasks, recovery_at).await?;
        }
        self.prepare_owner_work_request(&request).await?;

        let root = self.capture_published_root()?;
        anyhow::ensure!(
            root.state.as_ref() == &self.candidate.state,
            "scheduler preparation cannot read a private candidate"
        );
        let scope = self.input_evidence_scope();
        // Execution inputs need live Work and explicitly addressed terminal
        // records; preserve the owner's separate display window.
        let mut exec_work_request = request.clone();
        exec_work_request.nonopen_limit = 0;
        let exec_work = root
            .work
            .as_ref()
            .ok_or(super::super::resident_work::WorkReadError::IncompleteLive)?
            .capture(&exec_work_request)?;
        let (mut roots, record_limit, byte_limit) = self.context_input_evidence_policy()?;
        roots.extend(input_roots);
        // Exact Work observations, including terminal or explicit absent execution,
        // must accompany every Work body used by canonical scheduler decisions.
        roots.extend(
            exec_work
                .records
                .iter()
                .filter_map(|record| match &record.record {
                    CanonicalWorkRecord::Work(work) => {
                        Some(Key::new(Family::WorkExecution, &work.id))
                    }
                    _ => None,
                }),
        );
        drop(exec_work);
        // The canonical planner's Work queue still includes display history;
        // that does not promote those records into execution Input roots.
        request.nonopen_limit = WorkCaptureRequest::current().nonopen_limit;
        if let Some(source) = message {
            roots.insert(Key::new(Family::Message, &source.id));
        }
        if let Some(binding) = &self.state.current_execution_binding {
            roots.insert(Key::new(Family::Message, &binding.source_message_id));
            roots.insert(Key::new(Family::Turn, &binding.turn_id));
            if let Some(attempt) = &binding.activation_id {
                roots.insert(Key::new(Family::Attempt, attempt));
            }
        }
        // This is a scheduler preparation, not prompt capture. Invalid recovery
        // metadata must still reach the canonical rejection planner.
        let mut windows = Vec::new();
        super::super::scheduler::include_scheduler_brief_window(&mut windows);
        let input_request = InputEvidenceLoadRequest {
            query: None,
            windows,
            mandatory_roots: roots,
            interrupted_sources,
            selected_completion_brief_ids: Default::default(),
            record_limit,
            byte_limit,
        };

        let mut reloaded_scheduling = false;
        let (root, work, tasks, scheduling, inputs, metadata, recovered_replies) = loop {
            let root = self.capture_published_root()?;
            anyhow::ensure!(
                root.state.as_ref() == &self.candidate.state,
                "scheduler preparation cannot read a private candidate"
            );
            let task_request = super::super::task_reads::scheduler_task_request(
                &request,
                root.tasks.as_ref().map(|tasks| tasks.coverage()),
                Some(&recovery_source_ids),
            )?;
            let resident_tasks = root
                .tasks
                .as_ref()
                .ok_or(super::super::resident_task::TaskReadError::IncompleteActive)?;
            if !task_request.recovery_source_ids.is_empty() {
                resident_tasks
                    .coverage()
                    .recovery_sources_prepared_at(&task_request.recovery_source_ids, Some(now))?;
            }
            let work = root
                .work
                .as_ref()
                .ok_or(super::super::resident_work::WorkReadError::IncompleteLive)?
                .capture(&request)?;
            let mut tasks = resident_tasks.capture(&task_request)?;
            if !task_request.recovery_source_ids.is_empty() {
                tasks.coverage.recovery_at = Some(now);
            }
            let scheduling = root
                .scheduling
                .as_ref()
                .ok_or(super::super::resident_scheduling::SchedulingReadError::IncompleteLive)?
                .capture(&SchedulingCaptureRequest::current())?;
            anyhow::ensure!(
                work.scope == scope && tasks.scope == scope && scheduling.scope == scope,
                "scheduler domains differ"
            );
            let trigger_snapshot = scheduling.clone_trigger_records()?;
            let recovery_scanner_source = message.filter(|source| {
                matches!(&source.origin, MessageOrigin::System { subsystem }
                    if subsystem == "task_result_recovery")
            });

            let read_result = self
                .runtime
                .inner
                .runtime_db
                .read_for_preparation_labelled("scheduler.prepare_read", |tx| {
                    let scope_read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
                    let facts = scope_read.facts();
                    anyhow::ensure!(
                        facts.state.as_deref() == Some(root.state.as_ref())
                            && facts.control_revision.is_some(),
                        "scheduler adapter State changed"
                    );
                    let _fenced_reader = CachedScopedEvidenceReader::new(
                        tx,
                        scope.clone(),
                        &scope_read,
                        ScopeLiveness::ActiveOnly,
                        facts.control_revision,
                    )?
                    .with_captured_work(&work, &root.state, &trigger_snapshot.records, None)?
                    .with_captured_tasks(&tasks)?
                    .with_scheduling_revision(&scheduling.scope, scheduling.revision)?;

                    let inputs = prepare_narrow_scheduler_inputs_tx(
                        tx,
                        &scope,
                        &input_request,
                        &scope_read,
                        &self.runtime.inner.input_evidence_budget,
                    )?;
                    let interrupted: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM queue_entries WHERE agent_id=?1 AND status='interrupted')",
                        [&root.state.id],
                        |row| row.get(0),
                    )?;
                    let queued = crate::runtime_db::current_query::has_queued_input(tx, &root.state.id)?;
                    let latest_error = scheduler_latest_runtime_error_on(tx, &root.state.id)?;

                    let recovered_replies = if let Some(source) = recovery_scanner_source {
                        let idle = super::super::input_consumption::read::IdleRead::new_in_tx(
                            &self.runtime,
                            tx,
                            Some(&root.state),
                        )?;
                        let mut eligible = BTreeSet::new();
                        idle.validate_task_observation(tasks.revision)?;
                        let exact =
                            super::super::task_reads::exact_recovery_metadata(source, &tasks, &work)?;
                        let candidates = if let Some(exact) = exact {
                            let mut selected = [None;
                                crate::runtime_db::task_result_settlement::TASK_RESULT_SETTLEMENT_ADMISSION_LIMIT];
                            selected[0] = Some(exact);
                            selected
                        } else {
                            super::super::task_reads::recovery_result_candidates(
                                &tasks,
                                source.work_item_id.as_deref(),
                            )?
                        };
                        idle.prepare_result_sources(
                            candidates
                                .iter()
                                .flatten()
                                .filter(|row| row.reply_message_id.is_some())
                                .map(|row| row.result_identity.as_str()),
                        )?;
                        let mut source_records = [None;
                            crate::runtime_db::task_result_settlement::TASK_RESULT_SETTLEMENT_ADMISSION_LIMIT];
                        for (slot, metadata) in source_records.iter_mut().zip(
                            candidates
                                .iter()
                                .flatten()
                                .filter(|row| row.reply_message_id.is_some()),
                        ) {
                            *slot = Some(super::super::task_reads::result_record(&tasks, metadata)?);
                        }
                        idle.prepare_reply_source_work_records(source_records.into_iter().flatten())?;
                        for metadata in candidates.into_iter().flatten() {
                            if metadata.reply_message_id.is_some() {
                                let record =
                                    super::super::task_reads::result_record(&tasks, metadata)?;
                                let exact_waiter = exact
                                    .is_some_and(|exact| exact.result_identity == record.result_identity);
                                if idle.reply_source_recoverable(record)?
                                    || (exact_waiter
                                        && idle.reply_source_available_for_exact_wait(record)?)
                                {
                                    eligible.insert(metadata.result_identity.clone());
                                }
                            }
                        }
                        eligible
                    } else {
                        BTreeSet::new()
                    };

                    Ok((inputs, (interrupted, queued, latest_error), recovered_replies))
                });
            match read_result {
                Ok((inputs, metadata, recovered_replies)) => {
                    break (
                        root,
                        work,
                        tasks,
                        scheduling,
                        inputs,
                        metadata,
                        recovered_replies,
                    );
                }
                Err(error)
                    if !reloaded_scheduling
                        && matches!(
                            error.downcast_ref::<
                                crate::runtime_db::cached_scoped_evidence_reader::ScopedEvidenceReadError,
                            >(),
                            Some(
                                crate::runtime_db::cached_scoped_evidence_reader::ScopedEvidenceReadError::SchedulingPublicationMismatch { .. },
                            )
                        ) =>
                {
                    reloaded_scheduling = true;
                    self.reload_owner_scheduling_request(&SchedulingCaptureRequest::current())
                        .await?;
                }
                Err(error) => return Err(error),
            }
        };

        // Re-verify owner and Ready publication admissibility after leaving the
        // DEFERRED read cut so a stale or superseded owner cannot plan against it.
        let current = self.capture_published_root()?;
        anyhow::ensure!(
            current.token == root.token
                && current.state == root.state
                && current.token.owner_epoch == self.reservations[self.primary_index].owner_epoch(),
            "scheduler preparation reservation/publication generation differs"
        );

        let mut read = derive_scheduler_read(
            SchedulerReadDomains {
                state: root.state.clone(),
                work,
                inputs,
                tasks,
                scheduling,
            },
            &request,
            self.queue.len(),
            now,
            metadata,
            &self.runtime.inner.input_evidence_budget,
        )?;
        read.recovered_replies = recovered_replies;
        Ok(read)
    }

    /// Ordinary read: preparation debt remains a typed error. No Work/Input
    /// loader or historical lookup is hidden behind this capture.
    pub(in crate::runtime) fn capture_scheduler_read(
        &self,
        request: &WorkCaptureRequest,
        now: chrono::DateTime<Utc>,
    ) -> Result<ObserverSchedulerRead> {
        self.capture_scheduler_read_inner(request, now, SchedulerAdapterRoot::Revalidate)
    }

    fn capture_child_observability_read(
        &self,
        now: chrono::DateTime<Utc>,
    ) -> Result<ObserverSchedulerRead> {
        self.capture_scheduler_read_inner(
            &WorkCaptureRequest::current(),
            now,
            SchedulerAdapterRoot::HeldPublication,
        )
    }

    fn capture_scheduler_read_inner(
        &self,
        request: &WorkCaptureRequest,
        now: chrono::DateTime<Utc>,
        adapter_root: SchedulerAdapterRoot<'_>,
    ) -> Result<ObserverSchedulerRead> {
        let root = self.capture_published_root()?;
        self.runtime.capture_scheduler_read_from_root(
            root.as_ref(),
            self.queue.len(),
            request,
            None,
            now,
            adapter_root,
        )
    }
}

impl RuntimeHandle {
    pub(in crate::runtime) fn capture_state_scheduler_from_root(
        &self,
        root: &super::super::resident_state::AgentSnapshot,
        now: chrono::DateTime<Utc>,
    ) -> Result<ObserverSchedulerRead> {
        self.capture_observer_scheduler_from_root(root, now, SchedulerAdapterRoot::PublishedState)
    }

    pub(in crate::runtime) fn capture_operator_scheduler_from_root(
        &self,
        root: &super::super::resident_state::AgentSnapshot,
        now: chrono::DateTime<Utc>,
    ) -> Result<ObserverSchedulerRead> {
        self.capture_observer_scheduler_from_root(root, now, SchedulerAdapterRoot::PublishedCurrent)
    }

    pub(in crate::runtime) fn capture_child_observer_scheduler_from_root(
        &self,
        root: &super::super::resident_state::AgentSnapshot,
        now: chrono::DateTime<Utc>,
        db: &RuntimeDb,
    ) -> Result<ObserverSchedulerRead> {
        let mut refreshed_root = None;
        for attempt in 0..=CHILD_OBSERVER_PUBLICATION_RETRIES {
            let read_root = refreshed_root.as_deref().unwrap_or(root);
            let read = self.capture_observer_scheduler_from_root(
                read_root,
                now,
                SchedulerAdapterRoot::ObservedPublication(db),
            )?;
            db.check_read_scope()?;
            if read_root
                .current
                .as_ref()
                .and_then(|current| current.query.as_ref())
                .is_some()
            {
                return Ok(read);
            }

            let current = self.observer_ready_root(db)?;
            if current.token == read_root.token {
                return Ok(read);
            }
            if attempt == CHILD_OBSERVER_PUBLICATION_RETRIES {
                return Err(crate::runtime_db::RuntimeDbRetryableError::new(
                    "child observer publication",
                    db.path(),
                    "publication changed during read",
                )
                .into());
            }
            refreshed_root = Some(current);
        }
        unreachable!("child observer publication retry loop always returns")
    }

    fn capture_observer_scheduler_from_root(
        &self,
        root: &super::super::resident_state::AgentSnapshot,
        now: chrono::DateTime<Utc>,
        adapter_root: SchedulerAdapterRoot<'_>,
    ) -> Result<ObserverSchedulerRead> {
        let read = self
            .capture_scheduler_read_from_root(
                root,
                root.state.pending,
                &WorkCaptureRequest::current(),
                None,
                now,
                adapter_root,
            )
            .map_err(|error| {
                // A synchronous observer cannot prepare the owner; keep the typed
                // preparation debt retryable instead of leaking it as `unknown`.
                crate::runtime::operator_state::normalize_state_publication_error(
                    error,
                    &self.inner.runtime_db,
                )
            })?;
        Ok(read)
    }

    fn capture_scheduler_read_from_root(
        &self,
        root: &super::super::resident_state::AgentSnapshot,
        queue_len: usize,
        request: &WorkCaptureRequest,
        recovery_source_ids: Option<&BTreeSet<String>>,
        now: chrono::DateTime<Utc>,
        adapter_root: SchedulerAdapterRoot<'_>,
    ) -> Result<ObserverSchedulerRead> {
        let scope = super::super::resident_input_evidence::InputEvidenceScope {
            agent_id: self.inner.mutation_owner.agent_id().to_owned(),
            identity_incarnation: self.inner.identity_incarnation,
        };
        // Task/Work/Observer/State all come from one final publication.
        let task_request = super::super::task_reads::scheduler_task_request(
            request,
            root.tasks.as_ref().map(|tasks| tasks.coverage()),
            recovery_source_ids,
        )?;
        if !task_request.recovery_source_ids.is_empty() {
            let tasks = root
                .tasks
                .as_ref()
                .ok_or(super::super::resident_task::TaskReadError::IncompleteActive)?;
            tasks
                .coverage()
                .recovery_sources_prepared_at(&task_request.recovery_source_ids, Some(now))?;
        }
        let (state, work, observer, mut tasks) =
            root.capture_scheduler_task_domains(&scope, request, &task_request)?;
        // Freeze the consumer's clock in this owned view, not the resident root.
        if !task_request.recovery_source_ids.is_empty() {
            tasks.coverage.recovery_at = Some(now);
        }
        anyhow::ensure!(
            work.scope == scope && observer.belongs_to(&scope) && tasks.scope == scope,
            "scheduler domains differ"
        );
        let scheduling = super::super::scheduling_reads::SchedulingReadSnapshot {
            token: root.token,
            state: root.state.clone(),
            scheduling: root
                .scheduling
                .as_ref()
                .ok_or(super::super::resident_scheduling::SchedulingReadError::IncompleteLive)?
                .capture(&super::super::resident_scheduling::SchedulingCaptureRequest::current())?,
        };
        anyhow::ensure!(
            scheduling.state == state && scheduling.scheduling.scope == scope,
            "scheduler Scheduling publication differs"
        );
        let cached_observation =
            matches!(adapter_root, SchedulerAdapterRoot::ObservedPublication(_))
                && root
                    .current
                    .as_ref()
                    .and_then(|current| current.query.as_ref())
                    .is_some();
        let (has_interrupted_replay, has_queued_input, latest_error) = if matches!(
            adapter_root,
            SchedulerAdapterRoot::PreviewPublication | SchedulerAdapterRoot::PublishedState
        ) {
            let queue = root
                .queue_posture
                .context("preview Queue facts are unpublished")?;
            let events = root
                .scheduler_events
                .context("preview Event facts are unpublished")?;
            (
                queue.has_interrupted,
                queue.has_queued,
                events.latest_runtime_error,
            )
        } else if matches!(adapter_root, SchedulerAdapterRoot::PublishedCurrent)
            || cached_observation
        {
            let query = root
                .current
                .as_ref()
                .and_then(|current| current.query.as_ref())
                .context("Current scheduler metadata needs preparation")?;
            query.validate_binding(&scope, &self.inner.input_evidence_budget)?;
            let metadata = query.scheduler;
            (
                metadata.has_interrupted_replay,
                metadata.has_queued_input,
                metadata.latest_runtime_error,
            )
        } else {
            let read_metadata = |tx: &rusqlite::Transaction<'_>| {
                let durable = ContextDurableRead::new(tx, &state.id);
                if matches!(adapter_root, SchedulerAdapterRoot::Revalidate) {
                    let scope_read = durable.scope_read()?;
                    let facts = scope_read.facts();
                    anyhow::ensure!(
                        facts.state.as_deref() == Some(state.as_ref())
                            && facts.control_revision.is_some(),
                        "scheduler adapter State changed"
                    );
                    let identity = facts
                        .identity
                        .as_ref()
                        .context("scheduler adapter identity missing")?;
                    anyhow::ensure!(
                        identity.agent_id == scope.agent_id
                            && identity.incarnation == scope.identity_incarnation
                            && identity.status == AgentRegistryStatus::Active,
                        "scheduler adapter identity differs"
                    );
                    crate::runtime_db::work_snapshot::validate_work_domain_observation_with_scope_tx(
                        tx,
                        &scope,
                        work.revision,
                        &scope_read,
                    )?;
                    crate::runtime_db::task_snapshot::validate_task_domain_observation_with_scope_tx(
                        tx,
                        &scope,
                        tasks.revision,
                        &scope_read,
                    )?;
                }
                let interrupted: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM queue_entries WHERE agent_id=?1 AND status='interrupted')", [&state.id], |row| row.get(0))?;
                let queued = crate::runtime_db::current_query::has_queued_input(tx, &state.id)?;
                let latest_error = scheduler_latest_runtime_error_on(tx, &state.id)?;
                Ok((interrupted, queued, latest_error))
            };
            if let SchedulerAdapterRoot::ObservedPublication(db) = adapter_root {
                db.with_read(|connection| {
                    let tx = connection.transaction()?;
                    let metadata = read_metadata(&tx)?;
                    tx.commit()?;
                    Ok(metadata)
                })?
            } else {
                self.inner.runtime_db.read_for_preparation(read_metadata)?
            }
        };
        derive_observer_scheduler_read(
            state,
            work,
            &observer,
            tasks,
            scheduling.scheduling,
            request,
            queue_len,
            now,
            (has_interrupted_replay, has_queued_input, latest_error),
        )
    }
}

impl RuntimeHandle {
    pub(in crate::runtime) async fn preview_closure_decision(
        &self,
    ) -> Result<crate::types::ClosureDecision> {
        let db = &self.inner.runtime_db;
        db.check_read_scope()?;
        let root = match self.inner.mutation_owner.capture() {
            Ok(root) => root,
            Err(MutationOwnerError::NeedsReconcile(_)) => None,
            Err(error) => return Err(error.into()),
        };
        if let Some(root) = root {
            if self.preview_scheduler_has_facts(&root)? {
                match self.preview_closure_from_root(&root) {
                    Err(error) if preview_scheduler_needs_domains(&error) => {}
                    result => return result,
                }
            }
        }

        let mut mutation = self.begin_context_capture().await?;
        let mut root = mutation.capture_published_root()?;
        if !self.preview_scheduler_has_facts(&root)? {
            root = mutation.prepare_preview_scheduler_facts(&root).await?;
        }
        match self.preview_closure_from_root(&root) {
            Err(error) if preview_scheduler_needs_domains(&error) => {}
            result => return result,
        }
        drop(root);
        mutation.prepare_preview_scheduler_domains().await?;
        self.preview_closure_from_root(mutation.capture_published_root()?.as_ref())
    }

    pub(in crate::runtime) fn preview_scheduler_has_facts(
        &self,
        root: &super::super::resident_state::AgentSnapshot,
    ) -> Result<bool> {
        if let Some(identity) = &root.identity {
            anyhow::ensure!(
                identity.agent_id == root.state.id
                    && identity.incarnation == root.token.identity_incarnation
                    && identity.status == AgentRegistryStatus::Active,
                "preview scheduler identity is outside the active publication scope"
            );
            Ok(root.queue_posture.is_some()
                && root.scheduler_events.is_some_and(|events| {
                    events.event_cursor
                        >= self.inner.scheduler_audit_frontier.load(Ordering::Acquire)
                }))
        } else {
            Ok(false)
        }
    }

    pub(in crate::runtime) fn preview_closure_from_root(
        &self,
        root: &super::super::resident_state::AgentSnapshot,
    ) -> Result<crate::types::ClosureDecision> {
        let read = self.capture_observer_scheduler_from_root(
            root,
            self.now(),
            SchedulerAdapterRoot::PreviewPublication,
        )?;
        Self::closure_decision_from_projection(&read.state, &read.projection, None)
    }
}

fn preview_scheduler_needs_domains(error: &anyhow::Error) -> bool {
    use super::super::{
        resident_input_evidence::InputEvidenceReadError, resident_scheduling::SchedulingReadError,
        resident_state::SchedulerObserverReadError, resident_task::TaskReadError,
        resident_work::WorkReadError,
    };
    use crate::runtime_db::input_evidence_snapshot::InputEvidenceSnapshotError;
    matches!(
        error.downcast_ref::<WorkReadError>(),
        Some(WorkReadError::IncompleteLive | WorkReadError::WindowExpansion { .. })
    ) || matches!(
        error.downcast_ref::<TaskReadError>(),
        Some(TaskReadError::IncompleteActive | TaskReadError::IncompleteResults)
    ) || matches!(
        error.downcast_ref::<SchedulingReadError>(),
        Some(SchedulingReadError::IncompleteLive | SchedulingReadError::NeedsHistory)
    ) || error.is::<SchedulerObserverReadError>()
        || error.is::<InputEvidenceReadError>()
        || matches!(
            error.downcast_ref::<InputEvidenceSnapshotError>(),
            Some(
                InputEvidenceSnapshotError::NeedsPreparation { .. }
                    | InputEvidenceSnapshotError::PreparationFailed { .. }
            )
        )
}

impl RuntimeMutation {
    pub(in crate::runtime) async fn prepare_preview_scheduler_facts(
        &mut self,
        root: &Arc<super::super::resident_state::AgentSnapshot>,
    ) -> Result<Arc<super::super::resident_state::AgentSnapshot>> {
        let observed = root.clone();
        let db = &self.runtime.inner.runtime_db;
        let (identity, queue, events) = db
            .with_read_async(move |connection| {
                let tx = connection.transaction()?;
                let id = &observed.state.id;
                let facts = ContextDurableRead::new(&tx, id).scope_facts()?;
                anyhow::ensure!(
                    facts.state.as_ref().is_some_and(|durable| {
                        context_capture::preview_durable_state_matches_publication(
                            durable,
                            &observed.state,
                        )
                    }) && facts.control_revision.is_some(),
                    "preview scheduler durable State differs from its publication"
                );
                let identity = facts
                    .identity
                    .context("preview scheduler identity is missing")?;
                anyhow::ensure!(
                    identity.agent_id == *id
                        && identity.incarnation == observed.token.identity_incarnation
                        && identity.status == AgentRegistryStatus::Active
                        && observed
                            .identity
                            .as_deref()
                            .is_none_or(|published| published == &identity),
                    "preview scheduler durable identity differs from its publication"
                );
                let queue = match observed.queue_posture {
                    Some(queue) => queue,
                    None => queue_posture_tx(&tx, id)?,
                };
                let events = SchedulerEventFacts::read(&tx, id)?;
                tx.commit()?;
                Ok((
                    observed
                        .identity
                        .clone()
                        .unwrap_or_else(|| Arc::new(identity)),
                    queue,
                    events,
                ))
            })
            .await?;
        db.check_read_scope()?;
        let next = self.reservations[self.primary_index]
            .publish_prepared_scheduler_facts(root, identity, queue, events)?;
        self.queue_posture = Some(queue);
        self.scheduler_events = Some(events);
        Ok(next)
    }

    async fn prepare_preview_scheduler_domains(&mut self) -> Result<()> {
        use super::super::{
            resident_scheduling::SchedulingCaptureRequest, resident_task::TaskCaptureRequest,
        };
        self.prepare_owner_work_request(&WorkCaptureRequest::current())
            .await?;
        self.prepare_owner_task_request(&TaskCaptureRequest::current())
            .await?;
        if self.scheduler_observer.is_none() {
            self.prepare_owner_scheduler_observer().await?;
        }
        self.prepare_owner_scheduling_only_request(&SchedulingCaptureRequest::current())
            .await
    }
}

impl RuntimeHandle {
    #[cfg(test)]
    pub(in crate::runtime) async fn prepare_idle_scheduler_projection(
        &self,
    ) -> Result<Option<PreparedSchedulerRead>> {
        self.prepare_idle_scheduler_projection_with_replies(
            &mut super::super::scheduler_executor::WaitingReplyQueue::default(),
        )
        .await
    }

    #[inline(never)]
    pub(in crate::runtime) fn prepare_idle_scheduler_projection_with_replies<'a>(
        &'a self,
        waiting: &'a mut super::super::scheduler_executor::WaitingReplyQueue,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<Option<PreparedSchedulerRead>>> + Send + 'a>,
    > {
        Box::pin(async move {
            let mut mutation = self.begin_mutation().await?;
            if !mutation.accepts_ordinary_scheduler_preparation()
                || waiting.has_eligible_input(&mutation)
                || mutation.state.current_run_id.is_some()
                || !waiting.is_current(&mutation)?
            {
                return Ok(None);
            }
            let mut read = mutation
                .prepare_scheduler_read(None, Default::default(), Default::default(), self.now())
                .await?;
            if !waiting.ids.is_empty() {
                read.projection.queue_len = 0;
                waiting.token = Some(mutation.capture_published_root()?.token);
            }
            Ok(Some(read))
        })
    }

    #[inline(never)]
    pub(in crate::runtime) fn capture_scheduler_projection(
        &self,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<ObserverSchedulerRead>> + Send + '_>,
    > {
        Box::pin(self.capture_scheduler_projection_inner())
    }

    async fn capture_scheduler_projection_inner(&self) -> Result<ObserverSchedulerRead> {
        let mutation = self.begin_mutation().await?;
        mutation.capture_scheduler_read(&WorkCaptureRequest::current(), self.now())
    }

    #[inline(never)]
    pub(in crate::runtime) fn capture_child_observability_projection(
        &self,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<ObserverSchedulerRead>> + Send + '_>,
    > {
        Box::pin(async move {
            // No preparation or SQL root refresh: State/Task/Work/Observer are
            // selected from this one Ready publication under its actual owner.
            let mutation = self.begin_mutation().await?;
            mutation.capture_child_observability_read(self.now())
        })
    }
}

pub(crate) struct SchedulerReadDomains {
    pub state: Arc<AgentState>,
    pub work: CapturedWork,
    pub inputs: super::super::resident_input_evidence::CapturedInputEvidence,
    pub tasks: super::super::resident_task::CapturedTasks,
    pub scheduling: CapturedScheduling,
}

#[allow(clippy::too_many_arguments)]
fn derive_scheduler_projection_core(
    state: &Arc<AgentState>,
    work: &CapturedWork,
    tasks: &super::super::resident_task::CapturedTasks,
    scheduling: &CapturedScheduling,
    request: &WorkCaptureRequest,
    queue_len: usize,
    now: chrono::DateTime<Utc>,
    metadata: (bool, bool, Option<chrono::DateTime<Utc>>),
    latest_success: Option<chrono::DateTime<Utc>>,
    execution_snapshot: Option<crate::domain::execution_protocol::ExecutionProtocolState>,
) -> Result<(
    SchedulerProjection,
    super::super::scheduling_reads::OwnedSchedulingTriggers,
    crate::types::AgentPostureProjection,
    Vec<WaitConditionRecord>,
    Vec<super::super::scheduler::SchedulingAdvisory>,
)> {
    let triggers = scheduling.clone_trigger_records()?;
    let active_timers = scheduling.active_timer_count()?;
    let (has_interrupted_replay, has_queued_input, latest_error) = metadata;
    let task_refs = active_task_records(tasks)?;
    let active_tasks = task_refs.into_iter().cloned().collect::<Vec<_>>();
    let unresolved = work.unresolved_wait_conditions()?;
    let active_wait_refs = work.context_active_wait_conditions()?;
    let active_waits = active_wait_refs.into_iter().cloned().collect::<Vec<_>>();
    let mut activation_waits = unresolved
        .into_iter()
        .map(|wait| (wait.id.as_str(), wait.clone()))
        .collect::<BTreeMap<_, _>>();
    // Only accepted/current sources can use resolved Task Waits. Full live
    // unresolved coverage is separate and cannot prove historical absence.
    for id in &request.required_task_ids {
        for wait in work.waits_for_task(id)? {
            if wait.status == WaitConditionStatus::Resolved && wait.kind == WaitConditionKind::Task
            {
                activation_waits.insert(wait.id.as_str(), wait.clone());
            }
        }
    }
    for id in &request.required_trigger_message_ids {
        for wait in work.waits_triggered_by(id)? {
            if wait.status == WaitConditionStatus::Resolved && wait.kind == WaitConditionKind::Task
            {
                activation_waits.insert(wait.id.as_str(), wait.clone());
            }
        }
    }
    let runtime_error =
        latest_error.is_some_and(|at| latest_success.is_none_or(|success| at > success));
    let ranked_work = work.queue_work_ranks(state, &triggers.records)?;
    let work_selection = work.scheduler_work_selection(state, &ranked_work)?;
    let mut activation_waits = activation_waits.into_values().collect::<Vec<_>>();
    // latest_for_agent orders the canonical activation set by ID.
    activation_waits.sort_by(|left, right| left.id.cmp(&right.id));
    let scheduling_posture =
        work.scheduler_work_posture(state, has_queued_input, &ranked_work, active_waits.iter())?;
    let projection = SchedulerProjection::from_selected_observations(
        SchedulerAgentSnapshot::from_state(state),
        queue_len,
        work_selection,
        SchedulerObservations {
            active_tasks,
            has_interrupted_replay,
            active_wait_conditions: &active_waits,
            activation_waits,
            execution_snapshot,
            active_timers,
            runtime_error,
        },
        now,
    );
    let advisories = super::super::scheduler::scheduling_advisories_for_selected_facts(
        state,
        &projection,
        &scheduling_posture,
        &active_waits,
    );
    Ok((
        projection,
        triggers,
        scheduling_posture,
        active_waits,
        advisories,
    ))
}

#[allow(clippy::too_many_arguments)]
fn derive_observer_scheduler_read(
    state: Arc<AgentState>,
    work: CapturedWork,
    observer: &super::super::resident_state::SchedulerObserverFacts,
    tasks: super::super::resident_task::CapturedTasks,
    scheduling: CapturedScheduling,
    request: &WorkCaptureRequest,
    queue_len: usize,
    now: chrono::DateTime<Utc>,
    metadata: (bool, bool, Option<chrono::DateTime<Utc>>),
) -> Result<ObserverSchedulerRead> {
    let scope = work.scope.clone();
    anyhow::ensure!(
        observer.belongs_to(&scope)
            && tasks.scope == scope
            && scheduling.scope == scope
            && state.id == scope.agent_id,
        "scheduler selected domains differ"
    );
    let (projection, triggers, scheduling_posture, active_waits, advisories) =
        derive_scheduler_projection_core(
            &state,
            &work,
            &tasks,
            &scheduling,
            request,
            queue_len,
            now,
            metadata,
            observer.latest_success_at(),
            observer.execution_snapshot(),
        )?;
    Ok(ObserverSchedulerRead {
        state,
        projection,
        triggers,
        work,
        scheduling,
        tasks,
        scheduling_posture,
        active_waits,
        advisories,
        observability_briefs: observer.observability_briefs(),
    })
}

pub(crate) fn derive_scheduler_read(
    domains: SchedulerReadDomains,
    request: &WorkCaptureRequest,
    queue_len: usize,
    now: chrono::DateTime<Utc>,
    metadata: (bool, bool, Option<chrono::DateTime<Utc>>),
    _ledger: &InputEvidenceBudgetLedger,
) -> Result<PreparedSchedulerRead> {
    let SchedulerReadDomains {
        state,
        work,
        inputs,
        tasks,
        scheduling,
    } = domains;
    let scope = work.scope.clone();
    anyhow::ensure!(
        inputs.scope == scope
            && tasks.scope == scope
            && scheduling.scope == scope
            && state.id == scope.agent_id,
        "scheduler selected domains differ"
    );
    let briefs = inputs.window(
        &InputWindowSelector::RecentBriefs,
        super::super::scheduler::SCHEDULER_BRIEF_LIMIT,
    )?;
    let latest_success = briefs
        .iter()
        .filter_map(|record| match &record.record {
            PreparedInputEvidence::Brief(brief) if brief.kind.is_success() => {
                Some(brief.created_at)
            }
            _ => None,
        })
        .max();
    let execution_snapshot = inputs.execution_state_if_initialized()?;
    let (projection, triggers, scheduling_posture, active_waits, advisories) =
        derive_scheduler_projection_core(
            &state,
            &work,
            &tasks,
            &scheduling,
            request,
            queue_len,
            now,
            metadata,
            latest_success,
            execution_snapshot,
        )?;
    let omitted = briefs.len().saturating_sub(16);
    let observability_briefs = briefs
        .into_iter()
        .skip(omitted)
        .filter_map(|record| match &record.record {
            PreparedInputEvidence::Brief(brief) => Some(Arc::new(brief.clone())),
            _ => None,
        })
        .collect();
    Ok(PreparedSchedulerRead {
        state,
        projection,
        triggers,
        work,
        inputs,
        scheduling,
        tasks,
        recovered_replies: BTreeSet::new(),
        scheduling_posture,
        active_waits,
        advisories,
        observability_briefs,
    })
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "work_planning_tests.rs"]
mod tests;

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "scheduler_stage4_tests.rs"]
mod stage4_tests;

#[cfg(any(test, feature = "http-test-support"))]
#[path = "work_planning_test_support.rs"]
pub(crate) mod test_support;
