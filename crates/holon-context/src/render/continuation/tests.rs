use super::*;
use holon_domain::{AuthorityClass, Priority};

#[test]
fn resolve_latest_trusted_operator_input_prefers_current_and_falls_back_to_historical() {
    let current_operator = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "new request".into(),
        },
    );
    let mut historical = current_operator.clone();
    historical.id = "msg-historical".into();
    historical.message_seq = Some(7);

    let task_result = MessageEnvelope::new(
        "default",
        MessageKind::TaskResult,
        MessageOrigin::System {
            subsystem: "task".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "task completed".into(),
        },
    );

    for (case, prior, current, expected_id) in [
        (
            "prefers_current_operator",
            Some(&historical),
            &current_operator,
            Some(current_operator.id.as_str()),
        ),
        (
            "falls_back_to_historical",
            Some(&historical),
            &task_result,
            Some("msg-historical"),
        ),
        ("none_without_historical", None, &task_result, None),
    ] {
        let resolved = resolve_latest_trusted_operator_input(prior, current);
        assert_eq!(
            resolved.map(|message| message.id.as_str()),
            expected_id,
            "case={case}"
        );
    }
}
