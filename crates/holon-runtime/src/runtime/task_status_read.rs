//! Status projection retains only the selected original facts.
use super::*;
use crate::types::TaskStatusSnapshot;

pub struct TaskStatusRead {
    pub snapshot: TaskStatusSnapshot,
    _selected: CurrentTaskRecordRead,
    _query: Option<super::super::task_queries::TaskQueryLease>,
}

impl RuntimeHandle {
    fn capture_task_status_material(&self, id: &str) -> Result<TaskStatusRead> {
        self.capture_task_status_material_with_query(id, None)
    }

    fn capture_task_status_material_with_query(
        &self,
        id: &str,
        query: Option<super::super::task_queries::TaskQueryLease>,
    ) -> Result<TaskStatusRead> {
        let selected = self.capture_current_task_record(id)?;
        let record = selected
            .tasks
            .records
            .iter()
            .find(|record| {
                record.locator.key.family == TaskFamily::Task && record.locator.key.id == id
            })
            .ok_or_else(|| {
                crate::runtime_error::RuntimeError::not_found(
                    "task_not_found",
                    format!("task {id} not found"),
                )
                .with_safe_context("task_id", id)
            })?;
        let head = selected
            .tasks
            .coverage
            .status
            .heads
            .get(id)
            .ok_or(TaskReadError::IncompleteStatusProjection)?;
        let observed = head.overlay(record)?;
        let mut snapshot = TaskStatusSnapshot::from_task_record(&observed);
        snapshot.child_supervision = head.child_supervision(record)?;
        Ok(TaskStatusRead {
            snapshot,
            _selected: selected,
            _query: query,
        })
    }

    /// Ordinary prepared reads are pure. Only an explicitly named missing
    /// historical Task enters the original owner preparation protocol.
    pub async fn task_status_read(&self, id: &str) -> Result<TaskStatusRead> {
        let mut read = match self
            .with_task_publication(|| self.capture_task_status_material(id))
            .await
        {
            Ok(read) => read,
            Err(error) if matches!(error.downcast_ref::<TaskReadError>(),Some(TaskReadError::NeedsPreparation(key)) if key.family == TaskFamily::Task && key.id == id) =>
            {
                let mut owner = self.begin_mutation().await?;
                let required = [TaskKey::new(TaskFamily::Task, id)];
                let query =
                    self.register_task_query(super::super::task_queries::TaskQuerySpec {
                        required_keys: &required,
                        ..Default::default()
                    })?;
                owner.prepare_owner_task_query(&query).await?;
                drop(owner);
                self.with_task_publication(|| {
                    self.capture_task_status_material_with_query(id, Some(query))
                })
                .await?
            }
            Err(error) => return Err(error),
        };
        if read
            ._selected
            .record()
            .is_some_and(TaskRecord::is_child_agent_task)
            && matches!(
                read.snapshot.status,
                TaskStatus::Queued
                    | TaskStatus::Running
                    | TaskStatus::Cancelling
                    | TaskStatus::Interrupted
            )
        {
            if let (Some(bridge), Some(child), Some(target)) = (
                self.inner.host_bridge.as_ref(),
                read.snapshot.child_agent_id.as_deref(),
                read.snapshot.target.as_ref(),
            ) {
                if target.kind == crate::types::TaskTargetKind::ChildAgent
                    && target.agent_id == child
                {
                    // A child can be publishing a new snapshot while its
                    // parent's TaskStatus is being rendered. Retry observation
                    // within the same budget used by GetAgent, rechecking the
                    // target incarnation on each read.
                    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
                    let observation = loop {
                        match bridge.child_observability(target).await {
                            Err(error)
                                if crate::runtime_db::is_observer_publication_busy(&error) =>
                            {
                                let retry_at = tokio::time::Instant::now()
                                    + std::time::Duration::from_millis(20);
                                if retry_at >= deadline {
                                    return Err(error);
                                }
                                tokio::time::sleep_until(retry_at).await;
                                if tokio::time::Instant::now() >= deadline {
                                    return Err(error);
                                }
                            }
                            result => break result?,
                        }
                    };
                    if let Some(observation) = observation {
                        read.snapshot.child_observability = Some(observation);
                    }
                }
            }
        }
        if let Some(observed) = read._selected.record() {
            if crate::runtime_db::initial_input_delivery::is_new_subagent_invocation_task(observed)
            {
                let db = self.inner.runtime_db.clone();
                let observed_task = observed.clone();
                let judgment = tokio::task::spawn_blocking(move || {
                    let ctx =
                        crate::runtime_db::initial_input_delivery::InitialInputJudgmentContext::for_task_status(
                            &observed_task,
                        );
                    crate::runtime_db::initial_input_delivery::evaluate_initial_input_delivery(
                        &db,
                        &observed_task,
                        &ctx,
                    )
                })
                .await?;
                read.snapshot.initial_input_delivery = Some(judgment);
            }
        }
        Ok(read)
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::tests::support::LifecycleHarness;

    #[tokio::test]
    async fn acknowledged_status_reads_keep_selected_material_across_await_without_storage(
    ) -> Result<()> {
        let harness = LifecycleHarness::new();
        let runtime = harness.runtime();
        let at = chrono::Utc::now();
        let task = TaskRecord {
            id: "owned-status".into(),
            agent_id: "default".into(),
            kind: crate::types::TaskKind::CommandTask,
            status: TaskStatus::Completed,
            created_at: at,
            updated_at: at,
            parent_message_id: None,
            work_item_id: None,
            summary: Some("actual original status".into()),
            detail: Some(serde_json::json!({"output_summary":"kept"})),
            recovery: None,
        };
        runtime
            .persist_task_transition(&task, "task_completed")
            .await?;
        let _resource_refresh = runtime.hold_resource_preparation_for_test().await?;
        runtime.runtime_db().transaction(|tx| {
            tx.execute_batch("ALTER TABLE tasks RENAME TO status_owned_tasks_forbidden;ALTER TABLE agent_states RENAME TO status_owned_state_forbidden;ALTER TABLE agent_identities RENAME TO status_owned_identity_forbidden;ALTER TABLE control_cancellation_obligations RENAME TO status_owned_control_forbidden;ALTER TABLE work_item_delegations RENAME TO status_owned_delegation_forbidden;")?;
            Ok(())
        })?;
        let read = runtime.task_status_read(&task.id).await?;
        assert_eq!(read.snapshot, TaskStatusSnapshot::from_task_record(&task));
        tokio::task::yield_now().await;
        let repeat = runtime.task_status_read(&task.id).await?;
        assert_eq!(read.snapshot, repeat.snapshot);
        Ok(())
    }
}
