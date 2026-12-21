use super::*;
use crate::{
    config::StateMemoryLimits,
    runtime::{
        command_task::CommandTaskHandle,
        control_cancellation::{ControlCancellationRegistry, SharedControlSignal},
        resident_input_evidence::InputEvidenceScope,
        resident_task::{TaskFactLocator, TaskFamily, TaskKey},
    },
};
use tokio::sync::{mpsc, oneshot};

fn fact(kind: TaskKind) -> QualifiedTaskFact {
    let at = "2026-10-01T00:00:00.123456789Z".parse().unwrap();
    QualifiedTaskFact {
        locator: TaskFactLocator {
            scope: InputEvidenceScope {
                agent_id: "stop-planner".into(),
                identity_incarnation: 1,
            },
            key: TaskKey::new(TaskFamily::Task, "original-task"),
            revision: 1,
            content_digest: "a".repeat(64),
            projection_digest: "b".repeat(64),
        },
        fact: CanonicalTaskFact::Task(TaskRecord {
            id: "original-task".into(),
            agent_id: "stop-planner".into(),
            kind,
            status: TaskStatus::Running,
            created_at: at,
            updated_at: at,
            parent_message_id: Some("original-parent-message".into()),
            work_item_id: None,
            summary: Some("original task".into()),
            detail: Some(serde_json::json!({"cancel_requested":false})),
            recovery: None,
        }),
        resident_bytes: 1024,
    }
}
#[tokio::test]
async fn new_force_comes_from_canonical_cancel_request_without_sending_either_signal() -> Result<()>
{
    let mut original = fact(TaskKind::CommandTask);
    let CanonicalTaskFact::Task(task) = &original.fact else {
        unreachable!()
    };
    let (cancel_tx, mut cancel_rx) = oneshot::channel();
    let (force_tx, mut force_rx) = oneshot::channel();
    let cancel_tx = SharedControlSignal::new(cancel_tx);
    let force_tx = SharedControlSignal::new(force_tx);
    let lease =
        ControlCancellationRegistry::default().command(task, cancel_tx.clone(), force_tx.clone());
    let (input_tx, _) = mpsc::channel(1);
    let handle = ManagedTaskHandle::Command(CommandTaskHandle {
        cancel_tx: Some(cancel_tx),
        force_stop_tx: Some(force_tx),
        input_tx,
        control_lease: Some(lease),
    });
    let at = task.updated_at;
    let first = FrozenTaskStopIntent::prepare(&original, Some(&handle), 1, None, at)?;
    assert_eq!(first.intent.signal, TaskStopSignal::Cancel);
    assert_eq!(first.task.status, TaskStatus::Cancelling);
    assert!(first.intent.result.is_none());
    let first_intent = first.intent.clone();
    if let CanonicalTaskFact::Task(task) = &mut original.fact {
        task.detail.as_mut().unwrap()["cancel_requested"] = serde_json::json!(true);
    }
    let force = FrozenTaskStopIntent::prepare(&original, Some(&handle), 1, None, at)?;
    assert_eq!(force.intent.signal, TaskStopSignal::Force);
    assert_eq!(
        first.intent, first_intent,
        "later API planning cannot alter original Cancel"
    );
    assert!(matches!(
        cancel_rx.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    assert!(matches!(
        force_rx.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    drop(first);
    drop(force);
    Ok(())
}
#[test]
fn absent_monitor_keeps_frozen_result_and_missing_artifact_responsibilities() -> Result<()> {
    let mut original = fact(TaskKind::WorktreeSubagentTask);
    let CanonicalTaskFact::Task(task) = &mut original.fact else {
        unreachable!()
    };
    task.detail.as_mut().unwrap()["child_agent_id"] = serde_json::json!("original-child");
    let at = task.updated_at;
    let frozen = FrozenTaskStopIntent::prepare(&original, None, 1, None, at)?;
    assert_eq!(frozen.intent.signal, TaskStopSignal::NoHandle);
    assert_eq!(frozen.task.status, TaskStatus::Cancelled);
    assert!(frozen.intent.child.is_none() && frozen.intent.child_unavailable.is_some());
    assert!(frozen.intent.worktree.is_none() && frozen.intent.worktree_unavailable.is_some());
    let result = frozen
        .intent
        .result
        .as_ref()
        .context("NoHandle must not discard Result obligation")?;
    assert_eq!(result.message.created_at, at);
    assert_eq!(result.message.task_id.as_deref(), Some("original-task"));
    assert_eq!(
        result.message.metadata.as_ref().unwrap()["task_status"],
        "cancelled"
    );
    assert!(!result.phase_nonce.is_empty() && !result.message.id.is_empty());
    drop(frozen);
    Ok(())
}
#[test]
fn frozen_result_preserves_original_work_binding_for_pending_rejoin() -> Result<()> {
    for work in [None, Some("original-work")] {
        let mut original = fact(TaskKind::AgentMessageWait);
        let CanonicalTaskFact::Task(task) = &mut original.fact else {
            unreachable!()
        };
        task.work_item_id = work.map(str::to_owned);
        let detail = task.detail.as_mut().unwrap().as_object_mut().unwrap();
        detail.insert("rejoin_obligation_id".into(), serde_json::json!(&task.id));
        detail.insert("rejoin_generation".into(), serde_json::json!(7));
        detail.insert(
            "parent_turn_id".into(),
            serde_json::json!("original-parent-turn"),
        );
        // Legacy detail is retained; the canonical Result contract uses the raw field.
        detail.insert(
            "work_item_id".into(),
            serde_json::json!("legacy-detail-work"),
        );
        let at = task.updated_at;
        let frozen = FrozenTaskStopIntent::prepare(&original, None, 1, None, at)?;
        let result = frozen
            .intent
            .result
            .as_ref()
            .context("missing frozen Result")?;
        let pending =
            crate::runtime_db::task_result_settlement::TaskResultSettlementRecord::pending(
                &frozen.task,
                &result.message,
                at,
            )?
            .context("original Work binding must produce pending Result")?;
        assert_eq!(result.message.work_item_id.as_deref(), work);
        assert_eq!(pending.work_item_id.as_deref(), work);
        assert_eq!(pending.rejoin_generation, 7);
        assert_eq!(
            pending.source.parent_turn_id(),
            Some("original-parent-turn")
        );
        assert_eq!(pending.message_id, result.message.id);
        assert_eq!(pending.task_id, frozen.task.id);
        drop(frozen);
    }
    Ok(())
}
#[test]
fn command_without_handle_preserves_force_request_without_fabricating_a_signal() -> Result<()> {
    let original = fact(TaskKind::CommandTask);
    let frozen =
        FrozenTaskStopIntent::prepare(&original, None, 1, None, "2026-10-01T00:00:00Z".parse()?)?;
    assert_eq!(frozen.intent.signal, TaskStopSignal::NoHandle);
    assert!(frozen.intent.lease_id.is_none());
    assert_eq!(frozen.task.status, TaskStatus::Cancelled);
    assert_eq!(
        frozen.task.detail.as_ref().unwrap()["force_stop_requested"],
        true
    );
    assert!(frozen.intent.result.is_none());
    Ok(())
}

#[test]
fn large_frozen_task_material_is_observed_until_last_plan_drop() -> Result<()> {
    let mut original = fact(TaskKind::AgentMessageWait);
    let CanonicalTaskFact::Task(task) = &mut original.fact else {
        unreachable!()
    };
    task.summary = Some("large task".repeat(1024 * 1024));
    let at = task.updated_at;
    let plan = FrozenTaskStopIntent::prepare(&original, None, 1, None, at)?;
    drop(plan);
    Ok(())
}
