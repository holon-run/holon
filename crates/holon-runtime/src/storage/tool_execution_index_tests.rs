use super::*;
use crate::types::{AuthorityClass, ToolExecutionStatus};
use serde_json::json;
use tempfile::tempdir;

fn tool_record(id: &str, tool_name: &str, input: Value) -> ToolExecutionRecord {
    ToolExecutionRecord {
        id: id.into(),
        agent_id: "default".into(),
        work_item_id: None,
        turn_index: 0,
        turn_id: Some("turn-tool-index".into()),
        tool_name: tool_name.into(),
        created_at: Utc::now(),
        completed_at: Some(Utc::now()),
        duration_ms: 1,
        authority_class: AuthorityClass::OperatorInstruction,
        status: ToolExecutionStatus::Success,
        input,
        output: json!({ "exit_code": 0 }),
        summary: format!("{tool_name} completed"),
        call_binding: None,
        invocation_surface: None,
    }
}

/// Command receipts and generic tool outputs are durable evidence, never
/// memory index sources: the runtime outbox and the index database must not
/// grow with them.
#[test]
fn tool_executions_enqueue_no_memory_index_work() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    let _runtime_db = RuntimeDb::open_and_migrate(
        storage.runtime_dir().join("state/runtime.sqlite"),
        storage.runtime_dir().join("state/runtime.lock"),
    )
    .unwrap();

    for (id, tool_name, input) in [
        (
            "tool-command",
            "ExecCommand",
            json!({"cmd": "echo indexed never"}),
        ),
        (
            "tool-batch",
            "ExecCommandBatch",
            json!({"items": [{"cmd": "echo one"}, {"cmd": "echo two"}]}),
        ),
        (
            "tool-memory-search",
            "MemorySearch",
            json!({"query": "indexed never"}),
        ),
        (
            "tool-list-work-items",
            "ListWorkItems",
            json!({"limit": 10}),
        ),
    ] {
        storage
            .append_tool_execution(&tool_record(id, tool_name, input))
            .unwrap();
    }

    // The records are durable evidence ...
    assert_eq!(storage.read_recent_tool_executions(10).unwrap().len(), 4);
    // ... and none of them queued memory index work.
    let runtime_db = storage.runtime_db().unwrap().unwrap();
    let changes = runtime_db
        .runtime_index_outbox()
        .read_after("default", 0, 10)
        .unwrap();
    assert!(
        changes.is_empty(),
        "tool executions are not memory index sources: {changes:?}"
    );

    assert!(
        crate::memory::search_memory(&storage, "indexed", 10, Some("ws-holon"), false)
            .unwrap()
            .is_empty()
    );
    let index = rusqlite::Connection::open(
        storage
            .shared_indexes_dir()
            .join(holon_memory_index::INDEX_FILENAME),
    )
    .unwrap();
    let pending: i64 = index
        .query_row(
            "SELECT COUNT(*) FROM memory_index_pending_sources WHERE agent_id = 'default'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(pending, 0, "no tool execution may be queued for the index");
    for table in ["memory_documents", "memory_index_source_state"] {
        let rows: i64 = index
            .query_row(
                &format!(
                    "SELECT COUNT(*) FROM {table}
                     WHERE source_kind IN ('tool_command_receipt', 'tool_execution_output')"
                ),
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(rows, 0, "{table} must not hold tool execution rows");
    }
}
