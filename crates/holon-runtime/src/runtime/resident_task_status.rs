//! Read-only TaskStatus projections bound to the selected exact Task version.
use super::*;
use crate::types::ChildSupervisionProjection;
use serde_json::Value;

pub(crate) const TASK_WORKTREE_CLEANUP_FIELDS: [&str; 9] = [
    "cleanup_status",
    "cleanup_reason",
    "cleanup_error",
    "auto_cleaned_up",
    "changed_files",
    "retained_for_review",
    "actual_branch",
    "branch_cleanup_status",
    "branch_cleanup_error",
];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "availability", rename_all = "snake_case")]
pub(crate) enum TaskWorktreeObservation {
    #[default]
    Unavailable,
    Observed {
        fields: BTreeMap<String, Value>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TaskDelegationMetadata {
    pub child_agent_id: String,
    pub parent_work_item_id: String,
    pub child_work_item_id: String,
    pub delegation_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "availability", rename_all = "snake_case")]
pub(crate) enum TaskDelegationObservation {
    #[default]
    Unavailable,
    Observed {
        latest: Option<TaskDelegationMetadata>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TaskStatusProjectionObservation {
    pub task: TaskFactLocator,
    pub worktree: TaskWorktreeObservation,
    pub delegation: TaskDelegationObservation,
}

impl TaskStatusProjectionObservation {
    fn validate(&self, record: &QualifiedTaskFact) -> Result<()> {
        record.validate(&self.task.scope)?;
        ensure!(
            self.task == record.locator,
            "TaskStatus projection has another Task version"
        );
        let CanonicalTaskFact::Task(task) = &record.fact else {
            anyhow::bail!("TaskStatus projection has another family");
        };
        if let TaskWorktreeObservation::Observed { fields } = &self.worktree {
            ensure!(
                fields
                    .keys()
                    .all(|key| TASK_WORKTREE_CLEANUP_FIELDS.contains(&key.as_str())),
                "TaskStatus projection includes a non-cleanup worktree field"
            );
            if !fields.is_empty() {
                ensure!(
                    matches!(
                        task.status,
                        TaskStatus::Completed
                            | TaskStatus::Failed
                            | TaskStatus::Cancelled
                            | TaskStatus::Interrupted
                    ),
                    "active Task cannot expose terminal cleanup evidence"
                );
                ensure!(
                    task.detail
                        .as_ref()
                        .and_then(|detail| detail.get("worktree"))
                        .is_some_and(Value::is_object),
                    "TaskStatus cleanup lacks the original artifact"
                );
            }
        }
        if let TaskDelegationObservation::Observed {
            latest: Some(latest),
        } = &self.delegation
        {
            let child = ChildSupervisionProjection::from_task_record(task)
                .context("TaskStatus delegation lacks its original child association")?;
            ensure!(
                latest.child_agent_id == child.child_agent_id,
                "TaskStatus delegation differs from its selected child"
            );
        }
        Ok(())
    }

    /// The caller already holds/accounted its selected Task material.
    pub(crate) fn overlay(&self, record: &QualifiedTaskFact) -> Result<TaskRecord> {
        self.validate(record)?;
        let TaskWorktreeObservation::Observed { fields } = &self.worktree else {
            return Err(TaskReadError::IncompleteStatusProjection.into());
        };
        let CanonicalTaskFact::Task(task) = &record.fact else {
            unreachable!()
        };
        let mut observed = task.clone();
        if !fields.is_empty() {
            let worktree = observed
                .detail
                .as_mut()
                .and_then(|detail| detail.get_mut("worktree"))
                .and_then(Value::as_object_mut)
                .context("original worktree disappeared")?;
            for (name, value) in fields {
                worktree.insert(name.clone(), value.clone());
            }
        }
        Ok(observed)
    }

    pub(crate) fn child_supervision(
        &self,
        record: &QualifiedTaskFact,
    ) -> Result<Option<ChildSupervisionProjection>> {
        let task = self.overlay(record)?;
        let Some(mut child) = ChildSupervisionProjection::from_task_record(&task) else {
            return Ok(None);
        };
        // The original delegation lookup was optional. Unavailable remains
        // explicit metadata, without fabricating an observed absent relation.
        if let TaskDelegationObservation::Observed {
            latest: Some(latest),
        } = &self.delegation
        {
            child.parent_work_item_id = Some(latest.parent_work_item_id.clone());
            child.child_work_item_id = Some(latest.child_work_item_id.clone());
            child.delegation_id = Some(latest.delegation_id.clone());
        }
        Ok(Some(child))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct TaskStatusProjectionCoverage {
    pub heads: BTreeMap<String, TaskStatusProjectionObservation>,
}
impl TaskStatusProjectionCoverage {
    pub(super) fn validate(
        &self,
        scope: &InputEvidenceScope,
        records: &BTreeMap<TaskKey, Arc<QualifiedTaskFact>>,
    ) -> Result<()> {
        for (id, head) in &self.heads {
            let record = records
                .get(&TaskKey::new(TaskFamily::Task, id))
                .ok_or_else(|| {
                    TaskReadError::NeedsPreparation(TaskKey::new(TaskFamily::Task, id))
                })?;
            ensure!(
                head.task.scope == *scope,
                "TaskStatus projection crossed scope"
            );
            head.validate(record)?;
        }
        Ok(())
    }
}

impl CapturedTasks {
    pub(crate) fn task_status_projection(
        &self,
        task_id: &str,
    ) -> Result<&TaskStatusProjectionObservation> {
        let key = TaskKey::new(TaskFamily::Task, task_id);
        let record = self
            .lookup(&key)?
            .ok_or_else(|| TaskReadError::NeedsPreparation(key))?;
        let head = self
            .coverage
            .status
            .heads
            .get(task_id)
            .ok_or(TaskReadError::IncompleteStatusProjection)?;
        head.validate(record)?;
        Ok(head)
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "resident_task_status/tests.rs"]
mod tests;
