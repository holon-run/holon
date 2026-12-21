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
