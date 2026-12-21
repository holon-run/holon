use super::*;
use crate::domain::execution_protocol::TaskRejoinSource;

fn record(source: TaskRejoinSource) -> TaskResultSettlementRecord {
    let mut value = serde_json::json!({
        "result_identity": "result",
        "agent_id": "agent",
        "task_id": "task",
        "message_id": "message",
        "work_item_id": "work",
        "rejoin_generation": 1,
        "task_status": "completed",
        "state": "persisted_pending",
        "created_at": "2026-11-04T00:00:00Z",
        "updated_at": "2026-11-04T00:00:00Z",
        "recovery_epoch": 2,
    });
    value.as_object_mut().unwrap().extend(
        serde_json::to_value(source)
            .unwrap()
            .as_object()
            .unwrap()
            .clone(),
    );
    serde_json::from_value(value).unwrap()
}

fn control(fence: serde_json::Value) -> Control {
    serde_json::from_value(serde_json::json!({
        "protocol": 1,
        "request_id": "request",
        "agent_id": "agent",
        "task_id": "task",
        "work_item_id": "work",
        "hold_scanner": true,
        "inject_sixth": false,
        "fence": fence,
    }))
    .unwrap()
}

#[test]
fn parent_turn_ack_uses_exact_control_fence_shape() {
    let record = record(TaskRejoinSource::ParentTurn {
        parent_turn_id: "turn".into(),
    });
    let actual = serde_json::to_value(Fence::from(&record)).unwrap();
    assert_eq!(
        actual,
        serde_json::json!({
            "result_message_id": "message",
            "result_identity": "result",
            "rejoin_generation": 1,
            "parent_turn_id": "turn",
            "recovery_epoch": 2,
        })
    );
    assert!(matches(&control(actual.clone()), &record));
    for (field, stale) in [
        ("result_message_id", serde_json::json!("other")),
        ("result_identity", serde_json::json!("other")),
        ("rejoin_generation", serde_json::json!(2)),
        ("parent_turn_id", serde_json::json!("other")),
        ("recovery_epoch", serde_json::json!(3)),
    ] {
        let mut value = actual.clone();
        value[field] = stale;
        assert!(!matches(&control(value), &record), "{field}");
    }
}

#[test]
fn command_ack_keeps_exact_creation_identity() {
    let record = record(TaskRejoinSource::CommandCreation {
        command_creation_id: "task".into(),
    });
    let mut actual = serde_json::to_value(Fence::from(&record)).unwrap();
    assert_eq!(
        actual,
        serde_json::json!({
            "result_message_id": "message",
            "result_identity": "result",
            "rejoin_generation": 1,
            "command_creation_id": "task",
            "recovery_epoch": 2,
        })
    );
    assert!(matches(&control(actual.clone()), &record));
    actual["command_creation_id"] = serde_json::json!("another-task");
    assert!(!matches(&control(actual), &record));
}
