use super::*;
use crate::runtime_db::RuntimeIndexChange;
use crate::types::{
    AgentState, ContextEpisodeRecord, EpisodeBoundaryReason, ToolExecutionRecord, TurnRecord,
};
use holon_memory_index::{
    TOOL_COMMAND_RECEIPT_KIND, TOOL_EXECUTION_OUTPUT_KIND, TOOL_EXECUTION_SOURCE_KINDS,
};
use tempfile::tempdir;

const SENTINEL: &str = "legacytoolrowsentinel";

fn tool_record(id: &str, tool_name: &str, input: Value, output: Value) -> ToolExecutionRecord {
    ToolExecutionRecord {
        id: id.into(),
        agent_id: "default".into(),
        work_item_id: None,
        turn_index: 0,
        turn_id: None,
        tool_name: tool_name.into(),
        created_at: Utc::now(),
        completed_at: Some(Utc::now()),
        duration_ms: 10,
        authority_class: crate::types::AuthorityClass::OperatorInstruction,
        status: crate::types::ToolExecutionStatus::Success,
        input,
        output,
        summary: format!("{tool_name} completed"),
        call_binding: None,
        invocation_surface: None,
    }
}

fn drain_incremental(storage: &AppStorage) {
    for _ in 0..64 {
        let status = refresh_memory_index_bounded(storage, None, 64).unwrap();
        assert!(status.rebuild_phase.is_none());
        if status.freshness == "fresh" {
            assert_eq!(status.cursor, status.high_watermark);
            assert_eq!(status.pending_count, 0);
            return;
        }
    }
    panic!("small fixture did not drain");
}

/// Index rows an older runtime wrote for tool executions.
/// The list comes from the contract, not from the store's filter, so a kind
/// missing from a filter fails instead of being skipped. The
/// `tool_execution_output` row keeps the document key the deliveries queued
/// later in the test target.
fn legacy_rows() -> Vec<(&'static str, String)> {
    TOOL_EXECUTION_SOURCE_KINDS
        .iter()
        .enumerate()
        .map(|(offset, kind)| {
            let source_ref = match *kind {
                TOOL_COMMAND_RECEIPT_KIND => {
                    "tool_execution:legacy-receipt:batch_item:1:cmd".to_string()
                }
                TOOL_EXECUTION_OUTPUT_KIND => "tool_execution:legacy-tool:output".to_string(),
                _ => format!("tool_execution:legacy-tool-{offset}:output"),
            };
            (*kind, source_ref)
        })
        .collect()
}

fn index_row_count(index: &MemoryIndex, table: &str, document_key: &str) -> i64 {
    index
        .store
        .test_connection()
        .query_row(
            &format!("SELECT COUNT(*) FROM {table} WHERE document_key = ?1"),
            [document_key],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn tool_executions_write_no_index_rows_but_stay_retrievable() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    storage
        .append_tool_execution(&tool_record(
            "tool-generic-output-1246",
            "ViewImage",
            json!({
                "path": "fixtures/pixel.png",
                "prompt": "inspect generic_tool_output_1246"
            }),
            json!({
                "envelope": {
                    "result": {
                        "visual_observation": "generic_tool_output_1246 visual observation",
                        "metadata": {
                            "width": 1,
                            "height": 1
                        }
                    }
                },
                "is_error": false
            }),
        ))
        .unwrap();
    storage
        .append_tool_execution(&tool_record(
            "tool-command-output-1246",
            "ExecCommand",
            json!({"cmd": "printf generic_tool_output_1246"}),
            json!({
                "result": {
                    "stdout_preview": "generic_tool_output_1246\n",
                    "stderr_preview": "",
                    "truncated": false
                }
            }),
        ))
        .unwrap();

    let source_ref = "tool_execution:tool-generic-output-1246:output";
    refresh_memory_index_bounded(&storage, Some("ws-holon"), 10).unwrap();
    let results = search_memory(
        &storage,
        "generic_tool_output_1246",
        10,
        Some("ws-holon"),
        false,
    )
    .unwrap();
    assert!(
        results.is_empty(),
        "tool execution evidence must not be indexed: {results:?}"
    );
    let index = MemoryIndex::open(&storage).unwrap();
    for source_ref in [
        source_ref,
        "tool_execution:tool-command-output-1246:cmd",
        "tool_execution:tool-command-output-1246:stdout",
    ] {
        assert!(index
            .store
            .get(source_ref, 100, "default", None)
            .unwrap()
            .is_none());
    }
    assert!(index
        .store
        .pending_sources_for_agent("default")
        .unwrap()
        .is_empty());

    // Every `tool_execution:` selector still resolves from the record itself.
    let memory = get_memory(&storage, source_ref, None, Some("ws-holon"))
        .unwrap()
        .expect("generic tool output should be retrievable");
    assert!(memory.content.contains("generic_tool_output_1246"));
    assert!(memory
        .content
        .contains("\"source_type\": \"tool_execution_output\""));
    let memory = get_memory(
        &storage,
        "tool_execution:tool-command-output-1246:stdout",
        None,
        Some("ws-holon"),
    )
    .unwrap()
    .expect("command output should be retrievable");
    assert!(memory.content.contains("generic_tool_output_1246"));
    assert!(get_memory(
        &storage,
        "tool_execution:tool-command-output-1246:stderr",
        None,
        Some("ws-holon")
    )
    .unwrap()
    .is_some());
}

#[test]
fn retired_tool_receipt_slot_keeps_its_ordinal_but_is_never_scanned() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    storage
        .append_tool_execution(&tool_record(
            "tool-rebuild-page",
            "ExecCommandBatch",
            json!({"items": [
                {"cmd": "echo rebuild-page-1"},
                {"cmd": "echo rebuild-page-2"},
                {"cmd": "echo rebuild-page-3"}
            ]}),
            json!({"completed_count": 3}),
        ))
        .unwrap();

    // An in-flight rebuild job still addresses the slot by its old ordinal.
    assert_eq!(
        all_backfill_source_kinds().last().copied(),
        Some(TOOL_COMMAND_RECEIPT_KIND)
    );
    assert!(
        rebuild_source_records(&storage, TOOL_COMMAND_RECEIPT_KIND, "", false, 1)
            .unwrap()
            .is_empty()
    );

    rebuild_memory_index(&storage, Some("ws-holon")).unwrap();
    let results = search_memory(&storage, "rebuild-page", 10, Some("ws-holon"), false).unwrap();
    assert!(
        results.is_empty(),
        "receipts must not be rebuilt: {results:?}"
    );
    let index = MemoryIndex::open(&storage).unwrap();
    let rows: i64 = index
        .store
        .test_connection()
        .query_row(
            "SELECT COUNT(*) FROM memory_documents WHERE source_kind IN (?1, ?2)",
            params![TOOL_COMMAND_RECEIPT_KIND, TOOL_EXECUTION_OUTPUT_KIND],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(rows, 0);
}

#[test]
fn legacy_tool_rows_are_hidden_then_pruned_by_rebuild() {
    let home = tempdir().unwrap();
    let storage = AppStorage::new_for_test(home.path()).unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    crate::agent_template::ensure_agent_home_layout(home.path()).unwrap();
    let initial_storage = storage;
    let storage = &initial_storage;
    rebuild_memory_index(storage, None).unwrap();
    let agent_id = storage_agent_id(storage);
    let index = MemoryIndex::open(storage).unwrap();
    let mut keys = Vec::new();
    for (kind, source_ref) in legacy_rows() {
        let source_ref = source_ref.as_str();
        let document = MemoryDocument {
            source_ref: source_ref.into(),
            source_kind: kind.into(),
            scope_kind: "agent".into(),
            workspace_id: None,
            agent_id: agent_id.clone(),
            source_path: None,
            title: SENTINEL.into(),
            body: SENTINEL.into(),
            sanitized_excerpt: SENTINEL.into(),
            metadata: Value::Null,
            updated_at: Utc::now(),
        };
        let key = document_key_for(&agent_id, source_ref);
        index
            .store
            .apply_outbox_change(
                "synthetic-old-index",
                &agent_id,
                &PendingSource {
                    document_key: key.clone(),
                    source_ref: source_ref.into(),
                    source_kind: kind.into(),
                    source_id: source_ref.into(),
                    operation: "upsert".into(),
                },
                &PreparedPendingSource::Upsert(document),
                1,
            )
            .unwrap();
        keys.push((kind, key));
    }
    // Legacy rows keep whatever projection version the older runtime wrote.
    for (_, key) in &keys {
        index
            .store
            .test_connection()
            .execute(
                "UPDATE memory_index_source_state SET projection_version = -1 WHERE document_key = ?1",
                [key],
            )
            .unwrap();
    }
    // Deliveries queued before the upgrade must be acknowledged untouched.
    let mut index = index;
    for kind in TOOL_EXECUTION_SOURCE_KINDS {
        index
            .enqueue_upsert(
                &agent_id,
                kind,
                "legacy-tool",
                "tool_execution:legacy-tool:output",
            )
            .unwrap();
    }
    drop(index);
    storage
        .runtime_db()
        .unwrap()
        .unwrap()
        .runtime_index_outbox()
        .append_changes(&[RuntimeIndexChange {
            agent_id: agent_id.clone(),
            source_kind: "tool_execution_output_preview".into(),
            source_id: "tool_execution:legacy-tool:output".into(),
            source_ref: "tool_execution:legacy-tool:output".into(),
            operation: RuntimeIndexOperation::Upsert,
            source_updated_at: None,
            reason: "synthetic_legacy_delivery".into(),
        }])
        .unwrap();

    let assert_hidden = |storage: &AppStorage| {
        for workspace in [None, Some("ws-holon")] {
            assert!(search_memory(storage, SENTINEL, 10, workspace, false)
                .unwrap()
                .is_empty());
            assert!(search_memory(storage, SENTINEL, 10, workspace, true)
                .unwrap()
                .is_empty());
        }
        for (_, source_ref) in legacy_rows() {
            assert!(get_memory(storage, &source_ref, None, None)
                .unwrap()
                .is_none());
        }
    };
    assert_hidden(storage);
    drain_incremental(storage);
    let index = MemoryIndex::open(storage).unwrap();
    assert!(index
        .store
        .pending_sources_for_agent(&agent_id)
        .unwrap()
        .is_empty());
    // Legacy rows keep the projection version the older runtime wrote, yet
    // count as neither stale projection nor stale refresh work.
    for (_, key) in &keys {
        assert_eq!(
            index
                .store
                .test_connection()
                .query_row(
                    "SELECT projection_version FROM memory_index_source_state
                     WHERE document_key = ?1",
                    [key.as_str()],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap(),
            -1,
            "{key} was rewritten"
        );
    }
    assert!(!index
        .store
        .has_stale_source_states_for_agent(&agent_id)
        .unwrap());
    for (_, key) in &keys {
        assert_eq!(
            index_row_count(&index, "memory_documents", key),
            1,
            "an acknowledged legacy delivery must not rewrite the old copy"
        );
    }
    drop(index);
    assert_hidden(storage);
    drop(initial_storage);

    // Reopen both databases, then let a rebuild prune the old rows.
    let restarted = AppStorage::new_for_test(home.path()).unwrap();
    assert_hidden(&restarted);
    rebuild_memory_index(&restarted, None).unwrap();
    let index = MemoryIndex::open(&restarted).unwrap();
    for (_, key) in &keys {
        for table in [
            "memory_documents",
            "memory_documents_fts",
            "memory_documents_fts_rows",
            "memory_index_source_state",
        ] {
            assert_eq!(
                index_row_count(&index, table, key),
                0,
                "{table} retains {key}"
            );
        }
    }
    assert_hidden(&restarted);
}

#[test]
fn episode_and_turn_refs_resolve_by_primary_key_within_the_agent_scope() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    storage
        .append_context_episode(&ContextEpisodeRecord {
            id: "episode-primary-key".into(),
            agent_id: "default".into(),
            workspace_id: "ws-holon".into(),
            created_at: Utc::now(),
            finalized_at: Utc::now(),
            start_turn_index: 1,
            end_turn_index: 1,
            start_message_count: None,
            end_message_count: None,
            boundary_reason: EpisodeBoundaryReason::HardTurnCap,
            current_work_item_id: None,
            objective: Some("primary key episode".into()),
            work_summary: Some("primary key episode summary".into()),
            scope_hints: vec![],
            source_turn_ids: vec!["turn-primary-key".into()],
            source_refs: vec!["turn:turn-primary-key".into()],
            generated_by: None,
            working_set_files: vec![],
            decisions: vec![],
            carry_forward: vec![],
            waiting_on: vec![],
        })
        .unwrap();
    storage
        .append_turn(&TurnRecord::new("default", "turn-primary-key", 1))
        .unwrap();

    // Neither read depends on an index or on scanning recent rows.
    let episode = get_memory(&storage, "episode:episode-primary-key", None, None)
        .unwrap()
        .expect("episode resolves by id");
    assert_eq!(episode.kind, "context_episode");
    assert!(episode.content.contains("primary key episode summary"));
    let turn = get_memory(&storage, "turn:turn-primary-key", None, None)
        .unwrap()
        .expect("turn resolves by id");
    assert_eq!(turn.kind, "turn");
    assert!(get_memory(&storage, "episode:missing", None, None)
        .unwrap()
        .is_none());
    assert!(get_memory(&storage, "turn:missing", None, None)
        .unwrap()
        .is_none());

    let resolver = RuntimeObjectResolver::new(&storage);
    assert_eq!(
        resolver
            .resolve_turn("turn-primary-key")
            .unwrap()
            .map(|turn| turn.turn_id),
        Some("turn-primary-key".into())
    );
    assert!(resolver.resolve_turn("missing").unwrap().is_none());

    // The single-row read keeps the owner scope used by the recent-rows scan.
    let runtime_db = storage.runtime_db().unwrap().unwrap();
    assert!(runtime_db
        .context_episodes()
        .by_id(Some("other-agent"), "episode-primary-key")
        .unwrap()
        .is_none());
    assert!(runtime_db
        .context_episodes()
        .by_id(None, "episode-primary-key")
        .unwrap()
        .is_some());
    assert!(runtime_db
        .turn_records()
        .by_id(Some("other-agent"), "turn-primary-key")
        .unwrap()
        .is_none());
    assert!(runtime_db
        .turn_records()
        .by_id(None, "turn-primary-key")
        .unwrap()
        .is_some());
    assert!(storage
        .read_context_episode_by_id("missing")
        .unwrap()
        .is_none());
}
