//! Named Work command preparation; ordinary selectors read one captured view.
use super::*;
use crate::runtime::resident_work::{
    CanonicalWorkRecord, CapturedWork, WorkCaptureRequest, WorkFamily, WorkKey,
};

#[derive(Clone, Copy)]
pub(super) enum WorkCommandReadMode {
    Focus { clear_blocker: bool },
    CompletionIntent,
    Completion,
}

pub(super) struct WorkCommandRead {
    pub state: Arc<AgentState>,
    pub work: CapturedWork,
    pub queue: Option<crate::work_item_scheduling::WorkQueueReadModel>,
    // Explicit execution-protocol command preparation adapter, separate from
    // resident Work/Wait/Frame reads. No SQL handle escapes this observation.
    pub protocol: Option<crate::domain::execution_protocol::ExecutionProtocolState>,
}
impl WorkCommandRead {
    pub fn active_frames(&self) -> Result<Vec<&WorkItemContinuationFrame>> {
        anyhow::ensure!(
            self.work.live_complete,
            "Work command live frontier is incomplete"
        );
        let mut frames = self
            .work
            .active_frame_ids
            .iter()
            .map(|id| {
                let key = WorkKey::new(WorkFamily::Frame, id);
                let value = self
                    .work
                    .lookup(&key)?
                    .context("active continuation is absent")?;
                match &value.record {
                    CanonicalWorkRecord::Frame(frame)
                        if frame.state == WorkItemContinuationState::Active =>
                    {
                        Ok(frame)
                    }
                    _ => Err(anyhow!(
                        "active continuation frontier differs from its record"
                    )),
                }
            })
            .collect::<Result<Vec<_>>>()?;
        frames.sort_by(|left, right| {
            right
                .updated_at
                .timestamp_millis()
                .cmp(&left.updated_at.timestamp_millis())
                .then_with(|| {
                    right
                        .created_at
                        .timestamp_millis()
                        .cmp(&left.created_at.timestamp_millis())
                })
                .then_with(|| left.id.cmp(&right.id))
        });
        Ok(frames)
    }
    pub fn continuation_resume_source(
        &self,
        parent_work_item_id: &str,
        projected_parent: Option<&WorkItemRecord>,
        projected_wait_conditions: &[WaitConditionRecord],
    ) -> Result<(
        crate::domain::execution_protocol::WorkItemContinuationResumeSource,
        crate::domain::execution_protocol::WorkItemOutcome,
    )> {
        use crate::domain::execution_protocol::{
            continuation_resume_outcome, WorkItemContinuationResumeSource,
        };
        let durable_parent = self
            .work
            .work_item(parent_work_item_id)?
            .context("continuation parent WorkItem is missing")?;
        let parent = projected_parent
            .filter(|parent| parent.id == parent_work_item_id)
            .unwrap_or(durable_parent);
        anyhow::ensure!(
            parent.agent_id == self.state.id && parent.state == WorkItemState::Open,
            "continuation parent WorkItem is not open for this agent"
        );
        let mut parent_waits = self
            .active_waits_for(parent_work_item_id)?
            .into_iter()
            .map(|wait| (wait.id.clone(), wait.created_at))
            .collect::<BTreeMap<String, chrono::DateTime<chrono::Utc>>>();
        for wait in projected_wait_conditions {
            parent_waits.remove(&wait.id);
            if wait.agent_id == self.state.id
                && wait.work_item_id.as_deref() == Some(parent_work_item_id)
                && wait.status == WaitConditionStatus::Active
            {
                parent_waits.insert(wait.id.clone(), wait.created_at);
            }
        }
        // When several waits are active, the latest admission owns the
        // resume; (created_at, id) gives a total, deterministic order.
        let latest_admitted_wait_id = parent_waits
            .iter()
            .max_by(|(left_id, left_at), (right_id, right_at)| {
                (left_at, left_id.as_str()).cmp(&(right_at, right_id.as_str()))
            })
            .map(|(id, _)| id.clone());
        let source = WorkItemContinuationResumeSource {
            work_item_revision: parent.revision,
            blocked_by: None,
            active_wait_ids: parent_waits.into_keys().collect(),
            latest_admitted_wait_id,
        };
        let outcome = continuation_resume_outcome(parent_work_item_id, &source)
            .map_err(|error| anyhow!(error))?;
        Ok((source, outcome))
    }
    pub fn active_waits_for(&self, work_item_id: &str) -> Result<Vec<&WaitConditionRecord>> {
        Ok(self
            .work
            .unresolved_wait_conditions()?
            .into_iter()
            .filter(|wait| {
                wait.status == WaitConditionStatus::Active
                    && wait.work_item_id.as_deref() == Some(work_item_id)
            })
            .collect())
    }
}
// An original StartedTurn or frozen completion intent, rather than a target
// Work's qualification alone, permits observing same-incarnation cleanup.
fn validate_completion_read_admission_tx(
    tx: &rusqlite::Transaction<'_>,
    scope: &super::super::resident_input_evidence::InputEvidenceScope,
    state: &AgentState,
    target: &WorkItemRecord,
) -> Result<()> {
    use crate::runtime::resident_input_evidence::{
        InputEvidenceFamily as Family, InputEvidenceKey as Key,
    };
    let current = state.current_execution_binding.as_ref().filter(|binding| {
        binding.work_item_id.as_deref() == Some(target.id.as_str())
            && state.current_turn_id.as_deref() == Some(binding.turn_id.as_str())
            && state.current_run_id.is_some()
    });
    let (source, turn_id) = if let Some(binding) = current {
        (binding.source_message_id.as_str(), binding.turn_id.as_str())
    } else {
        let intent = target
            .completion_intent
            .as_ref()
            .filter(|intent| {
                target.state == WorkItemState::Completing && intent.work_item_id == target.id
            })
            .context("Deleting completion read has no original dispatch or completion intent")?;
        (
            intent
                .source_message_id
                .as_deref()
                .context("original completion source missing")?,
            intent
                .source_turn_id
                .as_deref()
                .context("original completion Turn missing")?,
        )
    };
    // Bounded addresses only: no source/Turn body is cloned by this observation.
    // Qualification below still verifies the canonical body/digest and namespace.
    let actual: bool = tx.query_row(
        "SELECT EXISTS(
          SELECT 1 FROM turn_records t
          JOIN conversation_input_assignments a ON a.turn_id=t.turn_id AND a.agent_id=t.agent_id
          JOIN messages m ON m.message_id=a.message_id AND m.agent_id=a.agent_id
          WHERE t.agent_id=?1 AND t.turn_id=?2 AND a.message_id=?3
            AND t.current_work_item_id=?4 AND json_extract(t.payload_json,'$.current_work_item_id')=?4
            AND json_extract(t.payload_json,'$.agent_id')=t.agent_id
            AND json_extract(t.payload_json,'$.turn_id')=t.turn_id
            AND json_extract(t.payload_json,'$.turn_index')=t.turn_index
            AND json_extract(t.payload_json,'$.run_id') IS t.run_id
            AND t.trigger_message_id=?3 AND json_extract(t.payload_json,'$.trigger.message_id')=?3
            AND EXISTS(SELECT 1 FROM json_each(t.payload_json,'$.input_message_ids') WHERE value=?3)
            AND m.evidence_id=m.message_id AND json_extract(m.payload_json,'$.id')=m.message_id
            AND json_extract(m.payload_json,'$.agent_id')=m.agent_id AND m.message_seq IS NOT NULL
            AND json_extract(m.payload_json,'$.message_seq')=m.message_seq
            AND (?5=0 OR (t.run_id IS ?6 AND t.turn_index=?7
              AND t.terminal_kind IS NULL AND json_type(t.payload_json,'$.terminal') IS NULL)))",
        rusqlite::params![scope.agent_id, turn_id, source, target.id,
            current.is_some(), state.current_run_id, state.turn_index],
        |row| row.get(0),
    )?;
    anyhow::ensure!(
        actual,
        "Deleting completion read differs from its actual admitted Work Turn"
    );
    crate::runtime_db::input_evidence_snapshot::ExistingAdmissionInputProof::prepare_tx(
        tx,
        scope,
        BTreeSet::from([
            Key::new(Family::Message, source),
            Key::new(Family::Turn, turn_id),
        ]),
        BTreeSet::new(),
    )?;
    Ok(())
}

impl RuntimeHandle {
    #[inline(never)]
    pub(super) fn prepare_work_command_read<'a>(
        &'a self,
        target: &'a WorkItemRecord,
        mode: WorkCommandReadMode,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<WorkCommandRead>> + Send + 'a>>
    {
        Box::pin(async move {
            let mut owner = self.begin_mutation().await?;
            anyhow::ensure!(
                target.agent_id == owner.state.id,
                "Work command target scope differs"
            );
            let mut request = WorkCaptureRequest::current();
            if !matches!(mode, WorkCommandReadMode::Focus { .. }) {
                request.nonopen_limit = 0;
            }
            request
                .mandatory_roots
                .insert(WorkKey::new(WorkFamily::Work, &target.id));
            let scheduling_request = matches!(mode, WorkCommandReadMode::Focus { .. }).then(|| {
                super::super::resident_scheduling::SchedulingCaptureRequest {
                    include_live: true,
                    history_limit: 0,
                    required_keys: Default::default(),
                }
            });
            if let Some(scheduling) = scheduling_request.as_ref() {
                match owner.capture_scheduling_read(scheduling) {
                    Ok(_) => {}
                    Err(error)
                        if error
                            .downcast_ref::<super::super::resident_scheduling::SchedulingReadError>(
                            )
                            .is_some() =>
                    {
                        owner
                            .prepare_owner_scheduling_only_request(scheduling)
                            .await?;
                    }
                    Err(error) => return Err(error),
                }
            }
            owner.prepare_owner_work_request(&request).await?;
            let work_token = owner.capture_published_root()?.token;
            let read = owner.capture_work_read(&request)?;
            let triggers = scheduling_request
                .as_ref()
                .map(|request| {
                    let scheduling = owner.capture_scheduling_read(request)?;
                    anyhow::ensure!(
                        scheduling.token == work_token && scheduling.state == read.state,
                        "Work focus Trigger publication differs"
                    );
                    super::super::trigger_decision_reads::ActiveTriggerDecisionRead::from_selected(
                        &scheduling.scheduling,
                        &read.work,
                    )
                })
                .transpose()?;
            let actual = read
                .work
                .work_item(&target.id)?
                .context("Work command target is absent")?;
            if actual != target {
                return Err(RuntimeError::new(
                    RuntimeErrorDomain::Conflict,
                    "work_item_changed_during_preparation",
                    "the target WorkItem changed before command preparation",
                )
                .with_safe_context("work_item_id", &target.id)
                .into());
            }
            let protocol = self.inner.runtime_db.transaction(|tx| {
                let durable =
                    crate::runtime_db::context_inputs::ContextDurableRead::new(tx, &read.state.id);
                let facts = durable.scope_facts()?;
                anyhow::ensure!(
                    facts.state.as_deref() == Some(read.state.as_ref())
                        && facts.control_revision.is_some()
                        && facts
                            .identity
                            .as_ref()
                            .is_some_and(|identity| identity.agent_id == read.work.scope.agent_id
                                && identity.incarnation == read.work.scope.identity_incarnation),
                    "Work command canonical scope/State differs from its captured root"
                );
                if !matches!(mode, WorkCommandReadMode::Focus { .. })
                    && facts.identity.as_ref().is_some_and(|identity| {
                        identity.status == crate::types::AgentRegistryStatus::Deleting
                    })
                {
                    validate_completion_read_admission_tx(
                        tx,
                        &read.work.scope,
                        &read.state,
                        target,
                    )?;
                    let proof = crate::runtime_db::work_snapshot::prepare_original_work_write_tx(
                        tx,
                        &read.work.scope,
                        &BTreeSet::from([WorkKey::new(WorkFamily::Work, &target.id)]),
                    )?;
                    proof.validate_domain_observation_tx(tx, read.work.revision)?;
                } else {
                    crate::runtime_db::work_snapshot::validate_work_domain_observation_tx(
                        tx,
                        &read.work.scope,
                        read.work.revision,
                    )?;
                }
                match mode {
                    WorkCommandReadMode::Focus { clear_blocker } => {
                        let needs_protocol = clear_blocker
                            || !read.work.active_frame_ids.is_empty()
                            || read
                                .state
                                .current_work_item_id
                                .as_deref()
                                .is_some_and(|id| id != target.id);
                        if needs_protocol {
                            durable.execution_protocol_state(&read.state.id)
                        } else {
                            Ok(None)
                        }
                    }
                    WorkCommandReadMode::CompletionIntent => Ok(None),
                    WorkCommandReadMode::Completion => {
                        durable.execution_protocol_state(&read.state.id)
                    }
                }
            })?;
            let queue = triggers
                .map(|triggers| read.work.work_queue(&read.state, triggers.records))
                .transpose()?;
            drop(owner);
            Ok(WorkCommandRead {
                state: read.state,
                work: read.work,
                queue,
                protocol,
            })
        })
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "work_planning/tests.rs"]
mod tests;
