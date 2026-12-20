use super::*;
use crate::domain::conversation::{ActivityItem, ActivityKey};

fn item(id: &str, revision: u64, text: &str) -> ActivityItem {
    ActivityItem {
        id: id.into(),
        revision,
        summary: text.into(),
        key: ActivityKey {
            event_seq: revision,
            activity_id: id.into(),
        },
    }
}

fn binding() -> Binding {
    Binding {
        schema_version: CONVERSATION_SCHEMA_VERSION,
        query_version: CONVERSATION_QUERY_VERSION,
        runtime_id: "runtime".into(),
        event_log_epoch: "epoch".into(),
        visibility_scope_id: "scope".into(),
    }
}

#[test]
fn projection_selects_only_nonempty_assistant_text() {
    let secret = item("other", 1, "private");
    for activity in [
        ConversationActivity::Operator(secret.clone()),
        ConversationActivity::Tool(secret.clone()),
        ConversationActivity::Wait(secret.clone()),
        ConversationActivity::Error(secret),
        ConversationActivity::Assistant(item("empty", 1, "  ")),
    ] {
        assert!(progress("turn", activity).is_none());
    }
    let record = progress(
        "turn",
        ConversationActivity::Assistant(item("a", 2, "working")),
    )
    .unwrap();
    assert_eq!(record.value["text"], "working");
    assert_eq!(record.value["revision"], 2);
    assert_eq!(record.value["turn_id"], "turn");
}

#[tokio::test]
async fn serialized_byte_budget_is_atomic_and_revisions_are_deduplicated() {
    let mut bytes = Vec::new();
    let mut output = Output {
        writer: &mut bytes,
        agent_id: "child",
        max_events: 3,
        max_bytes: 4096,
        count: 0,
        bytes: 0,
        seen: BTreeMap::new(),
        delivery_in_flight: false,
    };
    let make = |id, rev, text| {
        progress("turn", ConversationActivity::Assistant(item(id, rev, text))).unwrap()
    };
    assert!(output.emit(vec![make("a", 1, "你好")]).await.unwrap());
    let previous = output.bytes;
    assert!(output.emit(vec![make("a", 1, "你好")]).await.unwrap());
    assert_eq!(output.bytes, previous);
    let oversized = "界".repeat(900);
    assert!(!output
        .emit(vec![make("b", 1, "small"), make("c", 1, &oversized)])
        .await
        .unwrap());
    assert_eq!(output.bytes, previous);
    assert!(!output.seen.contains_key("progress:b"));
    assert!(output
        .emit(vec![make("a", 2, "new revision")])
        .await
        .unwrap());
    assert_eq!(output.count, 2);
    assert!(output.bytes + END_RESERVE <= 4096);
}

#[tokio::test]
async fn blocked_batch_delivery_is_cancellable_without_acknowledging_records() {
    let (mut writer, _unread_reader) = tokio::io::duplex(1);
    let mut output = Output {
        writer: &mut writer,
        agent_id: "child",
        max_events: 100,
        max_bytes: 65536,
        count: 0,
        bytes: 0,
        seen: BTreeMap::new(),
        delivery_in_flight: false,
    };
    let record = progress(
        "turn",
        ConversationActivity::Assistant(item("a", 1, "working")),
    )
    .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(20), output.emit(vec![record]),)
            .await
            .is_err()
    );
    assert!(output.delivery_in_flight);
    assert_eq!(output.count, 0);
    assert!(output.seen.is_empty());
}

fn begin() -> Value {
    json!({
        "type": "batch_begin", "batch_id": "batch", "through_seq": 10,
        "schema_version": CONVERSATION_SCHEMA_VERSION, "query_version": CONVERSATION_QUERY_VERSION,
        "runtime_id": "runtime", "event_log_epoch": "epoch", "visibility_scope_id": "scope",
    })
}

fn checkpoint() -> Value {
    json!({
        "type": "checkpoint", "batch_id": "batch", "through_seq": 10,
        "event_log_epoch": "epoch", "visibility_scope_id": "scope", "checkpoint": "opaque",
    })
}

#[test]
fn stream_stages_until_matching_checkpoint_and_excludes_messages() {
    let mut projection = StreamProjection {
        binding: binding(),
        batch: None,
    };
    assert!(projection.accept(begin(), true).unwrap().is_none());
    assert!(projection
        .accept(
            json!({"type":"operator_upsert","input":{"preview":"private"}}),
            true
        )
        .unwrap()
        .is_none());
    assert!(projection
        .accept(
            json!({
                "type":"activity_upsert", "turn_id":"turn",
                "activity": ConversationActivity::Assistant(item("a", 1, "working")),
            }),
            true
        )
        .unwrap()
        .is_none());
    assert!(projection
        .accept(json!({"type":"detail_invalidated","turn_id":"turn"}), true)
        .unwrap()
        .is_none());
    let (batch, cursor) = projection.accept(checkpoint(), true).unwrap().unwrap();
    assert_eq!(cursor, "opaque");
    assert_eq!(batch.records.len(), 1);
    assert_eq!(batch.invalidated_turns, vec!["turn"]);
    assert!(projection.batch.is_none());
}

#[test]
fn stream_rejects_changed_binding_and_mismatched_checkpoint() {
    let mut projection = StreamProjection {
        binding: binding(),
        batch: None,
    };
    let mut changed = begin();
    changed["runtime_id"] = json!("replacement");
    assert!(projection.accept(changed, true).is_err());
    projection.accept(begin(), true).unwrap();
    let mut changed = checkpoint();
    changed["through_seq"] = json!(11);
    assert!(projection.accept(changed, true).is_err());
}

#[test]
fn briefs_only_mode_ignores_progress_and_detail_invalidation() {
    let mut projection = StreamProjection {
        binding: binding(),
        batch: None,
    };
    projection.accept(begin(), false).unwrap();
    projection
        .accept(
            json!({"type":"activity_upsert","activity":{"kind":"assistant"}}),
            false,
        )
        .unwrap();
    projection
        .accept(json!({"type":"detail_invalidated"}), false)
        .unwrap();
    let (batch, _) = projection.accept(checkpoint(), false).unwrap().unwrap();
    assert!(batch.records.is_empty());
    assert!(batch.invalidated_turns.is_empty());
}

#[test]
fn cli_requires_follow_for_cursor_and_rejects_unbounded_requests() {
    use clap::Parser;
    assert!(crate::cli::Cli::try_parse_from(["holon", "tail", "--cursor", "opaque"]).is_err());
    let mut options = TailOptions {
        limit: 20,
        include_progress: true,
        follow: true,
        cursor: None,
        timeout_ms: 5000,
        max_events: 100,
        max_bytes: 65536,
    };
    assert!(options.validate().is_ok());
    options.timeout_ms = 30001;
    assert!(options.validate().is_err());
    options.timeout_ms = 1000;
    options.max_bytes = 0;
    assert!(options.validate().is_err());
}
