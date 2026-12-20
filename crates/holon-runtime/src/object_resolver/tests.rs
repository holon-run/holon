use serde_json::json;
use tempfile::TempDir;

use super::*;

#[test]
fn transcript_projection_preserves_text_selection_and_blank_fallback() {
    for (kind, data, expected, selected) in [
        (
            TranscriptEntryKind::AssistantRound,
            serde_json::json!({"blocks":[
                {"type":"text","text":""},
                {"type":"text","Text":{"text":"é\n"},"text":"not selected"},
                {"type":"tool_call","text":"not text"},
                {"type":"text","Text":{"text":null},"text":"must not bypass null"},
                {"type":"text","text":"last"},
                {"type":"text","text":""}]}),
            Some(" é\n last "),
            serde_json::json!(["", "é\n", "last", ""]),
        ),
        (
            TranscriptEntryKind::RuntimeFailure,
            serde_json::json!({
                "body":{"Text":{"text":" \n "},"text":"not selected"},
                "blocks":[{"type":"text","text":"block fallback"}]}),
            Some("block fallback"),
            serde_json::json!(["block fallback"]),
        ),
        (
            TranscriptEntryKind::IncomingMessage,
            serde_json::json!({
                "body":{"Text":{"text":"typed"},"text":"not selected"},
                "blocks":[{"type":"text","text":"not selected"}]}),
            Some("typed"),
            serde_json::json!("typed"),
        ),
        (
            TranscriptEntryKind::ToolResults,
            serde_json::json!({
                "blocks":[{"type":"text","text":""},{"type":"text","text":" \n "}]}),
            None,
            serde_json::Value::Null,
        ),
        (
            TranscriptEntryKind::ContinuationPrompt,
            serde_json::json!({
                "blocks":[{"type":"text","text":7},{"type":"image","text":"not text"}]}),
            None,
            serde_json::Value::Null,
        ),
    ] {
        let entry = TranscriptEntry::new("default", kind, None, None, data);
        assert_eq!(transcript_text(&entry).as_deref(), expected);
        if let Some(projection) = transcript_text_projection(&entry) {
            let borrowed = match &selected {
                Value::String(text) => Some(text.as_str()),
                Value::Array(texts) if texts.len() == 1 => texts[0].as_str(),
                _ => None,
            };
            assert_eq!(projection.borrowed_text(), borrowed);
            assert_eq!(serde_json::to_value(&projection).unwrap(), selected);
            assert_eq!(projection.into_text(), expected.unwrap());
        } else {
            assert_eq!(expected, None);
        }
    }
}

use crate::{
    storage::AppStorage,
    types::{
        AuthorityClass, BriefKind, MessageBody, MessageEnvelope, MessageKind, MessageOrigin,
        Priority, ToolExecutionStatus,
    },
};

fn storage() -> (TempDir, AppStorage) {
    let dir = TempDir::new().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "agent-a").unwrap();
    (dir, storage)
}

#[test]
fn resolves_canonical_object_refs() {
    let (_dir, storage) = storage();
    let message = MessageEnvelope::new(
        "agent-a",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text { text: "hi".into() },
    );
    storage.append_message(&message).unwrap();

    let turn = TurnRecord::new("agent-a", "turn-a", 1);
    storage.append_turn(&turn).unwrap();

    let tool = ToolExecutionRecord {
        id: "tool-a".into(),
        agent_id: "agent-a".into(),
        work_item_id: None,
        turn_index: 1,
        turn_id: Some("turn-a".into()),
        tool_name: "ExecCommand".into(),
        created_at: chrono::Utc::now(),
        completed_at: None,
        duration_ms: 7,
        authority_class: AuthorityClass::OperatorInstruction,
        status: ToolExecutionStatus::Success,
        input: json!({"cmd": "true"}),
        output: json!({"exit": 0}),
        summary: "ok".into(),
        call_binding: None,
        invocation_surface: None,
    };
    storage.append_tool_execution(&tool).unwrap();

    let resolver = RuntimeObjectResolver::new(&storage);
    assert!(matches!(
        resolver
            .resolve_ref(&format!("message:{}", message.id))
            .unwrap(),
        Some(ResolvedRuntimeObject::Message(_))
    ));
    assert!(matches!(
        resolver.resolve_ref("turn:turn-a").unwrap(),
        Some(ResolvedRuntimeObject::Turn(_))
    ));
    let Some(ResolvedRuntimeObject::ToolExecution(resolved)) = resolver
        .resolve_ref("tool_execution:tool-a:summary")
        .unwrap()
    else {
        panic!("expected tool execution");
    };
    assert_eq!(resolved.selected, Some(Value::String("ok".into())));
}

#[test]
fn resolves_transcript_backed_brief_content() {
    let (_dir, storage) = storage();
    let entry = TranscriptEntry::new(
        "agent-a",
        TranscriptEntryKind::AssistantRound,
        Some(1),
        None,
        json!({
            "blocks": [
                {"type": "text", "Text": {"text": "full"}},
                {"type": "text", "text": "content"}
            ]
        }),
    );
    storage.append_transcript_entry(&entry).unwrap();

    let mut brief = BriefRecord::new("agent-a", BriefKind::Result, "preview", None, None);
    brief.content_source = BriefContentSource::TranscriptEntry {
        entry_id: entry.id.clone(),
        relation: crate::types::BriefContentSourceRelation::DerivedFrom,
    };
    storage.append_brief(&brief).unwrap();

    let resolved = RuntimeObjectResolver::new(&storage)
        .resolve_brief(&brief.id)
        .unwrap()
        .unwrap();
    assert_eq!(resolved.content, "full content");
}

#[test]
fn resolves_incoming_transcript_text_from_related_message() {
    let (_dir, storage) = storage();
    let message = MessageEnvelope::new(
        "agent-a",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "canonical input".into(),
        },
    );
    storage.append_message(&message).unwrap();
    let entry = TranscriptEntry::new(
        "agent-a",
        TranscriptEntryKind::IncomingMessage,
        None,
        Some(message.id.clone()),
        json!({"delivery_surface": "api"}),
    );

    let resolved = RuntimeObjectResolver::new(&storage)
        .resolve_transcript_text(&entry)
        .unwrap();
    assert_eq!(resolved.as_deref(), Some("canonical input"));
}

#[test]
fn transcript_backed_brief_falls_back_to_preview_for_legacy_missing_entry() {
    let (_dir, storage) = storage();
    let mut brief = BriefRecord::new("agent-a", BriefKind::Result, "preview", None, None);
    brief.content_source = BriefContentSource::TranscriptEntry {
        entry_id: "missing".into(),
        relation: crate::types::BriefContentSourceRelation::DerivedFrom,
    };
    storage.append_brief(&brief).unwrap();

    let resolved = RuntimeObjectResolver::new(&storage)
        .resolve_brief(&brief.id)
        .unwrap()
        .unwrap();
    assert_eq!(resolved.content, "preview");
}
