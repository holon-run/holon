use super::*;

#[test]
fn p1_mixed_slots_reserve_two_then_fill_in_receive_order() {
    assert_eq!(
        mixed_result_capacity(0, true, [false; 5].into_iter().chain([true; 8])),
        2
    );
    assert_eq!(
        mixed_result_capacity(1, false, [true; 7].into_iter().chain([false; 6])),
        6
    );
    assert_eq!(mixed_result_capacity(1, false, [true; 7]), 8);
    assert_eq!(mixed_result_capacity(0, true, [false; 7]), 0);
}

#[test]
fn p1_oversized_metadata_uses_the_same_bounded_source_preview() {
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "agent_message".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "更正".repeat(4096),
        },
    );
    message
        .source_refs
        .insert("large_metadata".into(), "x".repeat(INPUT_BATCH_BYTES * 2));
    let item = item_evidence(&message, OVERSIZE_PREVIEW_BYTES)
        .unwrap()
        .unwrap();
    assert!(item.rendered.len() <= OVERSIZE_PREVIEW_BYTES);
    assert!(item.rendered.contains("full_metadata_source_ref"));
    assert!(item.rendered.contains("runtime_instruction"));
    assert!(item
        .rendered
        .contains(&format!("MemoryGet(message:{})", message.id)));
    assert!(!item.rendered.contains("large_metadata"));
}

#[test]
fn p1_rendering_json_evidence_includes_message_text() -> Result<()> {
    let message = MessageEnvelope::new(
        "default",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "agent_message".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Json {
            value: serde_json::Value::Array(vec![serde_json::Value::Bool(false); 2048]),
        },
    );
    let item = item_evidence(&message, usize::MAX)?.unwrap();
    assert!(item.rendered.contains(&message_text(&message.body)));
    Ok(())
}
