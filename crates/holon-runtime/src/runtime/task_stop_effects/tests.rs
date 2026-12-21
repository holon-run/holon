use super::*;
use crate::{
    config::StateMemoryLimits,
    runtime::{
        command_task::CommandTaskHandle,
        control_cancellation::ControlCancellationRegistry,
        resident_input_evidence::InputEvidenceScope,
        resident_task::{TaskFactLocator, TaskFamily, TaskKey},
    },
    runtime_db::{input_mutation_receipts::canonical_command_digest, task_stop::TaskStopProgress},
    types::TaskStatus,
};
use tokio::sync::{mpsc, oneshot};

fn task() -> TaskRecord {
    let at = "2026-10-01T00:00:00.123Z".parse().unwrap();
    TaskRecord {
        id: "same-task-id".into(),
        agent_id: "stop-owner".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: at,
        updated_at: at,
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: Some(serde_json::json!({"cancel_requested":false})),
        recovery: None,
    }
}
fn handle(
    task: &TaskRecord,
) -> (
    ManagedTaskHandle,
    oneshot::Receiver<()>,
    oneshot::Receiver<()>,
) {
    let (cancel, cancel_rx) = oneshot::channel();
    let (force, force_rx) = oneshot::channel();
    let cancel = SharedControlSignal::new(cancel);
    let force = SharedControlSignal::new(force);
    let lease = ControlCancellationRegistry::default().command(task, cancel.clone(), force.clone());
    let (input_tx, _) = mpsc::channel(1);
    (
        ManagedTaskHandle::Command(CommandTaskHandle {
            cancel_tx: Some(cancel),
            force_stop_tx: Some(force),
            input_tx,
            control_lease: Some(lease),
        }),
        cancel_rx,
        force_rx,
    )
}
fn intent(
    task: &TaskRecord,
    handle: &ManagedTaskHandle,
    signal: TaskStopSignal,
) -> Result<(PreparedInputMutation, PreparedTaskStop)> {
    let scope = InputEvidenceScope {
        agent_id: task.agent_id.clone(),
        identity_incarnation: 1,
    };
    let intent = PreparedTaskStop {
        task: TaskFactLocator {
            scope: scope.clone(),
            key: TaskKey::new(TaskFamily::Task, &task.id),
            revision: 1,
            content_digest: "a".repeat(64),
            projection_digest: "b".repeat(64),
        },
        kind: task.kind,
        created_at: task.created_at,
        rejoin: None,
        owner_epoch: 1,
        signal,
        lease_id: handle
            .control_lease()
            .map(|lease| lease.lease_id().to_owned()),
        child: None,
        child_unavailable: None,
        worktree: None,
        worktree_unavailable: None,
        result: None,
    };
    let prepared = PreparedInputMutation::new(
        InputMutationFamily::Task,
        "original-stop".into(),
        vec![scope],
        canonical_command_digest(&intent)?,
        task.updated_at,
    )?;
    Ok((prepared, intent))
}
// Routing tests use a local capability fixture. The separate unpublished
// test exercises the production capability factory's refusal.
fn routing_fixture(
    plan: Arc<PreparedTaskStopEffects>,
    task: &TaskRecord,
) -> Result<PublishedTaskStopEffects> {
    let mut ack = task.clone();
    ack.status = TaskStatus::Cancelling;
    ack.detail.as_mut().unwrap()["cancel_requested"] = serde_json::json!(true);
    if plan.intent.signal == TaskStopSignal::Force {
        ack.detail.as_mut().unwrap()["force_stop_requested"] = serde_json::json!(true);
    }
    let record = Arc::new(TaskStopRecord {
        effect_seq: 1,
        prepared: plan.prepared.clone(),
        intent: plan.intent.clone(),
        intent_digest: canonical_command_digest(&plan.intent)?,
        generation_digest: plan.intent.generation_digest()?,
        ack_task_digest: canonical_command_digest(&ack)?,
        ack_task: ack,
        revision: 1,
        progress: TaskStopProgress::initial(&plan.intent),
        result_nonce: None,
        updated_at: task.updated_at,
    });
    Ok(PublishedTaskStopEffects { plan, record })
}
#[tokio::test]
async fn retaining_unknown_stop_does_not_signal_and_unpublished_dto_cannot_confirm() -> Result<()> {
    let task = task();
    let (handle, mut cancel, mut force) = handle(&task);
    let (prepared, intent) = intent(&task, &handle, TaskStopSignal::Cancel)?;
    let plan = PreparedTaskStopEffects::freeze(&prepared, &intent, &task, Some(&handle))?;
    let registry = TaskStopEffectRegistry::default();
    registry.retain_before_sql(plan.clone())?;
    let fixture = routing_fixture(plan.clone(), &task)?;
    let owner = MutationOwner::standalone(&task.agent_id, 1);
    assert!(registry
        .confirm_published(&owner, fixture.record())
        .is_err());
    assert!(matches!(
        cancel.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    assert!(matches!(
        force.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    registry.release_original_absence(&plan)?;
    drop(fixture);
    drop(plan);
    Ok(())
}
#[tokio::test]
async fn cancel_retry_never_escalates_and_force_uses_only_its_original_sender() -> Result<()> {
    for selected in [TaskStopSignal::Cancel, TaskStopSignal::Force] {
        let task = task();
        let (original, mut cancel, mut force) = handle(&task);
        let (_successor, mut successor_cancel, mut successor_force) = handle(&task);
        let (prepared, intent) = intent(&task, &original, selected)?;
        let plan = PreparedTaskStopEffects::freeze(&prepared, &intent, &task, Some(&original))?;
        let published = routing_fixture(plan, &task)?;
        published.signal_original();
        published.signal_original();
        match selected {
            TaskStopSignal::Cancel => {
                assert_eq!(cancel.try_recv(), Ok(()));
                assert!(matches!(
                    force.try_recv(),
                    Err(oneshot::error::TryRecvError::Empty)
                ));
            }
            TaskStopSignal::Force => {
                assert_eq!(force.try_recv(), Ok(()));
                assert!(matches!(
                    cancel.try_recv(),
                    Err(oneshot::error::TryRecvError::Empty)
                ));
            }
            _ => unreachable!(),
        }
        assert!(matches!(
            successor_cancel.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert!(matches!(
            successor_force.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
    }
    Ok(())
}
#[tokio::test]
async fn same_id_successor_lease_cannot_replace_the_frozen_original_plan() -> Result<()> {
    let task = task();
    let (original, _, _) = handle(&task);
    let (successor, _, _) = handle(&task);
    let (prepared, intent) = intent(&task, &original, TaskStopSignal::Cancel)?;
    assert!(PreparedTaskStopEffects::freeze(&prepared, &intent, &task, Some(&successor)).is_err());
    let first = PreparedTaskStopEffects::freeze(&prepared, &intent, &task, Some(&original))?;
    let replacement = PreparedTaskStopEffects::freeze(&prepared, &intent, &task, Some(&original))?;
    let registry = TaskStopEffectRegistry::default();
    registry.retain_before_sql(first.clone())?;
    assert!(registry.retain_before_sql(replacement).is_err());
    assert!(registry.release_finished(&first).is_err());
    registry.release_original_absence(&first)?;
    drop(first);
    Ok(())
}
