use super::*;

fn running_task(detail: serde_json::Value) -> TaskRecord {
    let now = Utc::now();
    TaskRecord {
        id: "control-task".into(),
        agent_id: "control-agent".into(),
        kind: TaskKind::ActorInvocation,
        status: TaskStatus::Running,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: Some("work-item".into()),
        summary: Some("original task".into()),
        detail: Some(detail),
        recovery: None,
    }
}

#[test]
fn stop_result_preserves_rejoin_generation_and_freezes_consistent_message_detail() {
    let task = running_task(serde_json::json!({
        "rejoin_obligation_id": "control-task", "rejoin_generation": 7,
        "parent_turn_id": "original-turn", "custom": "preserved"
    }));
    let prepared_at = task.created_at + chrono::Duration::seconds(1);
    let result = prepare_lifecycle_stop_task_result(&task, prepared_at).unwrap();
    assert_eq!(
        result.task.rejoin_fence().unwrap(),
        task.rejoin_fence().unwrap()
    );
    assert_eq!(result.task.status, TaskStatus::Interrupted);
    assert_eq!(result.task.updated_at, prepared_at);
    assert_eq!(result.message.created_at, prepared_at);
    assert_eq!(
        result.task.parent_message_id.as_deref(),
        Some(result.message.id.as_str())
    );
    assert_eq!(
        result.message.metadata.as_ref().unwrap()["task_detail"],
        result.task.detail.clone().unwrap()
    );
    assert_eq!(result.message.task_id.as_deref(), Some(task.id.as_str()));
    assert_eq!(result.task.detail.as_ref().unwrap()["custom"], "preserved");
    assert_eq!(task.status, TaskStatus::Running);
}

#[test]
fn missing_creation_source_is_not_repaired_from_stop_result_turn() {
    let task = running_task(serde_json::json!({
        "rejoin_obligation_id": "control-task", "rejoin_generation": 1
    }));
    let result = prepare_lifecycle_stop_task_result(&task, task.created_at).unwrap();
    assert!(result
        .task
        .detail
        .as_ref()
        .unwrap()
        .get(PARENT_TURN_ID_DETAIL)
        .is_none());
    assert_eq!(
        result.message.metadata.as_ref().unwrap()["task_detail"],
        result.task.detail.clone().unwrap()
    );
    assert!(result.task.rejoin_fence().is_err());
    assert_eq!(unbound_task_rejoin_generation(&result.task), Some(1));
}

#[test]
fn command_creation_source_survives_stop_restart_cancel_and_message_projection() {
    let mut task = running_task(serde_json::json!({
        "rejoin_obligation_id": "control-task", "rejoin_generation": 7,
        "command_creation_id": "control-task", "custom": "preserved"
    }));
    task.kind = TaskKind::CommandTask;
    let source = task.rejoin_fence().unwrap();
    assert!(unbound_task_rejoin_generation(&task).is_none());
    let stopped = prepare_lifecycle_stop_task_result(&task, task.updated_at).unwrap();
    assert_eq!(stopped.task.rejoin_fence().unwrap(), source);
    assert_eq!(
        stopped.message.metadata.as_ref().unwrap()["task_detail"],
        stopped.task.detail.clone().unwrap()
    );
    for reason in ["runtime_restarted", "agent_stopped"] {
        let message = interrupted_task_result_message(&task, reason);
        let interrupted = task_with_original_interrupted_result(&task, &message);
        assert_eq!(interrupted.rejoin_fence().unwrap(), source);
        assert_eq!(
            message.metadata.as_ref().unwrap()["task_detail"],
            interrupted.detail.clone().unwrap()
        );
        let projected = task_from_message(&message, &task.agent_id).unwrap();
        assert_eq!(projected.rejoin_fence().unwrap(), source);
        for status in [TaskStatus::Cancelled, TaskStatus::Interrupted] {
            let terminal = task_with_result_message(
                &task,
                status,
                Some(serde_json::json!({
                    "parent_turn_id": "foreign-turn", "command_creation_id": "foreign-command",
                    "rejoin_obligation_id": "foreign-task", "rejoin_generation": 99
                })),
                &message,
            );
            assert_eq!(terminal.rejoin_fence().unwrap(), source);
            let detail = terminal.detail.as_ref().unwrap();
            assert!(detail.get(PARENT_TURN_ID_DETAIL).is_none());
            assert_eq!(
                detail[RESULT_EXECUTION_TURN_ID_DETAIL],
                message.turn_id.as_deref().unwrap()
            );
        }
    }
}

#[test]
fn original_interruption_preserves_unbound_bound_and_invalid_parent_contracts() {
    for parent in [
        None,
        Some(serde_json::Value::Null),
        Some(serde_json::json!("original-parent")),
    ] {
        let mut task = running_task(serde_json::json!({
            "rejoin_obligation_id":"control-task", "rejoin_generation":1, "custom":"preserved"
        }));
        if let Some(parent) = &parent {
            task.detail.as_mut().unwrap()[PARENT_TURN_ID_DETAIL] = parent.clone();
        }
        let result = interrupted_task_result_message(&task, "agent_stopped");
        let frozen = serde_json::to_value(&result).unwrap();
        let normalized = task_with_original_interrupted_result(&task, &result);
        let mut expected =
            task_with_result_message(&task, TaskStatus::Interrupted, task.detail.clone(), &result);
        if parent.is_none() {
            expected
                .detail
                .as_mut()
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove(PARENT_TURN_ID_DETAIL);
            assert_eq!(unbound_task_rejoin_generation(&normalized), Some(1));
            assert!(normalized.rejoin_fence().is_err());
        }
        expected.updated_at = normalized.updated_at;
        assert_eq!(normalized, expected);
        assert_eq!(serde_json::to_value(&result).unwrap(), frozen);
    }
}
