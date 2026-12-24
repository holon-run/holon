//! Stop owns its frozen local plan before SQL and acknowledges before continuation.
use super::*;
use super::{
    resident_task::{
        CanonicalTaskFact, QualifiedTaskFact, TaskCaptureRequest, TaskFamily, TaskKey,
    },
    task_stop_effects::PreparedTaskStopEffects,
    task_stop_intent::FrozenTaskStopIntent,
};
use crate::runtime_db::{
    task_stop::{TaskStopChildTarget, TaskStopRecord},
    transitions::{PreparedInputTransition, PreparedTaskTransition, TaskTransitionCommand},
};
use crate::runtime_error::RuntimeError;
use rusqlite::OptionalExtension;

struct StopChildObservation {
    target: Option<TaskStopChildTarget>,
}
struct AcceptedTaskStop {
    original: Arc<TaskStopRecord>,
    local: Arc<PreparedTaskStopEffects>,
    worker: task_stop_effects::OriginalTaskStopWorker,
    published: Option<task_stop_effects::PublishedTaskStopEffects>,
}
pub(super) struct OwnedTaskStopReply {
    pub(super) task: TaskRecord,
}

impl RuntimeHandle {
    /// Register before the first await; caller loss cannot detach continuation.
    pub(super) fn start_original_task_stop_owned(
        &self,
        task_id: &str,
    ) -> Result<tokio::sync::oneshot::Receiver<Result<OwnedTaskStopReply>>> {
        self.start_original_task_stop_owned_with_initial_fault(
            task_id,
            self.take_transition_fault(),
        )
    }

    pub(super) fn start_original_task_stop_owned_with_initial_fault(
        &self,
        task_id: &str,
        initial_fault: Option<TransitionFaultPoint>,
    ) -> Result<tokio::sync::oneshot::Receiver<Result<OwnedTaskStopReply>>> {
        let nonce = crate::ids::audit_event_id();
        let task_id = task_id.to_owned();
        let runtime = self.clone();
        let (reply, received) = tokio::sync::oneshot::channel();
        self.spawn_owned_mutation(async move {
            let accepted = match runtime
                .prepare_task_stop_commit_with_fault(&task_id, nonce, initial_fault)
                .await
            {
                Ok(accepted) => accepted,
                Err(error) => {
                    let _ = reply.send(Err(error));
                    return;
                }
            };
            // A confirmed initial NoHandle ACK can already have no pending
            // facet. It needs no signal capability and still returns that ACK.
            if !accepted.original.progress.is_pending() {
                let answer = (|| -> Result<OwnedTaskStopReply> {
                    anyhow::ensure!(
                        accepted.original.intent.signal
                            == crate::runtime_db::task_stop::TaskStopSignal::NoHandle
                            && accepted.original.intent.lease_id.is_none(),
                        "initial completed Stop unexpectedly owns a physical signal"
                    );
                    accepted
                        .local
                        .finished
                        .store(true, std::sync::atomic::Ordering::Release);
                    runtime
                        .inner
                        .task_stop_effects
                        .release_finished(&accepted.local)?;
                    Ok(OwnedTaskStopReply {
                        task: accepted.original.ack_task.clone(),
                    })
                })();
                let _ = reply.send(answer);
                return;
            }
            let published = match accepted.published {
                Some(published) => published,
                None => {
                    let _ = reply.send(Err(anyhow::anyhow!(
                        "pending initial TaskStop omitted its original publication"
                    )));
                    return;
                }
            };
            // This capability has exact ACK/epoch/lease binding; no map lookup.
            published.signal_original();
            // An abandoned caller releases only its reply, never this worker.
            let _ = reply.send(Ok(OwnedTaskStopReply {
                task: accepted.original.ack_task.clone(),
            }));
            if let Err(error) = runtime
                .continue_published_task_stop_owned(
                    accepted.original.clone(),
                    published,
                    accepted.worker,
                )
                .await
            {
                tracing::warn!(task_id=%task_id, effect_seq=accepted.original.effect_seq,
                    error=%error, "original TaskStop continuation remains durable");
            }
        })?;
        Ok(received)
    }

    /// Result responsibility does not wait for a physical join or child cleanup.
    /// Sparse/retired routing is owned separately by the Host metadata actor.
    #[cfg(test)]
    async fn commit_original_task_stop_result(&self, original: &TaskStopRecord) -> Result<()> {
        let Some(plan) = &original.intent.result else {
            return Ok(());
        };
        let mut mutation = self.begin_mutation().await?;
        anyhow::ensure!(
            mutation.input_evidence_scope() == original.intent.task.scope,
            "TaskStop Result runtime differs from original owner"
        );
        let prepared = PreparedInputTransition::task_stop_result(original)?
            .with_task_stop_result_fault(self.take_transition_fault())?;
        let result = mutation.commit_current_task_stop_phase(prepared).await?;
        anyhow::ensure!(
            result.ack.original_nonce == original.prepared.command_nonce()
                && result.ack.binding == original.receipt_binding(),
            "TaskStop Result ACK differs from original Stop"
        );
        let actual = result
            .ack
            .result
            .as_ref()
            .context("TaskStop Result ACK omitted its actual outcome")?;
        anyhow::ensure!(
            actual.phase_nonce == plan.phase_nonce,
            "TaskStop Result ACK changed its original continuation address"
        );
        if let crate::runtime_db::task_stop::TaskStopResultOutcome::Delivered {
            message_id, ..
        } = &actual.outcome
        {
            anyhow::ensure!(
                message_id == &plan.message.id,
                "TaskStop Result ACK changed its original feedback identity"
            );
        }
        Ok(())
    }

    /// Discovery only: the original Task and child are rechecked under the final group.
    fn observe_stop_child_target(
        &self,
        qualified: &QualifiedTaskFact,
    ) -> Result<StopChildObservation> {
        let CanonicalTaskFact::Task(task) = &qualified.fact else {
            bail!("TaskStop child discovery requires original Task");
        };
        let child = task
            .detail
            .as_ref()
            .and_then(|d| d.get("child_agent_id"))
            .and_then(Value::as_str)
            .filter(|_| task.is_child_agent_task());
        let Some(child) = child else {
            return Ok(StopChildObservation { target: None });
        };
        self.inner.runtime_db.transaction(|tx| {
            // No child State or body is returned. Missing/mismatched association grants no child target.
            let incarnation: Option<Option<u64>> = tx.query_row(
                "SELECT CASE WHEN json_valid(payload_json) THEN CASE WHEN kind='child' AND ownership='parent_supervised' AND status IN ('active','deleting','deleted') AND parent_agent_id=?2 AND delegated_from_task_id=?3 AND json_extract(payload_json,'$.agent_id')=agent_id AND json_extract(payload_json,'$.kind')=kind AND json_extract(payload_json,'$.visibility')=visibility AND json_extract(payload_json,'$.ownership')=ownership AND json_extract(payload_json,'$.status')=status AND json_extract(payload_json,'$.parent_agent_id')=parent_agent_id AND json_extract(payload_json,'$.delegated_from_task_id')=delegated_from_task_id THEN CASE WHEN json_type(payload_json,'$.incarnation') IS NULL THEN 1 WHEN json_type(payload_json,'$.incarnation')='integer' AND json_extract(payload_json,'$.incarnation')>0 THEN json_extract(payload_json,'$.incarnation') END END END FROM agent_identities WHERE agent_id=?1",
                rusqlite::params![child, task.agent_id, task.id], |r| r.get(0),
            ).optional()?;
            let target = incarnation.flatten().map(|incarnation| TaskStopChildTarget {
                scope: resident_input_evidence::InputEvidenceScope { agent_id: child.to_owned(), identity_incarnation: incarnation },
                parent_agent_id: task.agent_id.clone(), creation_task_id: task.id.clone(),
            });
            Ok(StopChildObservation { target })
        })
    }

    #[cfg(test)]
    async fn prepare_task_stop_commit(
        &self,
        task_id: &str,
        nonce: String,
    ) -> Result<AcceptedTaskStop> {
        Box::pin(self.prepare_task_stop_commit_with_fault(
            task_id,
            nonce,
            self.take_transition_fault(),
        ))
        .await
    }

    async fn prepare_task_stop_commit_with_fault(
        &self,
        task_id: &str,
        nonce: String,
        initial_fault: Option<TransitionFaultPoint>,
    ) -> Result<AcceptedTaskStop> {
        let request = TaskCaptureRequest {
            include_active: false,
            include_unsettled: false,
            terminal_limit: 0,
            recovery_source_ids: Default::default(),
            required_keys: std::collections::BTreeSet::from([TaskKey::new(
                TaskFamily::Task,
                task_id,
            )]),
        };
        let mut first = self.begin_mutation().await?;
        first.prepare_owner_task_request(&request).await?;
        let mut original = first.capture_tasks(&request)?;
        let key = TaskKey::new(TaskFamily::Task, task_id);
        let original_binding = {
            let qualified = original.lookup(&key)?.ok_or_else(|| {
                RuntimeError::validation(
                    "task_not_running",
                    format!("task {task_id} is not currently running"),
                )
                .with_safe_context("task_id", task_id)
            })?;
            let CanonicalTaskFact::Task(task) = &qualified.fact else {
                bail!("TaskStop original family differs");
            };
            let lease = self
                .inner
                .task_handles
                .lock()
                .await
                .get(task_id)
                .and_then(command_task::ManagedTaskHandle::control_lease);
            match lease {
                Some(lease) => match lease.original_child()? {
                    Some(source) if !source.monitor_binding_confirmed() => {
                        anyhow::ensure!(
                            lease.matches_task_generation(task)
                                && source.address().scope == first.input_evidence_scope(),
                            "TaskStop binding belongs to another original producer generation"
                        );
                        Some((lease, source))
                    }
                    _ => None,
                },
                None => None,
            }
        };
        let coordinated_lease = if let Some((lease, source)) = original_binding {
            // A finite spawn and binding may acquire this same parent owner.
            // Keep only the original producer capability across that boundary.
            drop(original);
            drop(first);
            self.continue_original_child_spawn(source.clone()).await?;
            if source.observed_terminal().is_some() {
                self.continue_original_child_terminal(source.clone())
                    .await?;
                return Err(RuntimeError::validation(
                    "task_not_running",
                    format!("task {task_id} already reached its original terminal result"),
                )
                .with_safe_context("task_id", task_id)
                .into());
            }
            anyhow::ensure!(
                source.monitor_stage_present(),
                "TaskStop original spawn has no actual monitor binding stage"
            );
            anyhow::ensure!(
                self.continue_original_child_monitor_binding(source).await?,
                "TaskStop original monitor binding remains unavailable"
            );
            first = self.begin_mutation().await?;
            first.prepare_owner_task_request(&request).await?;
            original = first.capture_tasks(&request)?;
            Some(lease)
        } else {
            None
        };
        let qualified = original.lookup(&key)?.ok_or_else(|| {
            RuntimeError::validation(
                "task_not_running",
                format!("task {task_id} is not currently running"),
            )
            .with_safe_context("task_id", task_id)
        })?;
        let child = self.observe_stop_child_target(qualified)?;
        let mut mutation = if child.target.is_some() {
            // Only child coordination needs to release and reacquire the sorted group.
            drop(first);
            self.begin_task_stop_with_readonly_child(child.target.as_ref())
                .await?
        } else {
            first
        };
        mutation.prepare_owner_task_request(&request).await?;
        let selected = mutation.capture_tasks(&request)?;
        let current = selected
            .lookup(&key)?
            .context("TaskStop original Task disappeared")?;
        anyhow::ensure!(
            current.locator == qualified.locator,
            crate::runtime_db::RuntimeStateTransitionConflict::concurrent_mutation("task", task_id)
        );
        let CanonicalTaskFact::Task(task) = &current.fact else {
            bail!("TaskStop original family differs")
        };
        let handles = self.inner.task_handles.lock().await;
        let handle = handles.get(task_id);
        if let Some(original_lease) = coordinated_lease.as_ref() {
            anyhow::ensure!(
                handle
                    .and_then(command_task::ManagedTaskHandle::control_lease)
                    .is_some_and(|current| Arc::ptr_eq(&current, original_lease)),
                crate::runtime_db::RuntimeStateTransitionConflict::concurrent_mutation(
                    "task", task_id
                )
            );
        }
        if handle.is_none() && task.kind != TaskKind::CommandTask {
            anyhow::ensure!(
                task.status == TaskStatus::Interrupted
                    && task.is_child_agent_task()
                    && task
                        .detail
                        .as_ref()
                        .and_then(|d| d.get("child_agent_id"))
                        .and_then(Value::as_str)
                        .is_some(),
                RuntimeError::validation(
                    "task_not_running",
                    format!("task {task_id} is not currently running")
                )
                .with_safe_context("task_id", task_id)
            );
        }
        let frozen = FrozenTaskStopIntent::prepare(
            current,
            handle,
            self.inner.mutation_owner.owner_epoch(),
            child.target.as_ref(),
            self.now(),
        )?;
        let command = TaskTransitionCommand {
            agent_id: task.agent_id.clone(),
            expected_owner_incarnation: self.inner.identity_incarnation,
            task: frozen.task.clone(),
            agent_deletion: None,
            task_result_settlement: None,
            queue_entry: None,
            work_items: vec![],
            expected_wait_conditions: vec![],
            wait_conditions: vec![],
            agent_state: None,
            message_evidence: vec![],
            audit_events: vec![AuditEvent::legacy(
                "task_status_updated",
                serde_json::json!({"task_id":task.id,"task_status":frozen.task.status}),
            )],
            index_changes: vec![],
            notify_scheduler: true,
            commit_on_idempotent: false,
            fault: initial_fault,
        };
        let prepared = PreparedInputTransition::task(
            frozen.intent.task.scope.clone(),
            nonce,
            frozen.task.updated_at,
            PreparedTaskTransition::new(command, Default::default(), false, None, None)?
                .with_stop_intent(frozen.intent.clone())?,
        )?;
        let local =
            PreparedTaskStopEffects::freeze(prepared.descriptor(), &frozen.intent, task, handle)?;
        let worker = local
            .claim_worker()
            .context("new initial TaskStop worker already claimed")?;
        self.inner
            .task_stop_effects
            .retain_before_sql(local.clone())?;
        drop(handles);
        let initial = mutation.commit_initial_task_stop(prepared).await;
        local.mark_sql_finished();
        let ack = match initial {
            Ok(ack) => ack,
            Err(error) => {
                if crate::runtime_db::original_input_attempt_certainty(&error)
                    == Some(crate::runtime_db::PersistenceCertainty::DefinitelyNotCommitted)
                {
                    // The synchronous original attempt ended in a proven rollback.
                    self.inner
                        .task_stop_effects
                        .release_original_absence(&local)?;
                }
                return Err(error);
            }
        };
        let capture = mutation.capture_tasks(&request)?;
        let original = capture
            .stop_head(task_id)?
            .context("TaskStop ACK omitted original head")?;
        anyhow::ensure!(
            original.receipt_binding() == ack.binding,
            "TaskStop installed head differs from original ACK"
        );
        let original = original.clone();
        // Mint while the same owner still holds the complete initial ACK.
        // A later owner replacement cannot turn an acknowledged Stop into an
        // error merely by removing it from the current pending inventory.
        let published = if original.progress.is_pending() {
            Some(
                self.inner
                    .task_stop_effects
                    .confirm_published(&self.inner.mutation_owner, &original)?,
            )
        } else {
            None
        };
        Ok(AcceptedTaskStop {
            original,
            local,
            worker,
            published,
        })
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod initial_tests;
