//! Named acquisition for the already accepted TaskResult reducer route.
use super::*;
use crate::runtime::resident_task::{
    CanonicalTaskFact, CapturedTasks, TaskCaptureRequest, TaskFamily, TaskKey, TaskReadError,
    TaskResultDependencyRelation,
};
use crate::runtime::resident_work::{
    CanonicalWorkRecord, CapturedWork, WorkAvailability, WorkCaptureRequest, WorkFamily, WorkKey,
    WorkReadError,
};
use crate::runtime_db::{
    task_snapshot::{TaskDomainLoadRequest, TaskResultParentRead},
    TaskResultSettlementDisposition, TaskResultSettlementRecord,
};
use crate::types::{
    AdmissionContext, AuthorityClass, MessageDeliverySurface, MessageKind, MessageOrigin,
};
use std::collections::BTreeSet;

/// Only this module mints the parsed-source branch. The Task's two constructor
/// clocks are local facts; every source-derived field must equal the real parser.
pub(crate) struct AcceptedTaskResultSource<'a> {
    message: &'a MessageEnvelope,
    candidate: &'a TaskRecord,
    replay: Option<&'a scheduler_executor::TaskResultReplayProjection>,
}
impl<'a> AcceptedTaskResultSource<'a> {
    #[cfg(test)]
    pub(crate) fn prepare_read_fixture(
        scope: &resident_input_evidence::InputEvidenceScope,
        message: &'a MessageEnvelope,
        candidate: &'a TaskRecord,
    ) -> Result<Self> {
        parsed_source_inner(scope, message, candidate, None)
    }

    pub(crate) fn validate_candidate(
        &self,
        message: &MessageEnvelope,
        candidate: &TaskRecord,
    ) -> Result<()> {
        anyhow::ensure!(
            self.message == message && self.candidate == candidate,
            "TaskResult parsed source changed"
        );
        Ok(())
    }

    pub(crate) fn validate_canonical_source(
        &self,
        source: &resident_input_evidence::QualifiedInputEvidence,
    ) -> Result<()> {
        if let Some(replay) = self.replay {
            return replay.validate(source, self.message);
        }
        anyhow::ensure!(
            matches!(&source.record,
                resident_input_evidence::PreparedInputEvidence::Message(actual)
                    if actual == self.message),
            "TaskResult source differs from accepted canonical Message"
        );
        Ok(())
    }
}
fn parsed_source_inner<'a>(
    scope: &resident_input_evidence::InputEvidenceScope,
    message: &'a MessageEnvelope,
    candidate: &'a TaskRecord,
    replay: Option<&'a scheduler_executor::TaskResultReplayProjection>,
) -> Result<AcceptedTaskResultSource<'a>> {
    anyhow::ensure!(
        message.agent_id == scope.agent_id
            && candidate.agent_id == scope.agent_id
            && message.kind == MessageKind::TaskResult
            && message.authority_class == AuthorityClass::RuntimeInstruction
            && message.admission_context == Some(AdmissionContext::RuntimeOwned)
            && message.delivery_surface == Some(MessageDeliverySurface::TaskRejoin)
            && message.task_id.as_deref() == Some(candidate.id.as_str())
            && matches!(&message.origin,MessageOrigin::Task{task_id} if task_id==&candidate.id),
        "TaskResult parent read requires its original runtime-owned source"
    );
    let mut actual = super::tasks::task_from_message(message, &scope.agent_id)?;
    actual.created_at = candidate.created_at;
    actual.updated_at = candidate.updated_at;
    anyhow::ensure!(
        actual == *candidate,
        "TaskResult candidate differs from its original Message parser"
    );
    Ok(AcceptedTaskResultSource {
        message,
        candidate,
        replay,
    })
}
fn work_request(id: Option<&str>) -> WorkCaptureRequest {
    WorkCaptureRequest {
        include_live: false,
        nonopen_limit: 0,
        mandatory_roots: id
            .into_iter()
            .map(|id| WorkKey::new(WorkFamily::Work, id))
            .collect(),
        latest_result_work_ids: BTreeSet::new(),
        required_turn_ids: BTreeSet::new(),
        required_task_ids: BTreeSet::new(),
        required_trigger_message_ids: BTreeSet::new(),
    }
}
fn exact_task_request(keys: BTreeSet<TaskKey>) -> TaskCaptureRequest {
    TaskCaptureRequest {
        include_active: false,
        include_unsettled: false,
        terminal_limit: 0,
        recovery_source_ids: Default::default(),
        required_keys: keys,
    }
}
fn required_domains(mutation: &state_mutation::RuntimeMutation) -> Result<()> {
    let root = mutation.capture_published_root()?;
    root.tasks.as_ref().ok_or(TaskReadError::IncompleteActive)?;
    root.work.as_ref().ok_or(WorkReadError::IncompleteLive)?;
    root.input_evidence.as_ref().ok_or_else(|| {
        resident_input_evidence::InputEvidenceReadError::NeedsPreparation(
            resident_input_evidence::InputEvidenceKey::new(
                resident_input_evidence::InputEvidenceFamily::Message,
                "TaskResult route",
            ),
        )
    })?;
    Ok(())
}
fn capture_domains(
    mutation: &state_mutation::RuntimeMutation,
    work_request: &WorkCaptureRequest,
    task_request: &TaskCaptureRequest,
) -> Result<(Arc<AgentState>, CapturedWork, CapturedTasks)> {
    let root = mutation.capture_published_root()?;
    let scope = mutation.input_evidence_scope();
    let work = root.work.as_ref().ok_or(WorkReadError::IncompleteLive)?;
    let tasks = root.tasks.as_ref().ok_or(TaskReadError::IncompleteActive)?;
    let inputs = root
        .input_evidence
        .as_ref()
        .context("TaskResult Input domain is not prepared")?;
    anyhow::ensure!(
        work.scope() == &scope && tasks.scope() == &scope && inputs.scope() == &scope,
        "TaskResult publication scopes differ"
    );
    Ok((
        root.state.clone(),
        work.capture(work_request)?,
        tasks.capture(task_request)?,
    ))
}
fn owner_disposition(
    work: &CapturedWork,
    id: &str,
) -> Result<Option<TaskResultSettlementDisposition>> {
    let key = WorkKey::new(WorkFamily::Work, id);
    if work.observations.get(&key) == Some(&WorkAvailability::Pruned) {
        return Err(WorkReadError::NeedsPreparation(key).into());
    }
    match work.lookup(&key)? {
        None => Ok(Some(TaskResultSettlementDisposition::OwnerMissing)),
        Some(record) => {
            record.validate(&work.scope)?;
            let CanonicalWorkRecord::Work(owner) = &record.record else {
                anyhow::bail!("TaskResult owner family differs")
            };
            Ok((owner.state != WorkItemState::Open)
                .then_some(TaskResultSettlementDisposition::OwnerClosed))
        }
    }
}

pub(super) struct TaskResultOwnerRead {
    tasks: Option<CapturedTasks>,
    work: Option<CapturedWork>,
    owner_id: Option<String>,
}
impl TaskResultOwnerRead {
    pub(super) fn disposition(&self) -> Result<Option<TaskResultSettlementDisposition>> {
        let (Some(tasks), Some(work), Some(id)) = (&self.tasks, &self.work, &self.owner_id) else {
            return Ok(None);
        };
        anyhow::ensure!(tasks.scope == work.scope, "TaskResult owner domains differ");
        owner_disposition(work, id)
    }
}

/// Kept as selected captures only, so the ordinary decision can be exercised
/// with every durable Task/Work/Turn/Brief reader disabled.
pub(super) struct TaskResultRoutingRead {
    tasks: CapturedTasks,
    _work: CapturedWork,
    ignore: bool,
    parent: Option<TaskResultParentRead>,
}
impl TaskResultRoutingRead {
    pub(super) fn should_ignore(&self) -> bool {
        self.ignore
    }
    pub(super) fn parent_delivered(&self) -> Result<bool> {
        // Keep the exact selected Task allocation with this pure decision.
        anyhow::ensure!(
            self.tasks.scope == self._work.scope,
            "TaskResult selected domains differ"
        );
        self.parent
            .as_ref()
            .map_or(Ok(false), TaskResultParentRead::parent_delivered)
    }
}
impl RuntimeHandle {
    pub(super) async fn acquire_task_result_owner(
        &self,
        settlement: &TaskResultSettlementRecord,
    ) -> Result<TaskResultOwnerRead> {
        let Some(id) = settlement.work_item_id.as_deref() else {
            return Ok(TaskResultOwnerRead {
                tasks: None,
                work: None,
                owner_id: None,
            });
        };
        let mut mutation = self.begin_mutation().await?;
        required_domains(&mutation)?;
        let (_, record_limit, byte_limit) = mutation.context_input_evidence_policy()?;
        let task_request = exact_task_request(BTreeSet::from([TaskKey::new(
            TaskFamily::ResultSettlement,
            &settlement.result_identity,
        )]));
        mutation
            .prepare_owner_task_domain_request(&TaskDomainLoadRequest {
                recovery_at: None,
                query: Default::default(),
                capture: task_request.clone(),
                record_limit,
                byte_limit,
            })
            .await?;
        let captured = mutation.capture_task_read(&task_request)?;
        // Invalid dependencies carry no Work ownership grant. Preserve their
        // original settlement actor's outcome without following the raw hint.
        let relation = captured
            .tasks
            .result_dependency(&settlement.result_identity)?;
        if matches!(
            &relation.relation,
            TaskResultDependencyRelation::Invalid { .. }
        ) {
            return Ok(TaskResultOwnerRead {
                tasks: Some(captured.tasks),
                work: None,
                owner_id: None,
            });
        }
        let result = captured
            .tasks
            .lookup(&TaskKey::new(
                TaskFamily::ResultSettlement,
                &settlement.result_identity,
            ))?
            .context("TaskResult original settlement is absent")?;
        let CanonicalTaskFact::ResultSettlement(actual) = &result.fact else {
            anyhow::bail!("TaskResult settlement family differs")
        };
        anyhow::ensure!(
            actual.agent_id == settlement.agent_id
                && actual.task_id == settlement.task_id
                && actual.message_id == settlement.message_id
                && actual.work_item_id == settlement.work_item_id,
            "TaskResult original settlement address changed"
        );
        drop(captured);
        let request = work_request(Some(id));
        mutation.prepare_owner_work_request(&request).await?;
        let (_, work, tasks) = capture_domains(&mutation, &request, &task_request)?;
        tasks.result_dependency(&settlement.result_identity)?;
        Ok(TaskResultOwnerRead {
            tasks: Some(tasks),
            work: Some(work),
            owner_id: Some(id.to_owned()),
        })
    }

    #[cfg(test)]
    pub(super) async fn acquire_task_result_routing(
        &self,
        message: &MessageEnvelope,
        candidate: &TaskRecord,
    ) -> Result<TaskResultRoutingRead> {
        self.acquire_task_result_routing_for_dispatch(message, candidate, None)
            .await
    }
    pub(super) async fn acquire_task_result_routing_for_dispatch(
        &self,
        message: &MessageEnvelope,
        candidate: &TaskRecord,
        replay: Option<&scheduler_executor::TaskResultReplayProjection>,
    ) -> Result<TaskResultRoutingRead> {
        let mut mutation = self.begin_mutation().await?;
        required_domains(&mutation)?;
        let scope = mutation.input_evidence_scope();
        let (_, record_limit, byte_limit) = mutation.context_input_evidence_policy()?;
        let task_request = exact_task_request(BTreeSet::from([TaskKey::new(
            TaskFamily::Task,
            &candidate.id,
        )]));
        mutation
            .prepare_owner_task_domain_request(&TaskDomainLoadRequest {
                recovery_at: None,
                query: Default::default(),
                capture: task_request.clone(),
                record_limit,
                byte_limit,
            })
            .await?;
        let work_request = work_request(None);
        // Select all three domains from one final publication. The empty Work
        // selector is explicit; it grants no additional historical Work body.
        let (state, work, tasks) = capture_domains(&mutation, &work_request, &task_request)?;
        let current = super::task_reads::dispatch_task_record(&tasks, &candidate.id)?;
        let ignore = super::task_state_reducer::should_ignore_task_update_ref(current, candidate);
        let parent = if ignore {
            None
        } else {
            // The incoming parent is a source relationship even when a
            // canonical Task already exists with older/missing detail.
            let parsed = parsed_source_inner(&scope, message, candidate, replay)?;
            let task_fact = tasks.lookup(&TaskKey::new(TaskFamily::Task, &candidate.id))?;
            let request = TaskDomainLoadRequest {
                recovery_at: None,
                query: Default::default(),
                capture: task_request.clone(),
                record_limit,
                byte_limit,
            };
            Some(self.inner.runtime_db.transaction(|tx| {
                crate::runtime_db::task_snapshot::prepare_task_result_parent_read_tx(
                    tx,
                    &scope,
                    &state,
                    tasks.coverage.revision,
                    work.revision,
                    task_fact.map(Arc::as_ref),
                    message,
                    candidate,
                    Some(&parsed),
                    (0, 0),
                    &request,
                    &self.inner.input_evidence_budget,
                )
            })?)
        };
        Ok(TaskResultRoutingRead {
            tasks,
            _work: work,
            ignore,
            parent,
        })
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "task_result_routing_tests.rs"]
mod tests;
