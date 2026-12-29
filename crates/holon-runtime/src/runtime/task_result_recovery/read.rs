//! Named recovery acquisition. Decisions retain selected facts, never an owner.
use super::*;
use crate::runtime::{
    resident_input_evidence::{
        CapturedInputEvidence, InputEvidenceFamily as Family, InputEvidenceKey as Key,
        InputEvidenceScope, PreparedInputEvidence,
    },
    resident_task::{
        CanonicalTaskFact, CapturedTasks, TaskCaptureRequest, TaskFamily, TaskKey, TaskReadError,
        TaskResultMetadata,
    },
    resident_work::{
        CanonicalWorkRecord, CapturedWork, WorkCaptureRequest, WorkFamily, WorkKey, WorkReadError,
    },
    state_mutation::RuntimeMutation,
};
use crate::runtime_db::{
    context_inputs::ContextDurableRead,
    input_evidence_snapshot::InputEvidenceLoadRequest,
    task_result_settlement::{TaskResultSettlementRecord, TaskResultSettlementState},
};
use crate::types::AgentRegistryStatus;
use rusqlite::{params, OptionalExtension, Transaction};
use std::collections::BTreeSet;

/// Fixed-size borrowed selection preserves the original SQL LIMIT without an
/// all-unsettled temporary allocation. The metadata namespace remains complete.
pub(super) fn due_results<'a>(
    coverage: &'a super::super::resident_task::TaskCoverage,
    runtime: &RuntimeHandle,
    now: chrono::DateTime<Utc>,
) -> Result<[Option<&'a TaskResultMetadata>; RESULT_RECHECK_LIMIT]> {
    let probes = runtime.inner.task_result_probes.lock().unwrap();
    select_due_results(coverage, &probes, now)
}

pub(super) fn select_due_results<'a>(
    coverage: &'a super::super::resident_task::TaskCoverage,
    probes: &TaskResultProbes,
    now: chrono::DateTime<Utc>,
) -> Result<[Option<&'a TaskResultMetadata>; RESULT_RECHECK_LIMIT]> {
    anyhow::ensure!(
        coverage.unsettled_complete,
        TaskReadError::IncompleteResults
    );
    let mut selected = [None; RESULT_RECHECK_LIMIT];
    for id in &coverage.unsettled_result_ids {
        let row = coverage.result_metadata.get(id).ok_or_else(|| {
            TaskReadError::NeedsPreparation(TaskKey::new(TaskFamily::ResultSettlement, id))
        })?;
        anyhow::ensure!(
            row.result_identity == *id,
            "Task result metadata identity differs"
        );
        let Some(deadline) = probes.deadline(row, coverage.result_revision(id)) else {
            continue;
        };
        if deadline.timestamp_millis() > now.timestamp_millis()
            || row.activation_open
            || row.state == TaskResultSettlementState::Settled
        {
            continue;
        }
        let order = (
            deadline.timestamp_millis(),
            row.created_at.timestamp_millis(),
            &row.result_identity,
        );
        if let Some(index) = selected.iter().position(|old: &Option<(_, _)>| {
            old.as_ref().is_none_or(|(previous, _)| order < *previous)
        }) {
            selected[index..].rotate_right(1);
            selected[index] = Some((order, row));
        }
    }
    Ok(selected.map(|entry| entry.map(|(_, row)| row)))
}

#[derive(Clone)]
struct QueueObservation {
    /// Original Message SQL order reversed, restricted to still-active Queue IDs.
    ids: Vec<String>,
}

/// The adapter acquires only active queue addresses; Message bodies are qualified
/// Input facts.
fn queue_observation_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    state: &AgentState,
    work_revision: Option<u64>,
    task_revision: Option<u64>,
) -> Result<QueueObservation> {
    let _span = tracing::info_span!("task_result_recovery_queue_read", agent_id=%scope.agent_id,
        identity_incarnation=scope.identity_incarnation)
    .entered();
    let mut timer = crate::diagnostics::attribution::TASK_RESULT_RECOVERY_QUEUE.start();
    let scope_read = ContextDurableRead::new(tx, &scope.agent_id).scope_read()?;
    let facts = scope_read.facts();
    anyhow::ensure!(
        facts.state.as_deref() == Some(state) && facts.control_revision.is_some(),
        "recovery adapter State changed"
    );
    let identity = facts
        .identity
        .as_ref()
        .context("recovery adapter identity missing")?;
    anyhow::ensure!(
        identity.agent_id == scope.agent_id
            && identity.incarnation == scope.identity_incarnation
            && identity.status == AgentRegistryStatus::Active,
        "recovery adapter identity differs"
    );
    if let Some(revision) = work_revision {
        crate::runtime_db::work_snapshot::validate_work_domain_observation_with_scope_tx(
            tx,
            scope,
            revision,
            &scope_read,
        )?;
    }
    if let Some(revision) = task_revision {
        crate::runtime_db::task_snapshot::validate_task_domain_observation_with_scope_tx(
            tx,
            scope,
            revision,
            &scope_read,
        )?;
    }
    let ids = crate::runtime_db::task_result_queue::addresses(tx, &scope.agent_id)?;
    timer.rows(ids.len());
    anyhow::ensure!(
        ids.iter().all(|id| !id.is_empty()),
        "recovery Queue scalar observation differs"
    );
    Ok(QueueObservation { ids })
}

fn source_message<'a>(inputs: &'a CapturedInputEvidence, id: &str) -> Result<&'a MessageEnvelope> {
    let key = Key::new(Family::Message, id);
    match inputs.lookup(&key)?.map(|row| &row.record) {
        Some(PreparedInputEvidence::Message(message)) => Ok(message),
        _ => anyhow::bail!("recovery source Message is unavailable: {id}"),
    }
}

fn outstanding<'a>(
    inputs: &'a CapturedInputEvidence,
    queue: &'a QueueObservation,
    work_item_id: Option<&str>,
    owner_key: &str,
) -> Result<Option<&'a str>> {
    for id in &queue.ids {
        let message = source_message(inputs, id)?;
        if matches!(&message.origin, MessageOrigin::System{subsystem} if subsystem=="task_result_recovery")
            && message.authority_class == AuthorityClass::RuntimeInstruction
            && message.work_item_id.as_deref() == work_item_id
            && message
                .source_refs
                .get("task_result_owner_key")
                .map(String::as_str)
                == Some(owner_key)
        {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

pub(super) struct RecoveryRead {
    pub state: Arc<AgentState>,
    pub tasks: CapturedTasks,
    due: Vec<String>,
    pub work: CapturedWork,
    pub inputs: CapturedInputEvidence,
    queue: QueueObservation,
    processed_replies: BTreeSet<String>,
    dropped_replies: BTreeSet<String>,
    recoverable_replies: BTreeSet<String>,
}

impl RecoveryRead {
    pub(super) fn due(&self) -> impl Iterator<Item = &TaskResultMetadata> + Clone {
        self.due
            .iter()
            .filter_map(|id| self.tasks.coverage.result_metadata.get(id))
    }

    pub(super) fn record<'a>(
        &'a self,
        metadata: &TaskResultMetadata,
    ) -> Result<&'a TaskResultSettlementRecord> {
        let key = TaskKey::new(TaskFamily::ResultSettlement, &metadata.result_identity);
        let row = self
            .tasks
            .lookup(&key)?
            .ok_or(TaskReadError::NeedsPreparation(key))?;
        row.validate(&self.tasks.scope)?;
        let CanonicalTaskFact::ResultSettlement(record) = &row.fact else {
            anyhow::bail!("recovery Result family differs")
        };
        anyhow::ensure!(
            metadata.matches_record(record),
            "recovery Result metadata differs from body"
        );
        Ok(record)
    }
    pub(super) fn source_message(&self, id: &str) -> Result<&MessageEnvelope> {
        source_message(&self.inputs, id)
    }
    pub(super) fn invalid_result(&self, id: &str) -> Result<bool> {
        Ok(matches!(
            &self.tasks.result_dependency(id)?.relation,
            crate::runtime::resident_task::TaskResultDependencyRelation::Invalid { .. }
        ))
    }
    pub(super) fn terminal_reentry(&self, result_id: &str) -> Result<bool> {
        let crate::runtime::resident_task::TaskResultDependencyRelation::QualifiedCurrent { task } =
            &self.tasks.result_dependency(result_id)?.relation
        else {
            return Ok(false);
        };
        let row = self
            .tasks
            .lookup(&task.key)?
            .ok_or_else(|| TaskReadError::NeedsPreparation(task.key.clone()))?;
        row.validate(&self.tasks.scope)?;
        anyhow::ensure!(
            row.locator == *task,
            "recovery Task dependency locator differs"
        );
        let CanonicalTaskFact::Task(task) = &row.fact else {
            anyhow::bail!("recovery Task dependency family differs")
        };
        Ok(task.terminal_reentry())
    }
    pub(super) fn outstanding(
        &self,
        work_item_id: Option<&str>,
        owner_key: &str,
    ) -> Result<Option<&str>> {
        outstanding(&self.inputs, &self.queue, work_item_id, owner_key)
    }
    pub(super) fn reply_processed(&self, id: &str) -> bool {
        self.processed_replies.contains(id)
    }
    pub(super) fn reply_dropped(&self, id: &str) -> bool {
        self.dropped_replies.contains(id)
    }
    pub(super) fn reply_recoverable(&self, id: &str) -> bool {
        self.recoverable_replies.contains(id)
    }
    pub(super) fn execution_lane_busy(&self) -> Result<bool> {
        for id in &self.inputs.execution.open_attempt_ids {
            let key = Key::new(Family::Attempt, id);
            anyhow::ensure!(
                matches!(self.inputs.lookup(&key)?.map(|r| &r.record),
                Some(PreparedInputEvidence::Attempt(row)) if row.state==crate::domain::execution_protocol::ExecutionAttemptState::Open),
                "recovery Open Attempt frontier is incomplete"
            );
        }
        Ok(!self.inputs.execution.open_attempt_ids.is_empty())
    }
    pub(super) fn owner_has_unresolved_wait(&self, owner: Option<&str>) -> Result<bool> {
        anyhow::ensure!(self.work.live_complete, WorkReadError::IncompleteLive);
        for id in &self.work.unresolved_wait_ids {
            let wait = self
                .work
                .wait_condition(id)?
                .context("recovery unresolved Wait is unavailable")?;
            anyhow::ensure!(
                matches!(
                    wait.status,
                    WaitConditionStatus::Active | WaitConditionStatus::Triggered
                ),
                "recovery Wait frontier differs"
            );
            if wait.work_item_id.as_deref() == owner {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl RuntimeMutation {
    fn capture_recovery_work_and_tasks(
        &self,
        work_request: &WorkCaptureRequest,
        task_request: &TaskCaptureRequest,
    ) -> Result<(
        Arc<crate::types::AgentState>,
        super::super::mutation_owner::PublicationToken,
        crate::runtime::resident_task::CapturedTasks,
        crate::runtime::resident_work::CapturedWork,
    )> {
        let root = self.capture_non_candidate_published_root(
            "recovery read cannot consume a private candidate",
        )?;
        let scope = self.input_evidence_scope();
        let tasks = root
            .tasks
            .as_ref()
            .ok_or(TaskReadError::IncompleteResults)?;
        let work = root.work.as_ref().ok_or(WorkReadError::IncompleteLive)?;
        anyhow::ensure!(
            tasks.scope() == &scope && work.scope() == &scope,
            "recovery domains differ"
        );
        Ok((
            root.state.clone(),
            root.token,
            tasks.capture(task_request)?,
            work.capture(work_request)?,
        ))
    }

    /// Same boundary discipline as `capture_owner_work_prepared_once`: a
    /// concurrent committed write can drop the Work resident between this
    /// mutation's named preparation and the recovery read (#5044). Re-run the
    /// same named Work preparation once and re-read; never retry other
    /// errors.
    async fn capture_recovery_work_and_tasks_prepared_once(
        &mut self,
        work_request: &WorkCaptureRequest,
        task_request: &TaskCaptureRequest,
    ) -> Result<(
        Arc<crate::types::AgentState>,
        super::super::mutation_owner::PublicationToken,
        crate::runtime::resident_task::CapturedTasks,
        crate::runtime::resident_work::CapturedWork,
    )> {
        match self.capture_recovery_work_and_tasks(work_request, task_request) {
            Ok(captured) => Ok(captured),
            Err(error) if super::super::state_mutation::work_read_incomplete(&error) => {
                self.reload_owner_work_request(work_request).await?;
                self.capture_recovery_work_and_tasks(work_request, task_request)
            }
            Err(error) => Err(error),
        }
    }

    #[inline(never)]
    pub(super) fn prepare_task_recovery_read<'a>(
        &'a mut self,
        runtime: &'a RuntimeHandle,
        now: chrono::DateTime<Utc>,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<Option<RecoveryRead>>> + Send + 'a>,
    > {
        Box::pin(self.prepare_task_recovery_read_inner(runtime, now))
    }

    async fn prepare_task_recovery_read_inner(
        &mut self,
        runtime: &RuntimeHandle,
        now: chrono::DateTime<Utc>,
    ) -> Result<Option<RecoveryRead>> {
        if !self.accepts_ordinary_scheduler_preparation()
            || self.state.status == AgentStatus::Stopped
        {
            return Ok(None);
        }
        let metadata_request = TaskCaptureRequest {
            include_active: false,
            include_unsettled: true,
            terminal_limit: 0,
            recovery_source_ids: Default::default(),
            required_keys: Default::default(),
        };
        let mut root = self.capture_published_root()?;
        if !root
            .tasks
            .as_ref()
            .is_some_and(|tasks| tasks.coverage().unsettled_complete)
        {
            self.prepare_recovery_tasks(&metadata_request).await?;
            root = self.capture_published_root()?;
        }
        let coverage = root
            .tasks
            .as_ref()
            .context("recovery Task metadata was not prepared")?
            .coverage();
        runtime
            .inner
            .task_result_probes
            .lock()
            .unwrap()
            .pending
            .retain(|id, probe| {
                coverage.unsettled_result_ids.contains(id)
                    && coverage.result_revision(id) == Some(probe.result_revision)
                    && coverage
                        .result_metadata
                        .get(id)
                        .is_some_and(|row| row.next_recheck_at == Some(probe.durable_deadline))
            });
        let due = due_results(coverage, runtime, now)?;
        if due[0].is_none() {
            return Ok(None);
        }
        let (_, record_limit, byte_limit) = self.context_input_evidence_policy()?;
        let queue = runtime.inner.runtime_db.read_for_preparation(|tx| {
            queue_observation_tx(
                tx,
                &self.input_evidence_scope(),
                &root.state,
                None,
                Some(coverage.revision),
            )
        })?;
        let mut task_request = TaskCaptureRequest {
            include_active: false,
            include_unsettled: false,
            terminal_limit: 0,
            recovery_source_ids: Default::default(),
            required_keys: Default::default(),
        };
        let mut work_request = super::super::work_reads::live_work_request();
        let mut due_ids = Vec::new();
        let (mut roots, _, _) = self.context_input_evidence_policy()?;
        for row in due.into_iter().flatten() {
            due_ids.push(row.result_identity.clone());
            task_request.required_keys.insert(TaskKey::new(
                TaskFamily::ResultSettlement,
                &row.result_identity,
            ));
            roots.insert(Key::new(Family::Message, &row.message_id));
        }
        roots.extend(queue.ids.iter().map(|id| Key::new(Family::Message, id)));
        if let Some(binding) = &root.state.current_execution_binding {
            roots.insert(Key::new(Family::Message, &binding.source_message_id));
            roots.insert(Key::new(Family::Turn, &binding.turn_id));
            if let Some(id) = &binding.activation_id {
                roots.insert(Key::new(Family::Attempt, id));
            }
        }
        drop(root);
        self.prepare_recovery_tasks(&task_request).await?;
        // A Result's raw Work hint becomes an owning root only through its
        // qualified current Task relation. Invalid cleanup must remain possible
        // without reading a foreign/unqualified Work declaration.
        let selected = self.capture_task_read(&task_request)?;
        for id in &due_ids {
            let row = selected
                .tasks
                .coverage
                .result_metadata
                .get(id)
                .ok_or_else(|| {
                    TaskReadError::NeedsPreparation(TaskKey::new(TaskFamily::ResultSettlement, id))
                })?;
            if matches!(
                &selected
                    .tasks
                    .result_dependency(&row.result_identity)?
                    .relation,
                crate::runtime::resident_task::TaskResultDependencyRelation::QualifiedCurrent { .. }
            ) {
                if let Some(id) = &row.work_item_id {
                    work_request
                        .mandatory_roots
                        .insert(WorkKey::new(WorkFamily::Work, id));
                    roots.insert(Key::new(Family::WorkExecution, id));
                }
            }
        }
        drop(selected);
        self.prepare_owner_work_request(&work_request).await?;
        let work = self.capture_owner_work_prepared_once(&work_request).await?;
        for record in &work.records {
            if let CanonicalWorkRecord::Work(row) = &record.record {
                roots.insert(Key::new(Family::WorkExecution, &row.id));
            }
        }
        drop(work);
        let (state, token, tasks, work) = self
            .capture_recovery_work_and_tasks_prepared_once(&work_request, &task_request)
            .await?;
        let input_request = InputEvidenceLoadRequest {
            query: None,
            windows: Vec::new(),
            mandatory_roots: roots,
            interrupted_sources: Default::default(),
            selected_completion_brief_ids: Default::default(),
            record_limit,
            byte_limit,
        };
        let scope = self.input_evidence_scope();
        let (inputs, processed_replies, dropped_replies) = runtime
            .inner
            .runtime_db
            .read_for_preparation_labelled("task_result_recovery.prepare_read", |tx| {
                let scope_read =
                    crate::runtime_db::context_inputs::ContextDurableRead::new(tx, &scope.agent_id)
                        .scope_read()?;
                anyhow::ensure!(
                    scope_read.facts().state.as_deref() == Some(state.as_ref())
                        && scope_read.facts().control_revision.is_some(),
                    "recovery canonical State changed during input read"
                );
                let _fenced_reader =
                    crate::runtime_db::cached_scoped_evidence_reader::CachedScopedEvidenceReader::new(
                        tx,
                        scope.clone(),
                        &scope_read,
                        crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
                        scope_read.facts().control_revision,
                    )?
                    .with_work_revision(&work.scope, work.revision)?
                    .with_task_revision(&tasks.scope, tasks.revision)?;
                let verified = queue_observation_tx(
                    tx,
                    &tasks.scope,
                    &state,
                    Some(work.revision),
                    Some(tasks.revision),
                )?;
                anyhow::ensure!(
                    verified.ids == queue.ids,
                    "recovery Queue observation changed during named preparation"
                );
                let inputs =
                    crate::runtime_db::input_evidence_snapshot::prepare_scoped_input_roots_tx(
                        tx,
                        &scope,
                        &input_request,
                        crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
                        &scope_read,
                        true,
                        &runtime.inner.input_evidence_budget,
                    )?;
                let mut processed_replies = BTreeSet::new();
                let mut dropped_replies = BTreeSet::new();
                for result_id in &due_ids {
                    if let Some(id) = tasks
                        .coverage
                        .result_metadata
                        .get(result_id)
                        .and_then(|row| row.reply_message_id.as_ref())
                    {
                        let status: Option<(bool, bool, bool, bool)> = tx
                            .query_row(
                                "SELECT agent_id=?1,status='processed',status='dropped',CASE WHEN json_valid(payload_json) THEN json_extract(payload_json,'$.message_id') IS message_id AND json_extract(payload_json,'$.agent_id') IS agent_id AND json_extract(payload_json,'$.status') IS status ELSE 0 END FROM queue_entries WHERE message_id=?2",
                                params![state.id, id],
                                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
                            )
                            .optional()?;
                        if let Some((same, processed, dropped, canonical)) = status {
                            anyhow::ensure!(
                                same && canonical,
                                "recovery reply Queue scope/projection differs"
                            );
                            if processed {
                                processed_replies.insert(id.clone());
                            }
                            if dropped {
                                dropped_replies.insert(id.clone());
                            }
                        }
                    }
                }
                Ok((inputs, processed_replies, dropped_replies))
            })?;
        let post_root = self.capture_published_root()?;
        anyhow::ensure!(
            post_root.token == token && post_root.token.owner_epoch == self.primary_owner_epoch(),
            "recovery publication token changed during input read"
        );
        let mut read = RecoveryRead {
            state,
            tasks,
            due: due_ids,
            work,
            inputs,
            queue,
            processed_replies,
            dropped_replies,
            recoverable_replies: Default::default(),
        };
        let recoverable = runtime.observe_idle_read(&read.state, |idle| {
            let mut recoverable = BTreeSet::new();
            idle.validate_task_observation(read.tasks.revision)?;
            idle.prepare_result_sources(
                read.due()
                    .filter(|row| row.reply_message_id.is_some())
                    .map(|row| row.result_identity.as_str()),
            )?;
            // Borrow exactly this frozen due selection; do not clone Result
            // bodies or expand a single-record Work capture into a union cache.
            let mut source_records = [None; RESULT_RECHECK_LIMIT];
            for (slot, row) in source_records
                .iter_mut()
                .zip(read.due().filter(|row| row.reply_message_id.is_some()))
            {
                *slot = Some(read.record(row)?);
            }
            idle.prepare_reply_source_work_records(source_records.into_iter().flatten())?;
            for row in read.due() {
                if row.reply_message_id.is_some() {
                    let record = read.record(&row)?;
                    if record.state
                        != crate::runtime_db::task_result_settlement::TaskResultSettlementState::Settled
                        && idle.reply_source_recoverable(record)?
                    {
                        recoverable.insert(row.result_identity.clone());
                    }
                }
            }
            Ok(recoverable)
        })?;
        read.recoverable_replies = recoverable;
        Ok(Some(read))
    }
}

pub(in crate::runtime) struct OutstandingRecoveryMessage {
    id: String,
    _inputs: CapturedInputEvidence,
    _queue: QueueObservation,
}
impl OutstandingRecoveryMessage {
    pub(in crate::runtime) fn id(&self) -> &str {
        &self.id
    }
}

pub(in crate::runtime) async fn prepare_outstanding_recovery_message_id(
    runtime: &RuntimeHandle,
    mutation: &mut RuntimeMutation,
    work_item_id: Option<&str>,
    owner_key: &str,
) -> Result<Option<OutstandingRecoveryMessage>> {
    let root = mutation.capture_non_candidate_published_root(
        "recovery admission read cannot consume a private candidate",
    )?;
    let scope = mutation.input_evidence_scope();
    let (_, record_limit, byte_limit) = mutation.context_input_evidence_policy()?;
    let observed = runtime.inner.runtime_db.read_for_preparation_labelled(
        "task_result_recovery.outstanding_message",
        |tx| {
            let queue = queue_observation_tx(tx, &scope, root.state.as_ref(), None, None)?;
            if queue.ids.is_empty() {
                return Ok(None);
            }
            let scope_read =
                crate::runtime_db::context_inputs::ContextDurableRead::new(tx, &scope.agent_id)
                    .scope_read()?;
            anyhow::ensure!(
                scope_read.facts().state.as_deref() == Some(root.state.as_ref())
                    && scope_read.facts().control_revision.is_some(),
                "recovery admission canonical State changed during queue read"
            );
            let request = InputEvidenceLoadRequest {
                query: None,
                windows: Vec::new(),
                mandatory_roots: queue
                    .ids
                    .iter()
                    .map(|id| Key::new(Family::Message, id))
                    .collect(),
                interrupted_sources: Default::default(),
                selected_completion_brief_ids: Default::default(),
                record_limit,
                byte_limit,
            };
            let inputs = crate::runtime_db::input_evidence_snapshot::prepare_scoped_input_roots_tx(
                tx,
                &scope,
                &request,
                crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
                &scope_read,
                false,
                &runtime.inner.input_evidence_budget,
            )?;
            Ok(Some((queue, inputs)))
        },
    )?;
    let post_root = mutation.capture_published_root()?;
    anyhow::ensure!(
        post_root.token == root.token
            && post_root.token.owner_epoch == mutation.primary_owner_epoch(),
        "recovery admission publication token changed during queue read"
    );
    let Some((queue, inputs)) = observed else {
        return Ok(None);
    };
    let id = outstanding(&inputs, &queue, work_item_id, owner_key)?.map(str::to_owned);
    let Some(id) = id else {
        return Ok(None);
    };
    Ok(Some(OutstandingRecoveryMessage {
        id,
        _inputs: inputs,
        _queue: queue,
    }))
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
