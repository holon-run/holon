use super::*;
use crate::types::{TaskKind, TaskRecord, TaskStatus};

#[test]
fn command_cancel_flag_merge_keeps_absent_false_shape_and_monotone_true() -> Result<()> {
    let at = "2026-10-01T00:00:00Z".parse()?;
    for field in ["cancel_requested", "force_stop_requested"] {
        for previous in [None, Some(false), Some(true)] {
            for frozen in [None, Some(false), Some(true)] {
                let mut before = TaskRecord {
                    id: "original-command".into(),
                    agent_id: "original-owner".into(),
                    kind: TaskKind::CommandTask,
                    status: TaskStatus::Cancelling,
                    created_at: at,
                    updated_at: at,
                    parent_message_id: None,
                    work_item_id: None,
                    summary: None,
                    detail: Some(serde_json::json!({"kept":"original"})),
                    recovery: None,
                };
                if let Some(value) = previous {
                    before.detail.as_mut().unwrap()[field] = serde_json::json!(value);
                }
                let mut incoming = before.clone();
                incoming.status = TaskStatus::Cancelled;
                incoming.detail = Some(serde_json::json!({"kept":"terminal"}));
                if let Some(value) = frozen {
                    incoming.detail.as_mut().unwrap()[field] = serde_json::json!(value);
                }
                merge_original_cancel_flags(&mut incoming, &before)?;
                let expected = if previous == Some(true) || frozen == Some(true) {
                    Some(serde_json::json!(true))
                } else {
                    frozen.map(|value| serde_json::json!(value))
                };
                assert_eq!(
                    incoming.detail.as_ref().unwrap().get(field),
                    expected.as_ref(),
                    "{field} previous={previous:?} frozen={frozen:?}"
                );
                assert_eq!(incoming.detail.as_ref().unwrap()["kept"], "terminal");
                let other = if field == "cancel_requested" {
                    "force_stop_requested"
                } else {
                    "cancel_requested"
                };
                assert!(incoming.detail.as_ref().unwrap().get(other).is_none());
                let reason = expected
                    .as_ref()
                    .filter(|value| value.as_bool() == Some(true))
                    .map(|_| {
                        if field == "force_stop_requested" {
                            "force_stop_requested"
                        } else {
                            "cancel_requested"
                        }
                    });
                assert_eq!(
                    incoming
                        .detail
                        .as_ref()
                        .unwrap()
                        .get("cancelled_reason")
                        .and_then(serde_json::Value::as_str),
                    reason
                );
            }
        }
    }
    Ok(())
}
