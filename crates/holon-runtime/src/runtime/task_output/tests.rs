use super::*;
use crate::runtime::tests::support::LifecycleHarness;
fn task(id: &str) -> TaskRecord {
    TaskRecord {
        id: id.into(),
        agent_id: "default".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Queued,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: None,
        recovery: None,
    }
}
#[tokio::test]
async fn exact_output_source_and_status_repeat_from_one_root_with_all_body_tables_forbidden(
) -> Result<()> {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let task = task("pure-output-source");
    let role = runtime.register_task_query(TaskQuerySpec {
        output_task_ids: &[task.id.as_str()],
        ..Default::default()
    })?;
    let mut source = MessageEnvelope::new(
        "default",
        MessageKind::TaskStatus,
        MessageOrigin::Task {
            task_id: task.id.clone(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "original exact source body".into(),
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
    {
        let mut owner = runtime.begin_mutation().await?;
        owner.prepare_task_output_inputs(&role, &task.id).await?;
    }
    let read = runtime.capture_task_output_query(&role, &task.id, true)?;
    assert_eq!(read.status()?, TaskStatus::Completed);
    assert_eq!(
        render_task_message_body(&read.source()?.unwrap().body),
        "original exact source body"
    );
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch(
            "ALTER TABLE tasks RENAME TO output_task_body_forbidden;
        ALTER TABLE messages RENAME TO output_message_body_forbidden;
        ALTER TABLE agent_states RENAME TO output_state_body_forbidden;
        ALTER TABLE agent_identities RENAME TO output_identity_body_forbidden;",
        )?;
        Ok(())
    })?;
    let repeated = runtime.capture_task_output_query(&role, &task.id, true)?;
    assert_eq!(repeated.source()?.unwrap(), read.source()?.unwrap());
    assert_eq!(repeated.status()?, TaskStatus::Completed);
    drop(repeated);
    let mut drift = runtime.capture_task_output_query(&role, &task.id, true)?;
    Arc::get_mut(&mut drift.tasks)
        .expect("single owning test capture")
        .coverage
        .output
        .heads
        .get_mut(&task.id)
        .unwrap()
        .source
        .as_mut()
        .unwrap()
        .message
        .content_digest = "a".repeat(64);
    assert!(drift
        .source()
        .unwrap_err()
        .to_string()
        .contains("accepted Source version differs"));
    let metadata = runtime.capture_task_output_query(&role, &task.id, false)?;
    assert!(matches!(
        metadata
            .source()
            .unwrap_err()
            .downcast_ref::<InputEvidenceReadError>(),
        Some(InputEvidenceReadError::NeedsPreparation(_))
    ));
    Ok(())
}
#[tokio::test]
async fn completed_message_wait_dereferences_original_non_task_reply_from_selected_inputs(
) -> Result<()> {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let reply = runtime
        .enqueue(
            MessageEnvelope::new(
                "default",
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: Some("control".into()),
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Next,
                MessageBody::Text {
                    text: "original reply evidence only once".into(),
                },
            )
            .with_admission(
                MessageDeliverySurface::HttpControlPrompt,
                AdmissionContext::ControlAuthenticated,
            ),
        )
        .await?;
    let mut task = task("completed-original-reply");
    task.kind = TaskKind::AgentMessageWait;
    task.status = TaskStatus::Completed;
    task.detail = Some(serde_json::json!({"message_id":reply.id}));
    let role = runtime.register_task_query(TaskQuerySpec {
        output_task_ids: &[task.id.as_str()],
        ..Default::default()
    })?;
    runtime
        .persist_task_transition(&task, "task_completed")
        .await?;
    let original_count = runtime.storage().read_all_messages()?.len();
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch(
            "ALTER TABLE tasks RENAME TO reply_output_task_forbidden;
        ALTER TABLE messages RENAME TO reply_output_message_forbidden;",
        )?;
        Ok(())
    })?;
    let read = runtime.capture_task_output_query(&role, &task.id, true)?;
    assert!(read.source()?.is_none());
    assert_eq!(
        render_task_message_body(&read.message(&reply.id)?.body),
        "original reply evidence only once"
    );
    assert_eq!(
        runtime.runtime_db().transaction(|tx| Ok(tx.query_row(
            "SELECT COUNT(*) FROM reply_output_message_forbidden",
            [],
            |row| row.get::<_, usize>(0)
        )?))?,
        original_count
    );
    Ok(())
}
#[tokio::test]
async fn explicit_file_output_reads_bounded_tail_for_large_files() -> Result<()> {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let task = task("file-budget-output");
    runtime
        .persist_task_transition(&task, "task_queued")
        .await?;
    let role = runtime.register_task_query(TaskQuerySpec {
        output_task_ids: &[task.id.as_str()],
        ..Default::default()
    })?;
    let read = runtime.capture_task_output_query(&role, &task.id, false)?;
    let home = tempfile::tempdir()?;
    let path = home.path().join("large-output");
    let file = std::fs::File::create(&path)?;
    let limits = runtime.inner.input_evidence_budget.limits();
    file.set_len(limits.history_per_agent_bytes + limits.pending_per_agent_bytes + 1)?;
    drop(file);
    runtime.await_initial_resources().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await?;
    let (output, _) = runtime
        .read_command_task_output(read.task(), Some(path.to_str().unwrap()))
        .await?;
    assert!(!output.is_empty());
    Ok(())
}
#[tokio::test]
async fn actual_output_result_carrier_keeps_material_until_http_serialization() -> Result<()> {
    use axum::response::IntoResponse;
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let home = tempfile::tempdir()?;
    let path = home.path().join("actual-wire-output.txt");
    let file_text = "accepted file output\n".repeat(256);
    std::fs::write(&path, &file_text)?;
    let mut task = task("actual-output-wire-carrier");
    task.detail = Some(serde_json::json!({"output_path":path.to_str().unwrap()}));
    let mut source = MessageEnvelope::new(
        "default",
        MessageKind::TaskStatus,
        MessageOrigin::Task {
            task_id: task.id.clone(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "accepted source output".repeat(128),
        },
    )
    .with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    source.task_id = Some(task.id.clone());
    source.metadata = Some(serde_json::json!({
        "task_id":task.id,"task_kind":"command_task","task_status":"completed",
    }));
    runtime
        .persist_task_transition_with_message(&task, "task_queued", &source)
        .await?;
    let warmed = runtime
        .managed_tasks()
        .task_output_read(&task.id, false, 0)
        .await?;
    drop(warmed);
    runtime.await_initial_resources().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await?;
    let read = runtime
        .managed_tasks()
        .task_output_read(&task.id, false, 0)
        .await?;
    assert_eq!(read.result.task.status, TaskStatus::Completed);
    assert_eq!(read.result.task.output_preview, file_text);
    let selected = Arc::downgrade(&read._selected.tasks);
    let expected_wire = serde_json::to_value(&read.result)?;
    let http_wire = axum::Json(&read.result).into_response();
    assert_eq!(http_wire.status(), axum::http::StatusCode::OK);
    let http_body = axum::body::to_bytes(http_wire.into_body(), usize::MAX).await?;
    let http_wire: serde_json::Value = serde_json::from_slice(&http_body)?;
    assert_eq!(http_wire, expected_wire);
    assert_eq!(http_wire["task"]["output_preview"], file_text);
    drop(read);
    assert!(selected.upgrade().is_none());
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch(
            "ALTER TABLE tasks RENAME TO wire_task_body_forbidden;
            ALTER TABLE messages RENAME TO wire_message_body_forbidden;
            ALTER TABLE agent_states RENAME TO wire_state_body_forbidden;
            ALTER TABLE agent_identities RENAME TO wire_identity_body_forbidden;",
        )?;
        Ok(())
    })?;
    let actual_read = runtime
        .managed_tasks()
        .task_output_read(&task.id, false, 0)
        .await?;
    let actual_http = axum::Json(&actual_read.result).into_response();
    let actual_body = axum::body::to_bytes(actual_http.into_body(), usize::MAX).await?;
    let actual_wire: serde_json::Value = serde_json::from_slice(&actual_body)?;
    assert_eq!(actual_wire, expected_wire);
    assert_eq!(actual_wire["task"]["output_preview"], file_text);
    drop(actual_read);
    drop((expected_wire, http_wire, actual_wire));
    Ok(())
}
