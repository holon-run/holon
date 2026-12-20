use super::*;
use crate::runtime::{
    http_test_support::host_backed_test_runtime,
    resident_task::{TaskFamily, TaskKey},
};
use crate::runtime_db::task_snapshot::TaskSnapshotError;
use anyhow::Context;

#[tokio::test]
async fn loaded_foreign_status_named_acquisition_preserves_http_not_found() -> Result<()> {
    let (_home, host, runtime) = host_backed_test_runtime().await;
    let _run_loop = runtime.pause_run_loop_for_monitor_test().await;
    let at = Utc::now();
    let task = crate::types::TaskRecord {
        id: "foreign-http-status".into(),
        agent_id: "another-agent".into(),
        kind: crate::types::TaskKind::CommandTask,
        status: crate::types::TaskStatus::Completed,
        created_at: at,
        updated_at: at,
        parent_message_id: None,
        work_item_id: None,
        summary: Some("foreign history".into()),
        detail: None,
        recovery: None,
    };
    crate::runtime_db::repositories::upsert_task_for_fixture(host.runtime_db(), &task)?;
    let error = runtime
        .task_status_read(&task.id)
        .await
        .err()
        .context("foreign task was exposed")?;
    assert!(
        matches!(error.downcast_ref::<TaskSnapshotError>(), Some(TaskSnapshotError::ForeignRecord(key)) if key.family == TaskFamily::Task && key.id == task.id),
        "{error:#}"
    );
    let (status, body) = task_query_error(error, &task.id);
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body.0["code"], "task_not_found");
    assert_eq!(
        runtime.runtime_db().transaction(|tx| Ok(tx.query_row(
            "SELECT task_publication_revision FROM tasks WHERE task_id=?1",
            [&task.id],
            |row| row.get::<_, Option<i64>>(0)
        )?))?,
        None
    );
    Ok(())
}

#[test]
fn task_query_error_preserves_non_foreign_and_non_target_failures() {
    let key = TaskKey::new(TaskFamily::Task, "requested-task");
    for error in [
        TaskSnapshotError::NeedsPreparation(key.clone()),
        TaskSnapshotError::CanonicalChanged(key.clone()),
        TaskSnapshotError::ResourceExhausted("actual budget"),
        TaskSnapshotError::ForeignRecord(TaskKey::new(TaskFamily::Task, "different-task")),
        TaskSnapshotError::ForeignRecord(TaskKey::new(
            TaskFamily::ResultSettlement,
            "requested-task",
        )),
    ] {
        let (status, body) = task_query_error(error.into(), "requested-task");
        assert_ne!(status, StatusCode::NOT_FOUND);
        assert_ne!(body.0["code"], "task_not_found");
    }
}
