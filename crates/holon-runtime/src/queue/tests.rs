use crate::types::{AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin};

use super::*;

fn msg(priority: Priority, text: &str) -> MessageEnvelope {
    MessageEnvelope::new(
        "default",
        MessageKind::WebhookEvent,
        MessageOrigin::Webhook {
            source: "test".into(),
            event_type: None,
        },
        AuthorityClass::IntegrationSignal,
        priority,
        MessageBody::Text { text: text.into() },
    )
}

fn operator_msg(priority: Priority, text: &str) -> MessageEnvelope {
    MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("test".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        priority,
        MessageBody::Text { text: text.into() },
    )
}

#[test]
fn candidate_queue_shares_pending_bodies_and_keeps_private_membership() {
    let mut current = RuntimeQueue::default();
    let message = msg(Priority::Normal, &"x".repeat(16 * 1024));
    let id = message.id.clone();
    current.push(message);
    let mut candidate = current.clone();
    assert!(Arc::ptr_eq(
        current.normal.front().unwrap(),
        candidate.normal.front().unwrap()
    ));
    let old = Arc::downgrade(current.normal.front().unwrap());
    assert_eq!(candidate.pop().unwrap().id, id);
    assert!(candidate.is_empty());
    assert_eq!(current.len(), 1);
    drop(candidate);
    assert!(old.upgrade().is_some());
    drop(current);
    assert!(old.upgrade().is_none());
}

#[test]
fn queue_respects_priority_and_fifo() {
    let mut queue = RuntimeQueue::default();
    queue.push(msg(Priority::Normal, "n1"));
    queue.push(msg(Priority::Interject, "i1"));
    queue.push(msg(Priority::Normal, "n2"));
    queue.push(msg(Priority::Next, "x1"));

    assert_eq!(
        queue.pop().unwrap().body,
        MessageBody::Text { text: "i1".into() }
    );
    assert_eq!(
        queue.pop().unwrap().body,
        MessageBody::Text { text: "x1".into() }
    );
    assert_eq!(
        queue.pop().unwrap().body,
        MessageBody::Text { text: "n1".into() }
    );
    assert_eq!(
        queue.pop().unwrap().body,
        MessageBody::Text { text: "n2".into() }
    );
}

#[test]
fn peek_and_pop_if_next_use_priority_head() {
    let mut queue = RuntimeQueue::default();
    let normal = msg(Priority::Normal, "normal");
    let interject = msg(Priority::Interject, "interject");
    let normal_id = normal.id.clone();
    let interject_id = interject.id.clone();
    queue.push(normal);
    queue.push(interject);

    assert_eq!(queue.peek().unwrap().id, interject_id);
    assert!(queue.pop_if_next(&normal_id).is_none());
    assert_eq!(queue.pop_if_next(&interject_id).unwrap().id, interject_id);
    assert_eq!(queue.pop_if_next(&normal_id).unwrap().id, normal_id);
}

#[test]
fn pop_next_matching_uses_priority_order() {
    let mut queue = RuntimeQueue::default();
    queue.push(msg(Priority::Interject, "webhook"));
    queue.push(operator_msg(Priority::Normal, "normal-operator"));
    queue.push(operator_msg(Priority::Interject, "interject-operator"));

    assert_eq!(
        queue
            .pop_next_matching(|message| {
                matches!(
                    (&message.kind, &message.origin, &message.authority_class),
                    (
                        MessageKind::OperatorPrompt,
                        MessageOrigin::Operator { .. },
                        AuthorityClass::OperatorInstruction,
                    )
                )
            })
            .unwrap()
            .body,
        MessageBody::Text {
            text: "interject-operator".into()
        }
    );
    assert_eq!(
        queue.pop().unwrap().body,
        MessageBody::Text {
            text: "webhook".into()
        }
    );
    assert_eq!(
        queue.pop().unwrap().body,
        MessageBody::Text {
            text: "normal-operator".into()
        }
    );
}
