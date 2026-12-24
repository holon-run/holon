use super::*;
use crate::{runtime::tests::support::LifecycleHarness, types::*};
fn task(id: &str) -> TaskRecord {
    TaskRecord {
        id: id.into(),
        agent_id: "default".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Queued,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: None,
        recovery: None,
    }
}
#[tokio::test]
async fn run_once_birth_sessions_and_status_are_pure_after_task_identity_state_tables_are_forbidden(
) -> Result<()> {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let (_, first) = runtime.begin_task_birth_session().await?;
    assert!(runtime
        .capture_run_once(&first)?
        .task_ids()?
        .next()
        .is_none());
    let mut existing = task("first-session-task");
    runtime
        .persist_task_transition(&existing, "task_queued")
        .await?;
    let (_, later) = runtime.begin_task_birth_session().await?;
    existing.status = TaskStatus::Running;
    existing.updated_at = chrono::Utc::now();
    runtime
        .persist_task_transition(&existing, "task_running")
        .await?;
    runtime
        .persist_task_transition(&task("later-session-task"), "task_queued")
        .await?;
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch(
            "ALTER TABLE tasks RENAME TO tasks_run_once_forbidden;
                ALTER TABLE task_result_settlements RENAME TO results_run_once_forbidden;
                ALTER TABLE agent_states RENAME TO states_run_once_forbidden;
                ALTER TABLE agent_identities RENAME TO identities_run_once_forbidden;",
        )?;
        Ok(())
    })?;
    let first_hold = runtime.capture_run_once(&first)?;
    let first_ids = first_hold
        .task_ids()?
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let later_hold = runtime.capture_run_once(&later)?;
    let later_ids = later_hold
        .task_ids()?
        .map(str::to_owned)
        .collect::<Vec<_>>();
    assert_eq!(first_ids, vec!["first-session-task", "later-session-task"]);
    assert_eq!(later_ids, vec!["later-session-task"]);
    assert_eq!(
        super::super::task_reads::task_record(&first_hold.tasks, "later-session-task")?
            .unwrap()
            .status,
        TaskStatus::Queued
    );
    assert!(matches!(
        first_hold
            .task_output_status("later-session-task")
            .unwrap_err()
            .downcast_ref::<crate::runtime::resident_task::TaskReadError>(),
        Some(crate::runtime::resident_task::TaskReadError::IncompleteOutput)
    ));
    let (_, empty) = runtime.begin_task_birth_session().await?;
    assert!(runtime
        .capture_run_once(&empty)?
        .task_ids()?
        .next()
        .is_none());
    let (records, _, records_hold) = runtime.run_once_records(runtime.capture_run_once(&first)?)?;
    assert_eq!(records.len(), 2);
    drop((
        records,
        records_hold,
        first_ids,
        first_hold,
        later_ids,
        later_hold,
        empty,
    ));
    Ok(())
}
#[tokio::test]
async fn birth_session_cannot_capture_a_different_runtime_with_the_same_scoped_identity(
) -> Result<()> {
    let first = LifecycleHarness::new();
    let other = LifecycleHarness::new();
    let (_, session) = first.runtime().begin_task_birth_session().await?;
    let error = other.runtime().capture_run_once(&session).unwrap_err();
    assert!(error.to_string().contains("another runtime scope or owner"));
    Ok(())
}
#[tokio::test]
async fn output_readiness_uses_received_status_metadata_without_message_body_sql() -> Result<()> {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let (_, session) = runtime.begin_task_birth_session().await?;
    let task = task("received-readiness-task");
    let mut source = MessageEnvelope::new(
        "default",
        MessageKind::TaskStatus,
        MessageOrigin::Task {
            task_id: task.id.clone(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "large output is not a status read".repeat(4096),
        },
    )
    .with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    source.task_id = Some(task.id.clone());
    source.metadata = Some(
        serde_json::json!({"task_id":task.id,"task_kind":"command_task","task_status":"completed"}),
    );
    runtime
        .persist_task_transition_with_message(&task, "task_queued", &source)
        .await?;
    let statuses = runtime.capture_run_once_statuses(&session)?;
    runtime.runtime_db().transaction(|tx| {tx.execute_batch("ALTER TABLE messages RENAME TO messages_status_body_forbidden;ALTER TABLE tasks RENAME TO tasks_status_body_forbidden;")?;Ok(())})?;
    assert_eq!(
        statuses.task_output_status(&task.id)?,
        TaskStatus::Completed
    );
    Ok(())
}
#[tokio::test]
async fn completed_reply_owner_uses_complete_relation_original_order_and_one_pure_root(
) -> Result<()> {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let first = runtime
        .create_work_item("first reply owner".into(), None, None, vec![])
        .await?;
    let second = runtime
        .create_work_item("second reply owner".into(), None, None, vec![])
        .await?;
    let ended = runtime
        .create_work_item("ended reply owner".into(), None, None, vec![])
        .await?;
    runtime
        .complete_work_item(ended.id.clone(), Vec::new())
        .await?;
    let role = runtime.register_task_query(TaskQuerySpec {
        reply_message_ids: &["reply-evidence", "empty-reply"],
        ..Default::default()
    })?;
    let base: chrono::DateTime<chrono::Utc> = "2026-10-01T00:00:00.123Z".parse()?;
    for index in 0..132 {
        let mut row = task(&format!("z-reply-{index:03}"));
        row.kind = TaskKind::AgentMessageWait;
        row.status = TaskStatus::Completed;
        row.created_at = base + chrono::Duration::nanoseconds(100);
        row.updated_at = row.created_at;
        row.work_item_id = Some(first.id.clone());
        row.detail = Some(serde_json::json!({"message_id":"reply-evidence"}));
        if index == 0 {
            row.id = "a-first".into();
            row.created_at = base + chrono::Duration::nanoseconds(900);
            row.work_item_id = Some(second.id.clone());
        } else if index == 1 {
            row.created_at = base - chrono::Duration::seconds(2);
            row.work_item_id = None;
            row.detail =
                Some(serde_json::json!({"message_id":"reply-evidence","work_item_id":first.id}));
        } else if index == 2 {
            row.created_at = base - chrono::Duration::seconds(1);
            row.work_item_id = Some("absent-open-owner".into());
        } else if index == 3 {
            row.created_at = base - chrono::Duration::seconds(3);
            row.work_item_id = Some(ended.id.clone());
        }
        runtime
            .persist_task_transition(&row, "task_completed")
            .await?;
    }
    let expected = runtime
        .runtime_db()
        .tasks()
        .message_waits_for_reply("default", "reply-evidence")?
        .into_iter()
        .filter_map(|task| task.work_item_id)
        .find(|id| id == &first.id || id == &second.id);
    assert_eq!(expected.as_deref(), Some(second.id.as_str()));
    let mut owner = runtime.begin_mutation().await?;
    owner.prepare_owner_task_query(&role).await?;
    let request = owner.reply_work_owner_request(&role, "reply-evidence")?;
    owner.prepare_owner_work_request(&request).await?;
    let actual = owner.capture_reply_work_owner(&role, "reply-evidence")?;
    assert_eq!(actual, expected);
    assert!(owner
        .capture_reply_work_owner(&role, "empty-reply")?
        .is_none());
    assert!(owner
        .capture_reply_work_owner(&role, "unobserved-reply")
        .is_err());
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch(
            "ALTER TABLE tasks RENAME TO reply_tasks_forbidden;
                ALTER TABLE work_items RENAME TO reply_work_forbidden;
                ALTER TABLE agent_states RENAME TO reply_state_forbidden;
                ALTER TABLE agent_identities RENAME TO reply_identity_forbidden;",
        )?;
        Ok(())
    })?;
    assert_eq!(
        owner.capture_reply_work_owner(&role, "reply-evidence")?,
        expected
    );
    Ok(())
}
