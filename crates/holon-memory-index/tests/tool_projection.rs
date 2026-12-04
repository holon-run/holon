use holon_domain::{
    runtime_ref::{ToolExecutionRefSelector, ToolOutputSelector},
    AuthorityClass, ToolExecutionRecord, ToolExecutionStatus,
};
use holon_memory_index::projection::{
    command_tool_execution_document, generic_tool_output_document,
};
use serde_json::{json, Value};

fn record(name: &str, input: Value, output: Value) -> ToolExecutionRecord {
    ToolExecutionRecord {
        id: "tool-1".into(),
        agent_id: "agent-1".into(),
        tool_name: name.into(),
        input,
        output,
        summary: String::new(),
        status: ToolExecutionStatus::Success,
        created_at: "2026-01-01T00:00:00Z".parse().unwrap(),
        completed_at: None,
        duration_ms: 0,
        authority_class: AuthorityClass::RuntimeInstruction,
        turn_index: 1,
        turn_id: None,
        work_item_id: None,
        call_binding: None,
        invocation_surface: None,
    }
}

fn preview(_: &str) -> String {
    "formatted preview".into()
}

#[test]
fn batch_receipts_use_original_one_based_item_positions() {
    let record = record(
        "ExecCommandBatch",
        json!({"items": [{"cmd": "echo first"}, {"path": "notes.md"}, {"cmd": "echo third"}]}),
        Value::Null,
    );
    let document =
        command_tool_execution_document(&record, Some(3), ToolExecutionRefSelector::Cmd, preview)
            .unwrap();
    assert_eq!(
        document.source_ref,
        "tool_execution:tool-1:batch_item:3:cmd"
    );
    assert_eq!(document.source_kind, "tool_command_receipt");
    assert_eq!(document.metadata["cmd_preview"], "formatted preview");
    assert!(document.body.ends_with("cmd:\necho third"));

    for index in [None, Some(0), Some(2), Some(4)] {
        assert!(command_tool_execution_document(
            &record,
            index,
            ToolExecutionRefSelector::Cmd,
            preview
        )
        .is_none());
    }
}

#[test]
fn batch_stream_output_selects_the_same_item_in_legacy_and_wrapped_records() {
    let items = json!([
        {"result": {"stdout_preview": "first stdout"}},
        {"result": {"stdout_preview": "second stdout", "stderr_preview": "second stderr"}}
    ]);
    for output in [
        json!({"items": items.clone()}),
        json!({"envelope": {"result": {"items": items}}}),
    ] {
        let record = record("ExecCommandBatch", Value::Null, output);
        for (stream, content) in [
            (ToolOutputSelector::Stdout, "second stdout"),
            (ToolOutputSelector::Stderr, "second stderr"),
            (ToolOutputSelector::Output, "second stdout"),
        ] {
            let document = command_tool_execution_document(
                &record,
                Some(2),
                ToolExecutionRefSelector::Output(stream),
                preview,
            )
            .unwrap();
            assert_eq!(
                document.source_ref,
                format!(
                    "tool_execution:tool-1:batch_item:2:{}",
                    stream.as_ref_selector()
                )
            );
            let body: Value = serde_json::from_str(&document.body).unwrap();
            assert_eq!(body["content"], content);
        }
    }
}

#[test]
fn only_batch_aggregate_output_uses_the_generic_document_shape() {
    let record = record(
        "ExecCommandBatch",
        Value::Null,
        json!({"items": [{"stdout_preview": "aggregate item"}]}),
    );
    let document = command_tool_execution_document(
        &record,
        None,
        ToolExecutionRefSelector::Output(ToolOutputSelector::Output),
        preview,
    )
    .unwrap();
    assert_eq!(document.source_kind, "tool_execution_output");
    let body: Value = serde_json::from_str(&document.body).unwrap();
    assert_eq!(body["output"], record.output);
    assert!(generic_tool_output_document(&record).is_none());
    for stream in [ToolOutputSelector::Stdout, ToolOutputSelector::Stderr] {
        assert!(command_tool_execution_document(
            &record,
            None,
            ToolExecutionRefSelector::Output(stream),
            preview,
        )
        .is_none());
    }
}

#[test]
fn generic_tool_outputs_keep_their_own_source_kind() {
    let record = record("ApplyPatch", Value::Null, json!({"applied": true}));
    let document = generic_tool_output_document(&record).unwrap();
    assert_eq!(document.source_ref, "tool_execution:tool-1:output");
    assert_eq!(document.source_kind, "tool_execution_output");
    let body: Value = serde_json::from_str(&document.body).unwrap();
    assert_eq!(body["output"], record.output);
    assert!(command_tool_execution_document(
        &record,
        None,
        ToolExecutionRefSelector::Output(ToolOutputSelector::Output),
        preview,
    )
    .is_none());
}
