use super::{scheduler, *};
#[cfg(test)]
use crate::types::BriefKind;
use crate::types::ExecutionAdmissionProvenance;
use holon_domain::task_transition::canonical_exact_task_wait_matches;

pub(crate) use holon_domain::is_terminal_task_status;
pub(crate) use holon_domain::task_transition::{
    should_ignore_task_update as should_ignore_task_update_ref, stable_terminal_task_event_id,
};

pub(super) const TASK_TRANSITION_MAX_ATTEMPTS: usize = 3;

#[cfg(test)]
pub(super) struct TaskTransitionSnapshotPause {
    task_id: String,
    snapshots: tokio::sync::mpsc::UnboundedSender<(
        Option<TaskRecord>,
        TaskRecord,
        tokio::sync::oneshot::Sender<()>,
    )>,
    audit_events: tokio::sync::mpsc::UnboundedSender<AuditEvent>,
    commits: tokio::sync::mpsc::UnboundedSender<()>,
}

#[derive(Debug)]
pub(crate) struct TaskTransitionRetryExhausted {
    source: anyhow::Error,
}
impl TaskTransitionRetryExhausted {
    pub(crate) fn new(source: anyhow::Error) -> Self {
        Self {
            source: holon_storage::persistence::preserve_for_foreign_source(source),
        }
    }

    pub(crate) fn inner(&self) -> &anyhow::Error {
        &self.source
    }
}

impl std::fmt::Display for TaskTransitionRetryExhausted {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "task transition retry budget exhausted: {}",
            self.source
        )
    }
}

impl std::error::Error for TaskTransitionRetryExhausted {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

pub(super) struct TaskTransition<'a> {
    pub(super) task: &'a TaskRecord,
    pub(super) event_kind: &'static str,
    pub(super) message_evidence: Option<&'a MessageEnvelope>,
    audit_evidence: Option<&'a AuditEvent>,
    original_command_creation: Option<
        std::sync::Arc<crate::runtime_db::command_task_creation::OriginalCommandTaskCreation>,
    >,
    pub(super) admit_result_message: bool,
    pub(super) agent_deletion: Option<crate::runtime_db::repositories::AgentDeletionRequest>,
    original_child_diagnostic: Option<Arc<super::OriginalChildTaskProducer>>,
}

impl<'a> TaskTransition<'a> {
    pub(super) fn new(task: &'a TaskRecord, event_kind: &'static str) -> Self {
        Self {
            task,
            event_kind,
            message_evidence: None,
            audit_evidence: None,
            original_command_creation: None,
            admit_result_message: false,
            agent_deletion: None,
            original_child_diagnostic: None,
        }
    }

    pub(super) fn with_original_child_diagnostic(
        mut self,
        source: &Arc<super::OriginalChildTaskProducer>,
    ) -> Self {
        self.original_child_diagnostic = Some(source.clone());
        self
    }

    pub(super) fn with_original_command_creation(
        mut self,
        creation: &std::sync::Arc<
            crate::runtime_db::command_task_creation::OriginalCommandTaskCreation,
        >,
    ) -> Self {
        self.original_command_creation = Some(std::sync::Arc::clone(creation));
        self
    }

    #[cfg(test)]
    pub(super) fn with_message_evidence(mut self, message: &'a MessageEnvelope) -> Self {
        self.message_evidence = Some(message);
        self
    }

    pub(super) fn with_terminal_result(mut self, message: &'a MessageEnvelope) -> Self {
        self.message_evidence = Some(message);
        self.admit_result_message = true;
        self
    }

    pub(super) fn with_audit_evidence(mut self, event: &'a AuditEvent) -> Self {
        self.audit_evidence = Some(event);
        self
    }

    pub(super) fn with_agent_deletion(
        mut self,
        request: crate::runtime_db::repositories::AgentDeletionRequest,
    ) -> Self {
        self.agent_deletion = Some(request);
        self
    }
}

impl RuntimeHandle {
    async fn admit_task_result_with_projection(
        &self,
        message: &MessageEnvelope,
        activation_id: &str,
        at: DateTime<Utc>,
    ) -> Result<()> {
        use super::resident_input_evidence::{
            InputEvidenceFamily, InputEvidenceKey, PreparedInputEvidence,
        };
        let mut mutation = self.begin_mutation().await?;
        let (mut roots, record_limit, byte_limit) = mutation.context_input_evidence_policy()?;
        let key = InputEvidenceKey::new(InputEvidenceFamily::Attempt, activation_id);
        roots.insert(key.clone());
        let request = crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest {
            query: None,
            windows: Vec::new(),
            mandatory_roots: roots,
            interrupted_sources: Default::default(),
            selected_completion_brief_ids: Default::default(),
            record_limit,
            byte_limit,
        };
        let episode_limit = self
            .inner
            .config_snapshot
            .load_full()
            .base_context_config
            .recent_episode_candidates;
        mutation
            .prepare_owner_input_request(&request, episode_limit)
            .await?;
        let inputs = {
            let root = mutation.capture_published_root()?;
            root.input_evidence
                .as_ref()
                .context("task result admission Input domain missing")?
                .capture_for_request(&request)?
        };
        drop(mutation);
        let projection = match inputs.lookup(&key)?.map(|row| &row.record) {
            Some(PreparedInputEvidence::Attempt(attempt))
                if attempt.state
                    == crate::domain::execution_protocol::ExecutionAttemptState::Open
                    && attempt.agent_id == message.agent_id
                    && attempt.source_message_id.as_deref() == Some(message.id.as_str()) =>
            {
                attempt.input_projection.as_ref()
            }
            _ => None,
        };
        self.apply_task_result_operation((&message.id, activation_id, projection, at), || {
            crate::runtime_db::transitions::TaskResultOperation::AdmitMessage {
                message_id: message.id.clone(),
                activation_id: activation_id.to_owned(),
                projection: projection.cloned(),
                at,
            }
        })
        .await?
        .record()?;
        Ok(())
    }

    async fn has_canonical_exact_task_wait(
        &self,
        message: &MessageEnvelope,
        task: &TaskRecord,
        provenance: Option<&ExecutionAdmissionProvenance>,
    ) -> Result<bool> {
        use super::resident_input_evidence::{
            InputEvidenceFamily, InputEvidenceKey, ObservedWorkExecution, PreparedInputEvidence,
        };
        let Some(ExecutionAdmissionProvenance::Canonical { activation_id, .. }) = provenance else {
            return Ok(false);
        };
        let mut mutation = self.begin_mutation().await?;
        let mut work_request = super::work_reads::live_work_request();
        work_request
            .required_trigger_message_ids
            .insert(message.id.clone());
        mutation.prepare_owner_work_request(&work_request).await?;
        let (mut roots, record_limit, byte_limit) = mutation.context_input_evidence_policy()?;
        roots.insert(InputEvidenceKey::new(
            InputEvidenceFamily::Attempt,
            activation_id,
        ));
        let request = crate::runtime_db::input_evidence_snapshot::InputEvidenceLoadRequest {
            query: None,
            windows: Vec::new(),
            mandatory_roots: roots,
            interrupted_sources: Default::default(),
            selected_completion_brief_ids: Default::default(),
            record_limit,
            byte_limit,
        };
        let episode_limit = self
            .inner
            .config_snapshot
            .load_full()
            .base_context_config
            .recent_episode_candidates;
        mutation
            .prepare_owner_input_request(&request, episode_limit)
            .await?;
        let root = mutation.capture_published_root()?;
        let work = root
            .work
            .as_ref()
            .context("exact task wait Work domain was not prepared")?
            .capture(&work_request)?;
        let inputs = root
            .input_evidence
            .as_ref()
            .context("exact task wait Input domain was not prepared")?
            .capture_for_request(&request)?;
        let key = InputEvidenceKey::new(InputEvidenceFamily::Attempt, activation_id);
        let Some(PreparedInputEvidence::Attempt(attempt)) =
            inputs.lookup(&key)?.map(|row| &row.record)
        else {
            return Ok(false);
        };
        let owner_work = match attempt.binding.work_item_id() {
            Some(work_item_id) => match inputs.execution_work_item(work_item_id)? {
                ObservedWorkExecution::Present(record) => Some(record),
                ObservedWorkExecution::Absent => None,
                ObservedWorkExecution::Pruned => {
                    anyhow::bail!("exact task wait Work execution was not prepared")
                }
            },
            _ => None,
        };
        anyhow::ensure!(
            work.live_complete,
            "exact task wait live coverage is incomplete"
        );
        // The trigger relation includes resolved waits; the live set rejects
        // replacement waits without admitting unrelated historical bodies.
        work.waits_triggered_by(&message.id)?;
        let waits = work.records.iter().filter_map(|row| match &row.record {
            super::resident_work::CanonicalWorkRecord::Wait(wait) => Some(wait),
            _ => None,
        });
        Ok(canonical_exact_task_wait_matches(
            message,
            task,
            activation_id,
            attempt,
            owner_work,
            waits,
        ))
    }

    pub(super) async fn apply_task_transition(&self, transition: TaskTransition<'_>) -> Result<()> {
        self.apply_task_transition_record(transition)
            .await
            .map(|_| ())
    }

    pub(super) async fn apply_task_transition_record(
        &self,
        transition: TaskTransition<'_>,
    ) -> Result<TaskRecord> {
        self.apply_task_transition_inner(transition, true).await
    }

    async fn apply_task_transition_inner(
        &self,
        transition: TaskTransition<'_>,
        emit_event: bool,
    ) -> Result<TaskRecord> {
        for attempt in 0..TASK_TRANSITION_MAX_ATTEMPTS {
            match self
                .apply_task_transition_attempt(&transition, emit_event, attempt > 0)
                .await
            {
                Ok(record) => return Ok(record),
                Err(error)
                    if task_transition_error_is_retryable_conflict(&error)
                        && attempt + 1 < TASK_TRANSITION_MAX_ATTEMPTS =>
                {
                    if transition.admit_result_message {
                        // The attempt future has returned, so its local agent
                        // guard is dropped before this refresh re-locks it.
                        let agent_id = transition.task.agent_id.as_str();
                        if !self.refresh_enqueue_agent_state_baseline(agent_id).await? {
                            return Err(error);
                        }
                    }
                    continue;
                }
                Err(error) if task_transition_error_is_retryable_conflict(&error) => {
                    return Err(TaskTransitionRetryExhausted::new(error).into());
                }
                Err(error) => return Err(error),
            }
        }
        unreachable!("task transition attempts are non-empty")
    }

    async fn apply_task_transition_attempt(
        &self,
        transition: &TaskTransition<'_>,
        emit_event: bool,
        force_reload: bool,
    ) -> Result<TaskRecord> {
        let task = transition.task;
        if let Some(source) = &transition.original_child_diagnostic {
            source.source_view()?.validate_generation(task)?;
            anyhow::ensure!(
                source.address().scope.agent_id == self.instance_agent_id()
                    && source.address().scope.identity_incarnation == self.instance_incarnation()
                    && source.observed_terminal().is_some()
                    && source.frozen_terminal()?.is_some()
                    && !source.is_durable_finished()
                    && transition.message_evidence.is_none()
                    && transition.agent_deletion.is_none(),
                "terminal diagnostic lost its original mutation responsibility"
            );
        }
        let agent_id = self.agent_id().await?;
        let mut agent_guard = Some(
            self.begin_mutation_with_agent_deletion(transition.agent_deletion.as_ref())
                .await?,
        );
        let request = super::resident_task::TaskCaptureRequest {
            include_active: false,
            include_unsettled: false,
            terminal_limit: 0,
            recovery_source_ids: Default::default(),
            required_keys: std::collections::BTreeSet::from([super::resident_task::TaskKey::new(
                super::resident_task::TaskFamily::Task,
                &task.id,
            )]),
        };
        let mutation = agent_guard.as_mut().expect("prepared mutation");
        if force_reload {
            mutation.reload_owner_task_request(&request).await?;
        } else {
            mutation.prepare_owner_task_request(&request).await?;
        }
        let task_read = mutation.capture_task_read(&request)?;
        let latest_task = super::task_reads::task_record(&task_read.tasks, &task.id)?.cloned();
        if transition.admit_result_message
            && task.is_child_agent_task()
            && task
                .detail
                .as_ref()
                .and_then(|detail| detail["source_message_id"].as_str())
                .is_some()
        {
            if let Some(latest) = latest_task
                .as_ref()
                .filter(|latest| is_terminal_task_status(&latest.status))
            {
                anyhow::ensure!(
                    latest.status == task.status,
                    "conflicting supervised invocation terminal status"
                );
                for key in [
                    "source_message_id",
                    "target_incarnation",
                    "activation_id",
                    "turn_id",
                    "completion_ref",
                    "output_summary",
                ] {
                    anyhow::ensure!(
                        latest.detail.as_ref().and_then(|detail| detail.get(key))
                            == task.detail.as_ref().and_then(|detail| detail.get(key)),
                        "conflicting supervised invocation terminal evidence"
                    );
                }
                // The first publication committed task/result/obligation together.
                // Do not create a new result or reopen a consumed queue entry.
                return Ok(latest.clone());
            }
        }
        if should_ignore_task_update_ref(latest_task.as_ref(), task) {
            return Ok(latest_task.expect("ignored Task update has a canonical record"));
        }
        let repeated_terminal = latest_task.as_ref().is_some_and(|latest| {
            is_terminal_task_status(&latest.status)
                && is_terminal_task_status(&task.status)
                && latest.status == task.status
        });
        let persisted_task = if repeated_terminal {
            latest_task.clone().expect("repeated terminal task exists")
        } else {
            task.clone()
        };
        let task_will_change = if repeated_terminal {
            false
        } else {
            latest_task
                .as_ref()
                .map(|latest| {
                    crate::runtime_db::repositories::task_transition(latest, task).map(|outcome| {
                        outcome == crate::runtime_db::repositories::StateTransitionOutcome::Applied
                    })
                })
                .transpose()?
                .unwrap_or(true)
        };

        #[cfg(test)]
        let snapshot_pause = self
            .inner
            .task_transition_snapshot_pause
            .lock()
            .unwrap()
            .clone()
            .filter(|pause| pause.task_id == task.id);
        #[cfg(test)]
        if let Some(pause) = snapshot_pause.as_ref() {
            let (release, resume) = tokio::sync::oneshot::channel();
            pause
                .snapshots
                .send((latest_task.clone(), persisted_task.clone(), release))
                .expect("snapshot observer must remain alive");
            resume.await.expect("snapshot release must remain alive");
        }

        let (mut state, expected_state) = if let Some(guard) = agent_guard.as_ref() {
            (guard.state.clone(), guard.committed_state().clone())
        } else {
            let state = self.agent_state().await?;
            let expected_state = state.clone();
            (state, expected_state)
        };
        if !matches!(state.status, AgentStatus::Stopped) && state.current_run_id.is_none() {
            // A reducer-only dispatch has a Turn but no provider run. Task
            // publication refreshes posture; it does not settle that Turn.
            scheduler::apply_idle_status_projection(&mut state, &self.inner.storage)?;
        }
        let expected_wait_conditions = Vec::new();
        let wait_conditions = Vec::new();
        let work_items = Vec::new();
        let mut audit_events = Vec::new();
        let mut index_changes = Vec::new();
        if task_will_change {
            index_changes.extend(self.inner.storage.index_changes_for_task(task)?);
        }
        if emit_event {
            let payload = TaskLifecycleAuditEvent::from_task(&persisted_task);
            let mut skip_event = false;
            let mut event =
                if let Some(kind) = RuntimeEventKind::from_wire_name(transition.event_kind) {
                    AuditEvent::typed(kind, &payload)?
                } else {
                    AuditEvent::legacy(transition.event_kind, to_json_value(&payload))
                };
            if is_terminal_task_status(&persisted_task.status) {
                event.id = stable_terminal_task_event_id(transition.event_kind, &persisted_task);
                event.created_at = persisted_task.updated_at;
                // When a terminal transition is repeated (e.g. duplicate
                // task_result delivery after a concurrent writer modified the
                // stored task), the stable event id collides with the original
                // emission but the payload may differ.  Skip re-emission when
                // the event already exists to avoid a content conflict.
                skip_event = repeated_terminal
                    && self
                        .inner
                        .runtime_db
                        .audit_events()
                        .has_event_by_id(&event.id)?;
            }
            if !skip_event {
                #[cfg(test)]
                if let Some(pause) = snapshot_pause.as_ref() {
                    pause
                        .audit_events
                        .send(event.clone())
                        .expect("audit observer must remain alive");
                }
                audit_events.push(event);
            }
        }
        if let Some(event) = transition.audit_evidence.filter(|_| emit_event) {
            audit_events.push(event.clone());
        }
        #[cfg(test)]
        if self
            .inner
            .task_transition_conflicts_remaining
            .load(Ordering::SeqCst)
            > 0
        {
            // Publish the competing original writer after releasing this owner,
            // but retain the prepared command's old expected State for OCC.
            drop(agent_guard.take());
            self.inject_task_transition_conflict_if_armed().await?;
            agent_guard = Some(self.begin_mutation().await?);
        }
        #[cfg(test)]
        if transition.admit_result_message {
            self.inject_terminal_task_transition_conflict_if_armed(&task.id)?;
        }
        let existing_queue_entry = transition
            .message_evidence
            .filter(|_| transition.admit_result_message)
            .map(|message| self.inner.runtime_db.queue_entries().latest(&message.id))
            .transpose()?
            .flatten();
        let result_message_is_new = transition
            .message_evidence
            .filter(|_| transition.admit_result_message)
            .map(|message| self.inner.storage.read_message_by_id(&message.id))
            .transpose()?
            .flatten()
            .is_none();
        let queue_entry = transition
            .message_evidence
            .filter(|_| transition.admit_result_message)
            .filter(|_| {
                existing_queue_entry.as_ref().is_none_or(|entry| {
                    matches!(
                        entry.status,
                        QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
                    )
                })
            })
            .map(|message| QueueEntryRecord {
                message_id: message.id.clone(),
                agent_id: message.agent_id.clone(),
                priority: message.priority.clone(),
                status: QueueEntryStatus::Queued,
                created_at: existing_queue_entry
                    .as_ref()
                    .map_or(message.created_at, |entry| entry.created_at),
                updated_at: self.now(),
            });
        if let Some(message) = transition
            .message_evidence
            .filter(|_| queue_entry.is_some() && result_message_is_new)
        {
            audit_events.extend([
                AuditEvent::legacy(
                    "message_admitted",
                    serde_json::json!({
                        "message_id": message.id,
                        "agent_id": message.agent_id,
                        "kind": message.kind,
                        "origin": message.origin,
                        "authority_class": message.authority_class,
                        "delivery_surface": message.delivery_surface,
                        "admission_context": message.admission_context,
                        "trigger_kind": message.trigger_kind,
                        "work_item_id": message.work_item_id,
                        "task_id": message.task_id,
                        "source_refs": message.source_refs,
                        "correlation_id": message.correlation_id,
                        "causation_id": message.causation_id,
                    }),
                ),
                AuditEvent::typed(
                    RuntimeEventKind::MessageEnqueued,
                    &MessageLifecycleAuditEvent::from_message(message),
                )?,
            ]);
        }
        let queue_needs_push = queue_entry.as_ref().is_some_and(|entry| {
            agent_guard.as_ref().is_some_and(|guard| {
                guard
                    .queue
                    .peek_next_matching(|message| message.id == entry.message_id)
                    .is_none()
            })
        });
        if queue_needs_push {
            state.pending = agent_guard
                .as_ref()
                .map_or(state.pending.saturating_add(1), |guard| {
                    guard.queue.len().saturating_add(1)
                });
            state.last_wake_reason = Some("TaskResult".into());
            scheduler::apply_message_wake_projection(&mut state);
        }
        let agent_state =
            (state != expected_state).then(|| crate::runtime_db::transitions::AgentStateMutation {
                expected: Some(Box::new(expected_state)),
                record: Box::new(state.clone()),
            });
        let message_evidence = transition
            .message_evidence
            .map(|message| {
                let mut message = message.clone();
                message.normalize_admission_fields();
                message
            })
            .into_iter()
            .collect();
        let task_result_settlement = transition
            .message_evidence
            .filter(|_| {
                transition.admit_result_message && is_terminal_task_status(&persisted_task.status)
            })
            .map(|message| {
                crate::runtime_db::TaskResultSettlementRecord::pending(
                    &persisted_task,
                    message,
                    self.now(),
                )
            })
            .transpose()?
            .flatten();
        let _control_registration = matches!(
            persisted_task.status,
            TaskStatus::Queued | TaskStatus::Running | TaskStatus::Cancelling
        )
        .then(|| {
            self.inner.control_cancellations.before_active_task_sql(
                &persisted_task,
                self.inner.identity_incarnation,
                self.inner.mutation_owner.owner_epoch(),
            )
        });
        let command = crate::runtime_db::transitions::TaskTransitionCommand {
            agent_id,
            expected_owner_incarnation: self.inner.identity_incarnation,
            task: persisted_task.clone(),
            agent_deletion: transition.agent_deletion.clone(),
            task_result_settlement,
            queue_entry,
            work_items,
            expected_wait_conditions,
            wait_conditions,
            agent_state,
            message_evidence,
            audit_events,
            index_changes,
            notify_scheduler: queue_needs_push,
            commit_on_idempotent: emit_event
                && !task_will_change
                && is_terminal_task_status(&task.status),
            fault: self.take_transition_fault(),
        };
        let (commit, _original_deletion) = agent_guard
            .as_mut()
            .expect("prepared mutation")
            .commit_task_transition(
                transition
                    .original_child_diagnostic
                    .as_ref()
                    .map(|source| {
                        format!("child-terminal-diagnostic:{}", source.address().lease_id)
                    })
                    .unwrap_or_else(crate::ids::audit_event_id),
                command,
                Default::default(),
                true,
                transition.original_command_creation.clone(),
            )
            .await?;
        #[cfg(test)]
        if let Some(pause) = snapshot_pause.as_ref() {
            pause
                .commits
                .send(())
                .expect("commit observer must remain alive");
        }
        drop(agent_guard);
        self.apply_transition_commit(commit).await;
        Ok(persisted_task)
    }

    #[cfg(test)]
    async fn inject_task_transition_conflict_if_armed(&self) -> Result<()> {
        let mut remaining = self
            .inner
            .task_transition_conflicts_remaining
            .load(Ordering::SeqCst);
        loop {
            if remaining == 0 {
                return Ok(());
            }
            match self
                .inner
                .task_transition_conflicts_remaining
                .compare_exchange_weak(remaining, remaining - 1, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => break,
                Err(observed) => remaining = observed,
            }
        }
        let mut guard = self.begin_mutation().await?;
        guard.state.pending_wake_hint = Some(crate::types::PendingWakeHint {
            reason: "test_conflict".into(),
            description: Some(format!(
                "concurrent task transition test attempt {remaining}"
            )),
            source: Some("test".into()),
            scope: None,
            external_trigger_id: None,
            resource: None,
            body: None,
            content_type: None,
            correlation_id: None,
            causation_id: None,
            created_at: Utc::now(),
        });
        guard.persist_state(&self.inner.storage).await
    }

    #[cfg(test)]
    pub(crate) fn inject_task_transition_conflicts(&self, count: usize) {
        self.inner
            .task_transition_conflicts_remaining
            .store(count, Ordering::SeqCst);
    }

    #[cfg(test)]
    fn inject_terminal_task_transition_conflict_if_armed(&self, task_id: &str) -> Result<()> {
        let mut remaining = self
            .inner
            .terminal_task_transition_conflicts_remaining
            .load(Ordering::SeqCst);
        loop {
            if remaining == 0 {
                return Ok(());
            }
            match self
                .inner
                .terminal_task_transition_conflicts_remaining
                .compare_exchange_weak(remaining, remaining - 1, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => break,
                Err(observed) => remaining = observed,
            }
        }
        let mut state = self
            .inner
            .runtime_db
            .agent_states()
            .latest(&self.inner.default_agent_id)?
            .expect("test runtime agent state");
        state.pending_wake_hint = Some(crate::types::PendingWakeHint {
            reason: "test_terminal_conflict".into(),
            description: Some(format!(
                "concurrent terminal task transition test attempt {remaining}"
            )),
            source: Some("test".into()),
            scope: None,
            external_trigger_id: None,
            resource: None,
            body: None,
            content_type: None,
            correlation_id: None,
            causation_id: None,
            created_at: Utc::now(),
        });
        self.inner.storage.write_agent_for_fixture(&state)?;
        // State is not necessarily in the Task commit's original read set.
        Err(
            crate::runtime_db::RuntimeStateTransitionConflict::concurrent_mutation("task", task_id)
                .into(),
        )
    }

    #[cfg(test)]
    pub(crate) fn inject_terminal_task_transition_conflicts(&self, count: usize) {
        self.inner
            .terminal_task_transition_conflicts_remaining
            .store(count, Ordering::SeqCst);
    }

    pub(super) async fn persist_task_transition(
        &self,
        task: &TaskRecord,
        event_kind: &'static str,
    ) -> Result<()> {
        self.persist_task_transition_record(task, event_kind)
            .await
            .map(|_| ())
    }

    pub(super) async fn persist_task_transition_record(
        &self,
        task: &TaskRecord,
        event_kind: &'static str,
    ) -> Result<TaskRecord> {
        let canonical = self
            .apply_task_transition_record(TaskTransition::new(task, event_kind))
            .await?;
        if matches!(
            canonical.status,
            TaskStatus::Completed
                | TaskStatus::Failed
                | TaskStatus::Cancelled
                | TaskStatus::Interrupted
        ) {
            if let Err(error) = self.record_decision_outcome_for_task(&canonical).await {
                tracing::warn!(
                    error = %error,
                    task_id = %canonical.id,
                    "failed to append decision outcome telemetry"
                );
            }
        }
        Ok(canonical)
    }

    #[cfg(test)]
    pub(super) async fn persist_task_transition_with_message(
        &self,
        task: &TaskRecord,
        event_kind: &'static str,
        message: &MessageEnvelope,
    ) -> Result<()> {
        self.apply_task_transition(
            TaskTransition::new(task, event_kind).with_message_evidence(message),
        )
        .await
    }

    pub(super) async fn commit_terminal_task_result(
        &self,
        task: &TaskRecord,
        event_kind: &'static str,
        message: &MessageEnvelope,
    ) -> Result<()> {
        self.commit_terminal_task_result_with_agent_deletion(task, event_kind, message, None)
            .await
    }

    pub(super) async fn commit_terminal_task_result_with_agent_deletion(
        &self,
        task: &TaskRecord,
        event_kind: &'static str,
        message: &MessageEnvelope,
        agent_deletion: Option<crate::runtime_db::repositories::AgentDeletionRequest>,
    ) -> Result<()> {
        let mut message = message.clone();
        message.normalize_admission_fields();
        let mut transition = TaskTransition::new(task, event_kind).with_terminal_result(&message);
        if let Some(agent_deletion) = agent_deletion {
            transition = transition.with_agent_deletion(agent_deletion);
        }
        match self.apply_task_transition(transition).await {
            Err(error) => {
                // A competing terminal winner can be observed before the
                // writer's target-fence check. Deletion-related losers converge.
                if let Some(target) = task.target() {
                    let db = self.inner.runtime_db.clone();
                    if db
                        .with_read_async(move |connection| {
                            crate::runtime_db::repositories::task_target_is_deleted(
                                connection, &target,
                            )
                        })
                        .await?
                        && self.task_record(&task.id).await?.is_some_and(|latest| {
                            latest.agent_id == task.agent_id
                                && is_terminal_task_status(&latest.status)
                        })
                    {
                        return Ok(());
                    }
                }
                if error
                    .downcast_ref::<crate::runtime_db::repositories::TaskTargetDeleted>()
                    .is_some()
                {
                    self.commit_deleted_target_cancellation(task, &message)
                        .await
                } else {
                    Err(error)
                }
            }
            result => result,
        }
    }

    async fn commit_deleted_target_cancellation(
        &self,
        task: &TaskRecord,
        original_message: &MessageEnvelope,
    ) -> Result<()> {
        if self
            .task_record(&task.id)
            .await?
            .is_some_and(|latest| is_terminal_task_status(&latest.status))
        {
            return Ok(());
        }
        let target = task
            .target()
            .ok_or_else(|| anyhow!("deleted task target binding is missing"))?;
        let db = self.inner.runtime_db.clone();
        let checked = target.clone();
        anyhow::ensure!(
            db.with_read_async(move |connection| {
                crate::runtime_db::repositories::task_target_is_deleted(connection, &checked)
            })
            .await?,
            "task target deletion evidence changed"
        );
        let incarnation = target.incarnation.unwrap_or(1);
        let text = format!(
            "Agent {} incarnation {incarnation}: target agent was deleted; invocation cancelled.",
            target.agent_id
        );
        let mut detail = task.detail.clone().unwrap_or_else(|| serde_json::json!({}));
        detail["target_deleted"] = serde_json::json!(true);
        detail["target_incarnation"] = serde_json::json!(incarnation);
        detail["cancellation_reason"] = serde_json::json!("agent_deleted");
        detail["output_summary"] = serde_json::json!(text);
        {
            let mut mutation = self.begin_mutation().await?;
            let _ = mutation
                .retain_task_owned_worktree_for_target_deletion_in_detail(&task.id, &mut detail)
                .await?;
        }
        let mut message = original_message.clone();
        let prefix = if task.kind == TaskKind::AgentMessageWait {
            "agent-message-wait"
        } else {
            "child-invocation-result"
        };
        message.id = format!("message:{prefix}:{}", task.id);
        message.turn_id = Some(format!("turn:{prefix}:{}", task.id));
        message.created_at = task.created_at;
        message.body = MessageBody::Text { text };
        message.authority_class = AuthorityClass::RuntimeInstruction;
        message.metadata = Some(serde_json::json!({
            "task_id": task.id, "task_kind": task.kind, "task_status":"cancelled",
            "task_summary": task.summary, "task_recovery": task.recovery,
            "work_item_id":task.work_item_id, "task_detail":detail,
        }));
        let cancelled = super::tasks::task_with_result_message(
            task,
            TaskStatus::Cancelled,
            Some(detail),
            &message,
        );
        message.metadata.as_mut().unwrap()["task_detail"] =
            serde_json::to_value(&cancelled.detail)?;
        let result = self
            .apply_task_transition(
                TaskTransition::new(&cancelled, "task_cancelled_by_agent_deletion")
                    .with_terminal_result(&message),
            )
            .await;
        if result.is_err()
            && self
                .task_record(&task.id)
                .await?
                .is_some_and(|latest| is_terminal_task_status(&latest.status))
        {
            return Ok(());
        }
        result
    }

    #[cfg(test)]
    pub(super) async fn commit_terminal_child_task_result(
        &self,
        task: &TaskRecord,
        event_kind: &'static str,
        message: &MessageEnvelope,
        deletion: Option<crate::runtime_db::repositories::AgentDeletionRequest>,
    ) -> Result<bool> {
        let deletion_requested = deletion.is_some();
        match self
            .commit_terminal_task_result_with_agent_deletion(
                task,
                event_kind,
                message,
                deletion,
            )
            .await
        {
            Ok(()) => Ok(deletion_requested),
            Err(error)
                if deletion_requested
                    && crate::runtime_db::repositories::
                        is_terminal_child_deletion_admission_rejected(&error) =>
            {
                tracing::warn!(
                    task_id = %task.id,
                    error = %error,
                    "terminal child deletion admission rejected; settling task without deletion"
                );
                self.commit_terminal_task_result(task, event_kind, message)
                    .await?;
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    pub(super) async fn reduce_task_status_message(&self, task: TaskRecord) -> Result<()> {
        self.persist_task_transition(&task, "task_status_updated")
            .await
    }

    #[cfg(test)]
    pub(super) async fn reduce_task_result_message(
        &self,
        message: &MessageEnvelope,
        task: TaskRecord,
        model_reentry: bool,
        continuation_resolution: Option<&ContinuationResolution>,
    ) -> Result<()> {
        let transition = self
            .reduce_task_result_message_deferred(
                message,
                task,
                model_reentry,
                continuation_resolution,
                None,
            )
            .await?;
        self.persist_terminal_transition(&transition).await?;
        Ok(())
    }

    #[cfg(test)]
    pub(super) async fn reduce_task_result_message_deferred(
        &self,
        message: &MessageEnvelope,
        task: TaskRecord,
        model_reentry: bool,
        continuation_resolution: Option<&ContinuationResolution>,
        execution_admission_provenance: Option<ExecutionAdmissionProvenance>,
    ) -> Result<turn::TurnTerminalTransition> {
        Box::pin(self.reduce_task_result_for_dispatch(
            message,
            task,
            model_reentry,
            continuation_resolution,
            execution_admission_provenance,
            None,
            None,
        ))
        .await
    }

    pub(super) async fn reduce_task_result_for_dispatch(
        &self,
        message: &MessageEnvelope,
        task: TaskRecord,
        model_reentry: bool,
        continuation_resolution: Option<&ContinuationResolution>,
        execution_admission_provenance: Option<ExecutionAdmissionProvenance>,
        dispatch_prior_closure: Option<&ClosureDecision>,
        replay: Option<&scheduler_executor::TaskResultReplayProjection>,
    ) -> Result<turn::TurnTerminalTransition> {
        let result_at = self.now();
        let settlement_read = self
            .apply_task_result_operation((&task.id, message, result_at), || {
                crate::runtime_db::transitions::TaskResultOperation::EnsurePending {
                    task_id: task.id.clone(),
                    message: Box::new(message.clone()),
                    at: result_at,
                }
            })
            .await?;
        let settlement = settlement_read.record()?;
        if settlement.is_some() && model_reentry {
            if let Some(ExecutionAdmissionProvenance::Canonical { activation_id, .. }) =
                execution_admission_provenance.as_ref()
            {
                let admitted_at = self.now();
                self.admit_task_result_with_projection(message, activation_id, admitted_at)
                    .await?;
            }
        }
        // A prearmed scanner gate must attest before this dispatch parks the
        // run loop on the winner's provider request: idle control servicing
        // only runs between turns, so the dispatch itself publishes the
        // scanner-held ACK while the controlled-order window is still open.
        #[cfg(feature = "recovery-acceptance")]
        super::recovery_acceptance::service(self).await?;
        if let Some(settlement) = settlement.as_ref() {
            let owner = self.acquire_task_result_owner(settlement).await?;
            let unavailable = owner.disposition()?;
            drop(owner);
            if let Some(disposition) = unavailable {
                let settled_at = self.now();
                self.apply_task_result_operation((&message.id, disposition, settled_at), || {
                    crate::runtime_db::transitions::TaskResultOperation::SettleOwnerUnavailable {
                        message_id: message.id.clone(),
                        disposition,
                        at: settled_at,
                    }
                })
                .await?
                .changed()?;
            }
        }
        let routing = self
            .acquire_task_result_routing_for_dispatch(message, &task, replay)
            .await?;
        if routing.should_ignore() {
            drop(routing);
            self.begin_reducer_only_turn(message, dispatch_prior_closure)
                .await?;
            return self
                .build_reducer_only_terminal_transition("reducer_only/duplicate_task_result", false)
                .await;
        }
        let suppress_delivered_parent_reentry = routing.parent_delivered()?
            && !(model_reentry
                && self
                    .has_canonical_exact_task_wait(
                        message,
                        &task,
                        execution_admission_provenance.as_ref(),
                    )
                    .await?);
        drop(routing);
        if !model_reentry || suppress_delivered_parent_reentry {
            let (operator_binding_id, operator_reply_route_id) =
                Self::operator_transport_from_message(message);
            // Suppressing model reentry must not discard an admitted settlement.
            if let Some(prior_closure) = dispatch_prior_closure {
                self.begin_dispatch_turn(
                    message,
                    operator_binding_id.as_deref(),
                    operator_reply_route_id.as_deref(),
                    execution_admission_provenance.clone(),
                    prior_closure,
                )
                .await?;
            } else {
                self.begin_interactive_turn_with_provenance(
                    Some(message),
                    operator_binding_id.as_deref(),
                    operator_reply_route_id.as_deref(),
                    execution_admission_provenance.clone(),
                )
                .await?;
            }
        }
        self.persist_task_transition(&task, "task_result_received")
            .await?;

        let task_status_label = match task.status {
            TaskStatus::Completed => "completed",
            TaskStatus::Failed => "failed",
            TaskStatus::Cancelled => "cancelled",
            TaskStatus::Interrupted => "interrupted",
            TaskStatus::Cancelling => "cancelling",
            TaskStatus::Running => "running",
            TaskStatus::Queued => "queued",
        };
        let emit_result_brief =
            should_emit_task_result_brief(&task) && !suppress_delivered_parent_reentry;
        let result_text = match &message.body {
            MessageBody::Text { text } => {
                format!("Task {} {}: {}", task.id, task_status_label, text)
            }
            MessageBody::Json { value } => {
                format!("Task {} {}: {}", task.id, task_status_label, value)
            }
            MessageBody::Brief { text, .. } => {
                format!("Task {} {}: {}", task.id, task_status_label, text)
            }
        };
        if model_reentry && !suppress_delivered_parent_reentry {
            if let Some(work_item_id) = message
                .work_item_id
                .clone()
                .or_else(|| task.effective_work_item_id().map(ToString::to_string))
            {
                let mut guard = self.begin_mutation().await?;
                guard.state.current_turn_work_item_id = Some(work_item_id);
                guard.persist_state(&self.inner.storage).await?;
            }
            let trace_context = message.trace_context.clone();
            let attributes = crate::observability::TraceAttributes {
                agent_id: Some(message.agent_id.clone()),
                message_id: Some(message.id.clone()),
                turn_id: message.turn_id.clone(),
                work_item_id: message.work_item_id.clone(),
                task_id: message.task_id.clone(),
                ..Default::default()
            };
            if let Some(parent) = trace_context.as_ref() {
                let queue_context = parent.child();
                crate::observability::record_span(
                    &queue_context,
                    crate::observability::completed_span(
                        "holon.scheduler.queue_wait",
                        &queue_context,
                        Some(parent.span_id.clone()),
                        message.created_at,
                        crate::observability::TraceSpanStatus::Ok,
                        attributes.clone(),
                    ),
                );
            }
            let turn_context = trace_context
                .as_ref()
                .map(crate::observability::TraceContext::child);
            let turn_started_at = chrono::Utc::now();
            let result = self
                .process_interactive_dispatch_with_cleanup(
                    message,
                    continuation_resolution,
                    execution_admission_provenance,
                    LoopControlOptions {
                        max_tool_rounds: None,
                    },
                    turn_context.clone(),
                    dispatch_prior_closure.map(|prior_closure| {
                        super::message_dispatch::InteractiveDispatchContext {
                            prior_closure,
                            current_input_notice: None,
                        }
                    }),
                )
                .await;
            if let Some(context) = turn_context.as_ref() {
                let status = if result.is_ok() {
                    crate::observability::TraceSpanStatus::Ok
                } else {
                    crate::observability::TraceSpanStatus::Error
                };
                crate::observability::record_span(
                    context,
                    crate::observability::completed_span(
                        "holon.turn",
                        context,
                        trace_context.as_ref().map(|parent| parent.span_id.clone()),
                        turn_started_at,
                        status,
                        attributes,
                    ),
                );
            }
            return result;
        } else if !model_reentry {
            if emit_result_brief {
                let mut brief = brief::make_task_result(&message.agent_id, &task.id, &result_text);
                brief.related_message_id = Some(message.id.clone());
                self.persist_brief(&brief).await?;
            }
        } else {
            self.append_original_audit_event(AuditEvent::legacy(
                "stale_task_result_rejoin_suppressed",
                serde_json::json!({
                    "agent_id": message.agent_id,
                    "task_id": task.id,
                    "parent_turn_id": task_parent_turn_id(&task),
                    "reason": "parent_turn_already_delivered",
                }),
            ))
            .await?;
        }
        self.build_reducer_only_terminal_transition(
            if suppress_delivered_parent_reentry {
                "reducer_only/parent_turn_already_delivered"
            } else {
                "reducer_only/task_result_without_model_reentry"
            },
            emit_result_brief,
        )
        .await
    }
}

fn task_transition_error_is_retryable_conflict(error: &anyhow::Error) -> bool {
    super::versioned_domain::is_retryable_domain_conflict(error, |drift| drift.task)
}

fn should_emit_task_result_brief(task: &TaskRecord) -> bool {
    task.kind != TaskKind::CommandTask && task.kind != TaskKind::AgentMessageWait
}

fn task_parent_turn_id(task: &TaskRecord) -> Option<&str> {
    task.detail
        .as_ref()
        .and_then(|detail| detail.get("parent_turn_id"))
        .and_then(serde_json::Value::as_str)
}

#[cfg(test)]
fn task_result_has_canonical_exact_wait(
    runtime: &RuntimeHandle,
    message: &MessageEnvelope,
    task: &TaskRecord,
    provenance: Option<&ExecutionAdmissionProvenance>,
) -> Result<bool> {
    let Some(ExecutionAdmissionProvenance::Canonical { activation_id, .. }) = provenance else {
        return Ok(false);
    };
    let Some(state) = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized(&message.agent_id)?
    else {
        return Ok(false);
    };
    let Some(attempt) = state.attempts.get(activation_id) else {
        return Ok(false);
    };
    let owner_work = attempt
        .binding
        .work_item_id()
        .and_then(|work_item_id| state.work_items.get(work_item_id));
    let waits = runtime
        .inner
        .storage
        .latest_wait_conditions_for_agent(&message.agent_id)?;
    Ok(canonical_exact_task_wait_matches(
        message,
        task,
        activation_id,
        attempt,
        owner_work,
        waits.iter(),
    ))
}

#[cfg(test)]
fn task_result_parent_turn_already_delivered(
    storage: &AppStorage,
    task: &TaskRecord,
) -> Result<bool> {
    let Some(parent_turn_id) = task_parent_turn_id(task) else {
        return Ok(false);
    };
    let Some(parent_turn) = storage.read_turn_by_id(parent_turn_id)? else {
        return Ok(false);
    };
    Ok(storage
        .read_briefs_by_ids(&parent_turn.produced_brief_ids)?
        .iter()
        .any(|brief| brief.kind == BriefKind::Result))
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
