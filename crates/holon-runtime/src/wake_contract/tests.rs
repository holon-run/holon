use super::*;
use crate::types::{
    AdmissionContext, AuthorityClass, MessageBody, MessageDeliverySurface, MessageKind,
    MessageOrigin, Priority, WaitConditionKind, WaitConditionStatus, WakeSource,
};
use chrono::Utc;

fn task_wait(id: &str, work_item_id: Option<&str>, task_id: &str) -> WaitConditionRecord {
    let now = Utc::now();
    WaitConditionRecord {
        id: id.into(),
        agent_id: "agent-a".into(),
        work_item_id: work_item_id.map(ToString::to_string),
        status: WaitConditionStatus::Active,
        kind: WaitConditionKind::Task,
        source: None,
        subject_ref: Some(task_id.into()),
        waiting_for: format!("waiting for {task_id}"),
        wake_sources: vec![WakeSource::TaskResult {
            task_id: task_id.into(),
        }],
        continuation: None,
        created_at: now,
        updated_at: now,
        expires_at: None,
        resolved_at: None,
        cancelled_at: None,
        turn_id: Some("turn-wait".into()),
        trigger_message_id: None,
        triggered_at: None,
    }
}

fn task_result(task_id: &str, work_item_id: Option<&str>) -> MessageEnvelope {
    let mut message = MessageEnvelope::new(
        "agent-a",
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: task_id.into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "completed".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::TaskRejoin,
        AdmissionContext::RuntimeOwned,
    );
    message.work_item_id = work_item_id.map(ToString::to_string);
    message.turn_id = Some("turn-trigger".into());
    message
}
