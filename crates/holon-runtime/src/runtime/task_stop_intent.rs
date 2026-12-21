//! Pure operator Stop planning. SQL ACK and physical actions remain separate.
use anyhow::{ensure, Context, Result};
use chrono::{DateTime, Utc};

use super::{
    command_task::ManagedTaskHandle,
    resident_task::{CanonicalTaskFact, QualifiedTaskFact},
};
use crate::{
    runtime_db::task_stop::{
        PreparedTaskStop, TaskStopChildTarget, TaskStopResultPlan, TaskStopSignal,
        TaskStopWorktreeTarget,
    },
    runtime_error::{RuntimeError, RuntimeErrorDomain},
    types::{
        AdmissionContext, AuthorityClass, MessageBody, MessageDeliverySurface, MessageEnvelope,
        MessageKind, MessageOrigin, Priority, TaskKind, TaskRecord, TaskStatus,
    },
};

pub(super) struct FrozenTaskStopIntent {
    pub(super) task: TaskRecord,
    pub(super) intent: PreparedTaskStop,
}
impl FrozenTaskStopIntent {
    /// The caller holds the original mutation reservation through handle lookup.
    /// A late handle registration uses that same owner and must see this ACK.
    pub(super) fn prepare(
        qualified: &QualifiedTaskFact,
        handle: Option<&ManagedTaskHandle>,
        owner_epoch: u64,
        child: Option<&TaskStopChildTarget>,
        at: DateTime<Utc>,
    ) -> Result<Self> {
        let CanonicalTaskFact::Task(original) = &qualified.fact else {
            anyhow::bail!("TaskStop requires the original qualified Task");
        };
        ensure!(
            qualified.locator.scope.agent_id == original.agent_id
                && qualified.locator.key.family == super::resident_task::TaskFamily::Task
                && qualified.locator.key.id == original.id
                && owner_epoch > 0,
            "TaskStop original namespace/owner differs"
        );
        let lease = handle.and_then(ManagedTaskHandle::control_lease);
        ensure!(
            super::task_generation::TaskRejoinGeneration::of(original).is_some()
                && lease
                    .as_ref()
                    .is_none_or(|lease| lease.matches_task_generation(original)),
            "TaskStop handle belongs to another original generation"
        );
        let signal = match (original.kind, handle, lease.as_ref()) {
            (_, None, None) => TaskStopSignal::NoHandle,
            (TaskKind::CommandTask, Some(ManagedTaskHandle::Command(_)), Some(_)) => {
                if original
                    .detail
                    .as_ref()
                    .and_then(|d| d.get("cancel_requested"))
                    .and_then(serde_json::Value::as_bool)
                    == Some(true)
                {
                    TaskStopSignal::Force
                } else {
                    TaskStopSignal::Cancel
                }
            }
            (kind, Some(ManagedTaskHandle::Async(_)), Some(_)) if kind != TaskKind::CommandTask => {
                TaskStopSignal::Abort
            }
            _ => {
                return Err(RuntimeError::new(
                    RuntimeErrorDomain::Task,
                    "task_handle_type_mismatch",
                    format!(
                        "task {} has an unexpected handle type or original lease",
                        original.id
                    ),
                )
                .with_safe_context("task_id", &original.id)
                .into())
            }
        };
        let status = if original.kind == TaskKind::CommandTask && signal != TaskStopSignal::NoHandle
        {
            TaskStatus::Cancelling
        } else {
            TaskStatus::Cancelled
        };
        let status_text = if status == TaskStatus::Cancelling {
            "cancelling"
        } else {
            "cancelled"
        };
        let mut task = original.clone();
        task.status = status;
        task.updated_at = at;
        task.parent_message_id = None;
        task.summary
            .get_or_insert_with(|| format!("task {status_text}"));
        let detail = task.detail.get_or_insert_with(|| serde_json::json!({}));
        let fields = detail
            .as_object_mut()
            .context("TaskStop original detail is not an object")?;
        fields.insert("task_status".into(), serde_json::json!(status_text));
        if original.kind == TaskKind::CommandTask {
            fields.insert("cancel_requested".into(), serde_json::json!(true));
            fields.insert("accepts_input".into(), serde_json::json!(false));
            fields.insert("input_target".into(), serde_json::Value::Null);
            if matches!(signal, TaskStopSignal::Force | TaskStopSignal::NoHandle) {
                fields.insert("force_stop_requested".into(), serde_json::json!(true));
            }
        }
        let needs_child = original.is_child_agent_task()
            && original
                .detail
                .as_ref()
                .and_then(|d| d.get("child_agent_id"))
                .and_then(serde_json::Value::as_str)
                .is_some();
        ensure!(
            child.is_none() || needs_child,
            "TaskStop unexpected child target"
        );
        let child_unavailable = (needs_child && child.is_none())
            .then(|| "original child identity unavailable".to_owned());
        let worktree = if original.is_worktree_child_agent_task() && child.is_some() {
            let artifact = original.detail.as_ref().and_then(|d| d.get("worktree"));
            artifact.and_then(|artifact| {
                let path = artifact.get("worktree_path")?.as_str()?;
                let branch = artifact.get("worktree_branch")?.as_str()?;
                if path.is_empty() || branch.is_empty() {
                    return None;
                }
                Some(TaskStopWorktreeTarget {
                    path: path.to_owned(),
                    branch: branch.to_owned(),
                })
            })
        } else {
            None
        };
        let worktree_unavailable = (original.is_worktree_child_agent_task() && worktree.is_none())
            .then(|| "original worktree artifact or child identity unavailable".to_owned());
        let result = if original.kind == TaskKind::CommandTask {
            None
        } else {
            let mut message = MessageEnvelope::new(
                &task.agent_id,
                MessageKind::TaskResult,
                MessageOrigin::Task {
                    task_id: task.id.clone(),
                },
                AuthorityClass::RuntimeInstruction,
                Priority::Next,
                MessageBody::Text {
                    text: "task cancelled by operator".into(),
                },
            )
            .with_admission(
                MessageDeliverySurface::TaskRejoin,
                AdmissionContext::RuntimeOwned,
            );
            message.task_id = Some(task.id.clone());
            message.work_item_id = task.work_item_id.clone();
            message.created_at = at;
            message.metadata = Some(serde_json::json!({
                "task_id":&task.id,"task_kind":task.kind,"task_status":"cancelled",
                "task_summary":&task.summary,"task_detail":&task.detail,"task_recovery":&task.recovery,
            }));
            // Freeze the same envelope that admission will consume.
            message.normalize_admission_fields();
            Some(TaskStopResultPlan {
                phase_nonce: crate::ids::audit_event_id(),
                message,
            })
        };
        let intent = PreparedTaskStop {
            task: qualified.locator.clone(),
            kind: original.kind,
            created_at: original.created_at,
            rejoin: original.rejoin_fence().ok(),
            owner_epoch,
            signal,
            lease_id: lease.as_ref().map(|lease| lease.lease_id().to_owned()),
            child: child.cloned(),
            child_unavailable,
            worktree,
            worktree_unavailable,
            result,
        };
        intent.validate_original(original)?;
        Ok(Self { task, intent })
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
