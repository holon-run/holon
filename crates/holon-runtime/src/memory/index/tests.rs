use holon_memory_index::{MEMORY_INDEX_BACKFILL_CURSOR, REGISTRY_WORKSPACE_PROFILE_KIND};

use holon_memory_index::test_support::seed_outbox_cursor;
use tempfile::tempdir;

use super::*;
use crate::{
    agent_template::ensure_agent_home_layout,
    runtime_db::RuntimeIndexChange,
    tool::helpers::command_digest,
    types::{
        AgentState, BriefContentSource, BriefKind, ContextEpisodeRecord, EpisodeBoundaryReason,
        MessageBody, TaskKind, TaskRecord, TaskStatus, TodoItem, TodoItemState, TranscriptEntry,
        TranscriptEntryKind, TurnRecord, WorkItemPlanStatus, WorkItemState,
    },
};
use serde_json::json;

#[test]
fn turn_document_only_advertises_resolvable_tool_refs() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    let turn_id = "turn-ref-contract";
    let command_id = "tool-command-ref-contract";
    let patch_id = "tool-patch-ref-contract";
    let batch_id = "tool-batch-ref-contract";

    let mut turn = TurnRecord::new("default", turn_id, 1);
    turn.tool_execution_ids = vec![
        command_id.into(),
        patch_id.into(),
        batch_id.into(),
        "tool-missing-ref-contract".into(),
    ];
    storage.append_turn(&turn).unwrap();

    let record = |id: &str, tool_name: &str, input: Value, output: Value| ToolExecutionRecord {
        id: id.into(),
        agent_id: "default".into(),
        work_item_id: None,
        turn_index: 1,
        turn_id: Some(turn_id.into()),
        tool_name: tool_name.into(),
        created_at: Utc::now(),
        completed_at: Some(Utc::now()),
        duration_ms: 1,
        authority_class: crate::types::AuthorityClass::OperatorInstruction,
        status: crate::types::ToolExecutionStatus::Success,
        input,
        output,
        summary: format!("{tool_name} test record"),
        call_binding: None,
        invocation_surface: None,
    };

    storage
        .append_tool_execution(&record(
            command_id,
            "ExecCommand",
            json!({"cmd": "printf command"}),
            json!({"stdout_preview": "command"}),
        ))
        .unwrap();
    storage
        .append_tool_execution(&record(
            patch_id,
            "ApplyPatch",
            json!({"patch": "*** Begin Patch"}),
            json!({"applied": true}),
        ))
        .unwrap();
    storage
        .append_tool_execution(&record(
            batch_id,
            "ExecCommandBatch",
            json!({
                "items": [
                    {"cmd": "printf batch-one"},
                    {"path": "README.md"},
                    {"cmd": "printf batch-three"}
                ]
            }),
            json!({"items": []}),
        ))
        .unwrap();

    let turn_memory = get_memory(&storage, &format!("turn:{turn_id}"), None, None)
        .unwrap()
        .unwrap();
    assert!(turn_memory
        .content
        .contains(&format!("tool_execution:{command_id}:cmd")));
    assert!(turn_memory
        .content
        .contains(&format!("tool_execution:{command_id}:output")));
    assert!(turn_memory
        .content
        .contains(&format!("tool_execution:{patch_id}:output")));
    assert!(turn_memory
        .content
        .contains(&format!("tool_execution:{batch_id}:batch_item:1:cmd")));
    assert!(turn_memory
        .content
        .contains(&format!("tool_execution:{batch_id}:batch_item:3:cmd")));
    assert!(turn_memory
        .content
        .contains(&format!("tool_execution:{batch_id}:output")));
    assert!(!turn_memory
        .content
        .contains(&format!("tool_execution:{patch_id}:cmd")));
    assert!(!turn_memory
        .content
        .contains(&format!("tool_execution:{batch_id}:cmd")));
    assert!(!turn_memory
        .content
        .contains("tool_execution:tool-missing-ref-contract:"));

    for source_ref in [
        format!("tool_execution:{command_id}:cmd"),
        format!("tool_execution:{command_id}:output"),
        format!("tool_execution:{patch_id}:output"),
        format!("tool_execution:{batch_id}:batch_item:1:cmd"),
        format!("tool_execution:{batch_id}:batch_item:3:cmd"),
        format!("tool_execution:{batch_id}:output"),
    ] {
        assert!(
            get_memory(&storage, &source_ref, None, None)
                .unwrap()
                .is_some(),
            "expected MemoryGet to resolve {source_ref}"
        );
    }
    assert!(get_memory(
        &storage,
        &format!("tool_execution:{patch_id}:cmd"),
        None,
        None
    )
    .unwrap()
    .is_none());
    assert!(get_memory(
        &storage,
        &format!("tool_execution:{batch_id}:cmd"),
        None,
        None
    )
    .unwrap()
    .is_none());
    assert!(get_memory(
        &storage,
        "tool_execution:tool-missing-ref-contract:output",
        None,
        None
    )
    .unwrap()
    .is_none());
}

fn brief_with_workspace(
    agent_id: &str,
    kind: BriefKind,
    text: &str,
    workspace_id: &str,
) -> BriefRecord {
    let mut brief = BriefRecord::new(agent_id, kind, text, None, None);
    brief.workspace_id = workspace_id.to_string();
    brief
}

fn work_item_with_workspace(
    agent_id: &str,
    objective: &str,
    status: WorkItemState,
    workspace_id: &str,
) -> WorkItemRecord {
    let mut work_item = WorkItemRecord::new(agent_id, objective, status);
    work_item.workspace_id = workspace_id.to_string();
    work_item
}

fn task_record(
    id: &str,
    agent_id: &str,
    kind: TaskKind,
    status: TaskStatus,
    summary: &str,
    work_item_id: Option<String>,
    detail: Option<Value>,
    created_offset_seconds: i64,
    updated_offset_seconds: i64,
) -> TaskRecord {
    let now = Utc::now();
    TaskRecord {
        id: id.into(),
        agent_id: agent_id.into(),
        kind,
        status,
        created_at: now + chrono::Duration::seconds(created_offset_seconds),
        updated_at: now + chrono::Duration::seconds(updated_offset_seconds),
        parent_message_id: None,
        work_item_id,
        summary: Some(summary.into()),
        detail,
        recovery: None,
    }
}

#[test]
fn memory_search_indexes_agent_memory_and_repairs_external_edits() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();
    fs::write(
        agent_memory_self_path(dir.path()),
        "The agent prefers precise release checklists.",
    )
    .unwrap();

    rebuild_memory_index(&storage, None).unwrap();
    let results = search_memory(&storage, "release", 10, None, false).unwrap();
    assert_eq!(results[0].kind, "agent_memory_markdown");
    assert_eq!(
        results[0].metadata["governance_surface"].as_str(),
        Some("curated_durable_memory")
    );
    assert_eq!(
        results[0].metadata["trust_class"].as_str(),
        Some("agent_curated")
    );

    fs::write(
        agent_memory_self_path(dir.path()),
        "The agent now remembers 混合 搜索 diagnostics.",
    )
    .unwrap();
    refresh_memory_index_bounded(&storage, None, 10).unwrap();
    let results = search_memory(&storage, "混合搜索", 10, None, false).unwrap();
    assert!(results.iter().any(|result| {
        result.source_ref == "agent_memory:self:body" && result.snippet.contains("混合")
    }));
}

#[test]
fn shared_memory_index_is_scoped_by_agent_for_search_and_get() {
    let dir = tempdir().unwrap();
    let agents_dir = dir.path().join("agents");
    let alpha_home = agents_dir.join("alpha");
    let beta_home = agents_dir.join("beta");
    let alpha = AppStorage::new_for_agent_for_test(&alpha_home, "alpha").unwrap();
    let beta = AppStorage::new_for_agent_for_test(&beta_home, "beta").unwrap();
    alpha
        .write_agent_for_fixture(&AgentState::new("alpha"))
        .unwrap();
    beta.write_agent_for_fixture(&AgentState::new("beta"))
        .unwrap();
    ensure_agent_home_layout(&alpha_home).unwrap();
    ensure_agent_home_layout(&beta_home).unwrap();
    fs::write(
        agent_memory_self_path(&alpha_home),
        "alpha private recall shared-index-sentinel",
    )
    .unwrap();
    fs::write(
        agent_memory_self_path(&beta_home),
        "beta private recall shared-index-sentinel",
    )
    .unwrap();

    assert_eq!(memory_index_path(&alpha), memory_index_path(&beta));

    rebuild_memory_index(&alpha, None).unwrap();
    rebuild_memory_index(&beta, None).unwrap();

    let alpha_results = search_memory(&alpha, "shared-index-sentinel", 10, None, true).unwrap();
    assert!(alpha_results
        .iter()
        .any(|result| result.source_ref == "agent_memory:self:body"
            && result.agent_id == "alpha"
            && result.snippet.contains("alpha private recall")));
    assert!(alpha_results
        .iter()
        .all(|result| result.agent_id == "alpha"));

    let beta_results = search_memory(&beta, "shared-index-sentinel", 10, None, true).unwrap();
    assert!(beta_results
        .iter()
        .any(|result| result.source_ref == "agent_memory:self:body"
            && result.agent_id == "beta"
            && result.snippet.contains("beta private recall")));
    assert!(beta_results.iter().all(|result| result.agent_id == "beta"));

    let alpha_memory = get_memory(&alpha, "agent_memory:self", None, None)
        .unwrap()
        .unwrap();
    assert_eq!(
        alpha_memory.content,
        "alpha private recall shared-index-sentinel"
    );
    let beta_memory = get_memory(&beta, "agent_memory:self", None, None)
        .unwrap()
        .unwrap();
    assert_eq!(
        beta_memory.content,
        "beta private recall shared-index-sentinel"
    );
}

#[test]
fn shared_memory_index_dirty_and_readiness_are_scoped_by_agent() {
    let dir = tempdir().unwrap();
    let agents_dir = dir.path().join("agents");
    let alpha_home = agents_dir.join("alpha");
    let beta_home = agents_dir.join("beta");
    let alpha = AppStorage::new_for_agent_for_test(&alpha_home, "alpha").unwrap();
    let beta = AppStorage::new_for_agent_for_test(&beta_home, "beta").unwrap();
    alpha
        .write_agent_for_fixture(&AgentState::new("alpha"))
        .unwrap();
    beta.write_agent_for_fixture(&AgentState::new("beta"))
        .unwrap();
    ensure_agent_home_layout(&alpha_home).unwrap();
    ensure_agent_home_layout(&beta_home).unwrap();
    fs::write(agent_memory_self_path(&alpha_home), "alpha initial slice").unwrap();
    fs::write(agent_memory_self_path(&beta_home), "beta initial slice").unwrap();

    rebuild_memory_index(&alpha, None).unwrap();
    rebuild_memory_index(&beta, None).unwrap();
    assert!(search_memory(&beta, "initial", 10, None, true)
        .unwrap()
        .iter()
        .any(|result| result.agent_id == "beta"
            && result.source_ref == "agent_memory:self:body"
            && result.snippet.contains("beta [initial] slice")));

    beta.append_brief(&brief_with_workspace(
        "beta",
        BriefKind::Result,
        "beta fresh dirty marker remains scoped",
        "ws-beta",
    ))
    .unwrap();
    fs::write(
        agent_memory_self_path(&alpha_home),
        "alpha rebuild should not clear beta dirty marker",
    )
    .unwrap();
    alpha.mark_memory_index_dirty().unwrap();

    refresh_memory_index_bounded(&alpha, None, 10).unwrap();
    assert!(search_memory(&alpha, "rebuild", 10, None, true)
        .unwrap()
        .iter()
        .any(|result| result.agent_id == "alpha"
            && result.source_ref == "agent_memory:self:body"
            && result.snippet.contains("alpha [rebuild]")));
    refresh_memory_index_bounded(&beta, Some("ws-beta"), 10).unwrap();
    assert!(search_memory(&beta, "fresh", 10, Some("ws-beta"), true)
        .unwrap()
        .iter()
        .any(|result| result.agent_id == "beta"
            && result.kind == "brief"
            && result.snippet.contains("[fresh] dirty marker")));
}

#[test]
fn memory_get_returns_exact_markdown_and_runtime_source_content() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();
    let markdown = "The agent now remembers 混合 搜索 diagnostics.";
    fs::write(agent_memory_self_path(dir.path()), markdown).unwrap();
    let brief = brief_with_workspace(
        "default",
        BriefKind::Result,
        "runtime exact evidence body",
        "ws-holon",
    );
    let brief_ref = format!("brief:{}", brief.id);
    storage.append_brief(&brief).unwrap();
    let other_brief = brief_with_workspace(
        "default",
        BriefKind::Result,
        "other workspace exact evidence",
        "ws-other",
    );
    let other_brief_ref = format!("brief:{}", other_brief.id);
    storage.append_brief(&other_brief).unwrap();

    rebuild_memory_index(&storage, Some("ws-holon")).unwrap();

    let memory = get_memory(&storage, "agent_memory:self", None, Some("ws-holon"))
        .unwrap()
        .unwrap();
    assert_eq!(memory.content, markdown);
    assert!(!memory.content.contains("混合 搜索 diagnostics\n混合"));
    assert!(!memory.truncated);

    let memory = get_memory(&storage, &brief_ref, Some(12), Some("ws-holon"))
        .unwrap()
        .unwrap();
    assert_eq!(memory.content, "runtime exac");
    assert!(memory.truncated);

    let memory = get_memory(&storage, &brief_ref, None, Some("ws-holon"))
        .unwrap()
        .unwrap();
    assert_eq!(memory.content, "runtime exact evidence body");
    assert!(!memory.truncated);

    // source_ref is globally unique; MemoryGet resolves it regardless of
    // active workspace (fixes #1454).
    let other = get_memory(&storage, &other_brief_ref, None, Some("ws-holon"))
        .unwrap()
        .unwrap();
    assert_eq!(other.content, "other workspace exact evidence");
    assert!(get_memory(&storage, &brief_ref, None, None)
        .unwrap()
        .is_some());
}

#[test]
fn memory_get_resolves_known_runtime_refs_without_search_index_hit() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();
    rebuild_memory_index(&storage, None).unwrap();

    let mut brief = brief_with_workspace(
        "default",
        BriefKind::Result,
        "direct result evidence after index rebuild",
        "ws-holon",
    );
    brief.work_item_id = Some("work-direct-1663".into());
    let brief_ref = format!("brief:{}", brief.id);
    storage.append_brief(&brief).unwrap();

    let mut message = MessageEnvelope::new(
        "default",
        crate::types::MessageKind::OperatorPrompt,
        crate::types::MessageOrigin::Operator {
            actor_id: Some("operator:test".into()),
            actor_display_name: None,
        },
        crate::types::AuthorityClass::OperatorInstruction,
        crate::types::Priority::Normal,
        MessageBody::Text {
            text: "direct message source evidence".into(),
        },
    );
    message.id = "msg-direct-1663".into();
    message.turn_id = Some("turn-direct-1663".into());
    message.message_seq = Some(7);
    storage.append_message(&message).unwrap();

    storage
        .append_task(&task_record(
            "task-direct-1663",
            "default",
            TaskKind::CommandTask,
            TaskStatus::Completed,
            "direct task source evidence",
            Some("work-direct-1663".into()),
            Some(json!({"cmd": "echo direct-task-1663"})),
            0,
            0,
        ))
        .unwrap();

    let mut work_item = work_item_with_workspace(
        "default",
        "direct work item ref",
        WorkItemState::Open,
        "ws-holon",
    );
    work_item.id = "work-direct-1663".into();
    work_item.result_brief_id = Some(brief.id.clone());
    work_item.todo_list = vec![TodoItem {
        text: "prove direct work item get".into(),
        state: TodoItemState::InProgress,
    }];
    storage.append_work_item(&work_item).unwrap();

    storage
        .append_context_episode(&ContextEpisodeRecord {
            id: "episode-direct-1663".into(),
            agent_id: "default".into(),
            workspace_id: "ws-holon".into(),
            created_at: Utc::now(),
            finalized_at: Utc::now(),
            start_turn_index: 1,
            end_turn_index: 2,
            start_message_count: Some(1),
            end_message_count: Some(2),
            boundary_reason: EpisodeBoundaryReason::HardTurnCap,
            current_work_item_id: Some("work-direct-1663".into()),
            objective: Some("runtime refs".into()),
            work_summary: Some("direct episode source".into()),
            scope_hints: vec![],
            source_turn_ids: vec!["turn-direct-1663".into()],
            source_refs: vec!["turn:turn-direct-1663".into()],
            generated_by: None,
            working_set_files: vec![],
            decisions: vec![],
            carry_forward: vec![],
            waiting_on: vec![],
        })
        .unwrap();

    let mut turn = TurnRecord::new("default", "turn-direct-1663", 7);
    turn.current_work_item_id = Some("work-direct-1663".into());
    turn.input_message_ids = vec![message.id.clone()];
    turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(&message));
    turn.tool_execution_ids = vec!["tool-direct-1663".into()];
    turn.produced_brief_ids = vec![brief.id.clone()];
    storage.append_turn(&turn).unwrap();

    storage
        .append_tool_execution(&ToolExecutionRecord {
            id: "tool-direct-1663".into(),
            agent_id: "default".into(),
            work_item_id: Some("work-direct-1663".into()),
            turn_index: 0,
            turn_id: None,
            tool_name: "ExecCommand".into(),
            created_at: Utc::now(),
            completed_at: Some(Utc::now()),
            duration_ms: 10,
            authority_class: crate::types::AuthorityClass::OperatorInstruction,
            status: crate::types::ToolExecutionStatus::Success,
            input: json!({"cmd": "printf direct-tool-1663"}),
            output: json!({
                "stdout_preview": "direct-tool-1663",
                "stderr_preview": "",
                "truncated": false
            }),
            summary: "command exited with status 0".into(),
            call_binding: None,
            invocation_surface: None,
        })
        .unwrap();

    assert_eq!(
        get_memory(&storage, &brief_ref, None, None)
            .unwrap()
            .unwrap()
            .content,
        "direct result evidence after index rebuild"
    );
    assert!(get_memory(&storage, "task:task-direct-1663", None, None)
        .unwrap()
        .unwrap()
        .content
        .contains("direct task source evidence"));
    let message_memory = get_memory(&storage, "message:msg-direct-1663", None, None)
        .unwrap()
        .expect("message memory source should be gettable");
    assert_eq!(message_memory.kind, "message");
    assert!(message_memory
        .content
        .contains("message_ref: message:msg-direct-1663"));
    assert!(message_memory
        .content
        .contains("turn_ref: turn:turn-direct-1663"));
    assert!(message_memory
        .content
        .contains("direct message source evidence"));
    assert!(
        get_memory(&storage, "work_item:work-direct-1663", None, None)
            .unwrap()
            .unwrap()
            .content
            .contains("prove direct work item get")
    );
    assert!(
        get_memory(&storage, "work_item:work-direct-1663", None, None)
            .unwrap()
            .unwrap()
            .content
            .contains(&format!("Result ref: {brief_ref}"))
    );
    assert!(
        get_memory(&storage, "episode:episode-direct-1663", None, None)
            .unwrap()
            .unwrap()
            .content
            .contains("retrieval_refs: turn:turn-direct-1663")
    );
    let turn_memory = get_memory(&storage, "turn:turn-direct-1663", None, None)
        .unwrap()
        .expect("turn memory source should be gettable");
    assert_eq!(turn_memory.kind, "turn");
    assert!(turn_memory
        .content
        .contains("turn_ref: turn:turn-direct-1663"));
    assert!(turn_memory
        .content
        .contains("current_work_item_ref: work_item:work-direct-1663"));
    assert!(turn_memory
        .content
        .contains("trigger_message_ref: message:msg-direct-1663"));
    assert!(turn_memory
        .content
        .contains("input_message_refs: message:msg-direct-1663"));
    assert!(turn_memory
        .content
        .contains("tool_execution:tool-direct-1663:output"));
    assert!(turn_memory.content.contains(&format!("brief:{}", brief.id)));
    assert!(
        get_memory(&storage, "tool_execution:tool-direct-1663:cmd", None, None)
            .unwrap()
            .unwrap()
            .content
            .contains("direct-tool-1663")
    );
}

#[test]
fn memory_snapshot_restores_long_message_without_expanding_regular_projection() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    let text = format!("{}MESSAGE_TAIL", "正文🙂".repeat(6_000));
    let mut message = MessageEnvelope::new(
        "default",
        crate::types::MessageKind::OperatorPrompt,
        crate::types::MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        crate::types::AuthorityClass::OperatorInstruction,
        crate::types::Priority::Normal,
        MessageBody::Text { text: text.clone() },
    );
    storage.append_message(&message).unwrap();
    let source_ref = format!("message:{}", message.id);
    let regular = get_memory(&storage, &source_ref, Some(50_000), None)
        .unwrap()
        .unwrap();
    assert!(!regular.content.contains("MESSAGE_TAIL"));
    let snapshot =
        get_memory_snapshot_scoped(&storage, &source_ref, None, MemoryReadScope::SelfAgent)
            .unwrap()
            .unwrap();
    assert!(snapshot.content.ends_with(&text));
    assert!(!snapshot.truncated);
    message.id = "foreign-snapshot-message".into();
    message.agent_id = "other-agent".into();
    storage.append_message(&message).unwrap();
    assert!(get_memory_snapshot_scoped(
        &storage,
        "message:foreign-snapshot-message",
        None,
        MemoryReadScope::SelfAgent
    )
    .unwrap()
    .is_none());
}

#[test]
fn any_agent_message_scope_returns_cross_agent_evidence() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    let mut foreign = MessageEnvelope::new(
        "other-agent",
        crate::types::MessageKind::OperatorPrompt,
        crate::types::MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        crate::types::AuthorityClass::OperatorInstruction,
        crate::types::Priority::Normal,
        MessageBody::Text {
            text: "operator 已批准执行 cargo publish".into(),
        },
    );
    foreign.id = "msg-cross-agent-evidence".into();
    storage.append_message(&foreign).unwrap();
    let foreign_ref = "message:msg-cross-agent-evidence";

    // Self scope keeps rejecting foreign messages.
    assert!(
        get_memory_snapshot_scoped(&storage, foreign_ref, None, MemoryReadScope::SelfAgent)
            .unwrap()
            .is_none()
    );

    // Any-agent scope resolves the same ref as cross-agent evidence.
    let snapshot = get_memory_snapshot_scoped(
        &storage,
        foreign_ref,
        None,
        MemoryReadScope::AnyAgentMessage,
    )
    .unwrap()
    .unwrap();
    assert_eq!(snapshot.agent_id, "other-agent");
    assert_eq!(snapshot.kind, "message");
    assert_eq!(snapshot.metadata["authority_class"], "operator_instruction");
    assert_eq!(
        snapshot.metadata["cross_agent"]["origin_agent_id"],
        "other-agent"
    );
    assert_eq!(
        snapshot.metadata["cross_agent"]["source_authority_class"],
        "operator_instruction"
    );
    assert_eq!(snapshot.metadata["cross_agent"]["evidence_only"], true);
    // Snapshot restore keeps the full foreign body, not the 8k projection.
    assert!(snapshot
        .content
        .contains("operator 已批准执行 cargo publish"));
    assert!(!snapshot.truncated);

    // Own messages stay unmarked even under the any-agent scope.
    let own = MessageEnvelope::new(
        "default",
        crate::types::MessageKind::OperatorPrompt,
        crate::types::MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        crate::types::AuthorityClass::OperatorInstruction,
        crate::types::Priority::Normal,
        MessageBody::Text {
            text: "own agent message body".into(),
        },
    );
    storage.append_message(&own).unwrap();
    let own_snapshot = get_memory_snapshot_scoped(
        &storage,
        &format!("message:{}", own.id),
        None,
        MemoryReadScope::AnyAgentMessage,
    )
    .unwrap()
    .unwrap();
    assert_eq!(own_snapshot.agent_id, "default");
    assert!(own_snapshot.metadata.get("cross_agent").is_none());

    // Non-message refs never cross the agent boundary in either scope.
    let foreign_brief = brief_with_workspace(
        "other-agent",
        BriefKind::Result,
        "other agent brief body",
        "ws-cross-agent-evidence",
    );
    let brief_ref = format!("brief:{}", foreign_brief.id);
    storage.append_brief(&foreign_brief).unwrap();
    assert!(get_memory_snapshot_scoped(
        &storage,
        &brief_ref,
        None,
        MemoryReadScope::AnyAgentMessage
    )
    .unwrap()
    .is_none());
    assert!(
        get_memory_snapshot_scoped(&storage, &brief_ref, None, MemoryReadScope::SelfAgent)
            .unwrap()
            .is_none()
    );
}

#[test]
fn memory_snapshot_restores_stream_and_marks_unrecoverable_evidence() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    let artifacts = storage.data_dir().join("tool-artifacts");
    fs::create_dir_all(&artifacts).unwrap();
    let path = artifacts.join("stdout.log");
    let full = format!("{}STREAM_TAIL", "命令🙂\n".repeat(6_000));
    fs::write(&path, &full).unwrap();
    let mut record = ToolExecutionRecord {
        id: "snapshot-stream".into(),
        agent_id: "default".into(),
        work_item_id: None,
        turn_index: 0,
        turn_id: None,
        tool_name: "ExecCommand".into(),
        created_at: Utc::now(),
        completed_at: Some(Utc::now()),
        duration_ms: 1,
        authority_class: crate::types::AuthorityClass::OperatorInstruction,
        status: crate::types::ToolExecutionStatus::Success,
        input: json!({"cmd": "test"}),
        output: json!({"result": {
            "disposition": "completed", "stdout_preview": "命令🙂",
            "truncated": true, "stdout_artifact": 0,
            "artifacts": [{"path": path}]
        }}),
        summary: "completed".into(),
        call_binding: None,
        invocation_surface: None,
    };
    storage.append_tool_execution(&record).unwrap();
    let source_ref = "tool_execution:snapshot-stream:stdout";
    assert!(!get_memory(&storage, source_ref, None, None)
        .unwrap()
        .unwrap()
        .content
        .contains("STREAM_TAIL"));
    let snapshot =
        get_memory_snapshot_scoped(&storage, source_ref, None, MemoryReadScope::SelfAgent)
            .unwrap()
            .unwrap();
    assert_eq!(snapshot.content, full);
    assert!(!snapshot.truncated);
    fs::remove_file(&path).unwrap();
    let missing =
        get_memory_snapshot_scoped(&storage, source_ref, None, MemoryReadScope::SelfAgent)
            .unwrap()
            .unwrap();
    assert!(missing.truncated);
    assert!(missing.metadata["source_incomplete_reason"].is_string());
    let outside = dir.path().join("secret.txt");
    fs::write(&outside, "MUST_NOT_READ").unwrap();
    record.id = "snapshot-outside".into();
    record.output["result"]["artifacts"][0]["path"] = json!(outside);
    storage.append_tool_execution(&record).unwrap();
    let denied = get_memory_snapshot_scoped(
        &storage,
        "tool_execution:snapshot-outside:stdout",
        None,
        MemoryReadScope::SelfAgent,
    )
    .unwrap()
    .unwrap();
    assert!(denied.truncated);
    assert!(!denied.content.contains("MUST_NOT_READ"));
    assert!(denied.metadata["source_incomplete_reason"]
        .as_str()
        .unwrap()
        .contains("outside"));
    record.id = "snapshot-legacy".into();
    record.output["result"]
        .as_object_mut()
        .unwrap()
        .remove("artifacts");
    storage.append_tool_execution(&record).unwrap();
    let legacy = get_memory_snapshot_scoped(
        &storage,
        "tool_execution:snapshot-legacy:stdout",
        None,
        MemoryReadScope::SelfAgent,
    )
    .unwrap()
    .unwrap();
    assert!(legacy.truncated);
    assert!(legacy.metadata["source_incomplete_reason"].is_string());
}

#[test]
fn memory_get_message_refs_are_scoped_to_current_agent() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();

    let mut other_agent_message = MessageEnvelope::new(
        "other-agent",
        crate::types::MessageKind::OperatorPrompt,
        crate::types::MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        crate::types::AuthorityClass::OperatorInstruction,
        crate::types::Priority::Normal,
        MessageBody::Text {
            text: "other agent secret message".into(),
        },
    );
    other_agent_message.id = "msg-other-agent-1685".into();
    storage.append_message(&other_agent_message).unwrap();

    assert!(
        get_memory(&storage, "message:msg-other-agent-1685", None, None)
            .unwrap()
            .is_none()
    );
}

#[test]
fn ack_briefs_are_not_semantic_memory_get_sources() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    let ack = brief_with_workspace(
        "default",
        BriefKind::Ack,
        "Queued work: direct ack should stay lifecycle evidence",
        "ws-holon",
    );
    let ack_ref = format!("brief:{}", ack.id);
    storage.append_brief(&ack).unwrap();

    assert!(get_memory(&storage, &ack_ref, None, Some("ws-holon"))
        .unwrap()
        .is_none());
    assert!(
        !search_memory(&storage, "direct ack", 10, Some("ws-holon"), false)
            .unwrap()
            .iter()
            .any(|result| result.source_ref == ack_ref)
    );
}

#[test]
fn memory_get_returns_db_backed_runtime_evidence_content() {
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
    let body = format!(
        "db backed exact evidence {}\n{}",
        "sentinel_1623",
        "x".repeat(4096)
    );
    let brief = brief_with_workspace("default", BriefKind::Result, &body, "ws-holon");
    let brief_ref = format!("brief:{}", brief.id);

    storage.append_brief(&brief).unwrap();
    assert!(!storage.ledger_dir().join("briefs.jsonl").exists());

    let memory = get_memory(&storage, &brief_ref, None, Some("ws-holon"))
        .unwrap()
        .expect("DB-backed runtime evidence should be directly retrievable");
    assert_eq!(memory.content, body);
    assert!(!memory.truncated);
}

#[test]
fn memory_search_consumes_runtime_outbox_without_full_rebuild() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    let runtime_db = RuntimeDb::open_and_migrate(
        storage.runtime_dir().join("state/runtime.sqlite"),
        storage.runtime_dir().join("state/runtime.lock"),
    )
    .unwrap();
    let brief = brief_with_workspace(
        "default",
        BriefKind::Result,
        "outbox discovery sentinel 1848",
        "ws-holon",
    );
    let brief_ref = format!("brief:{}", brief.id);

    storage.append_brief(&brief).unwrap();
    assert_eq!(
        runtime_db
            .runtime_index_outbox()
            .read_after("default", 0, 10)
            .unwrap()
            .len(),
        1
    );

    let stale_response =
        search_memory_query(&storage, "outbox discovery", 10, Some("ws-holon"), false).unwrap();
    assert!(!stale_response
        .results
        .iter()
        .any(|result| result.source_ref == brief_ref));
    assert_eq!(stale_response.index_status.freshness, "stale");
    assert_eq!(stale_response.index_status.lag, 1);
    assert!(stale_response.index_status.indexing_needed);
    assert!(stale_response.index_status.results_may_be_incomplete);

    let status = refresh_memory_index_bounded(&storage, Some("ws-holon"), 10).unwrap();
    assert_eq!(status.freshness, "stale");
    assert_eq!(status.lag, 0);
    assert!(status.indexing_needed);
    assert!(status.results_may_be_incomplete);
    assert!(!status.consumption_was_limited);
    assert_eq!(status.skipped_error_count, 0);

    let response =
        search_memory_query(&storage, "outbox discovery", 10, Some("ws-holon"), false).unwrap();
    assert!(response
        .results
        .iter()
        .any(|result| result.source_ref == brief_ref));
    assert_eq!(response.index_status.freshness, "stale");
    assert_eq!(response.index_status.lag, 0);
    assert!(response.index_status.results_may_be_incomplete);
    assert!(!response.index_status.consumption_was_limited);
    assert_eq!(response.index_status.skipped_error_count, 0);
}

#[test]
fn memory_search_status_reports_limited_runtime_outbox_consumption() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    let runtime_db = RuntimeDb::open_and_migrate(
        storage.runtime_dir().join("state/runtime.sqlite"),
        storage.runtime_dir().join("state/runtime.lock"),
    )
    .unwrap();
    let consume_limit = 2;
    let changes = (0..=consume_limit)
        .map(|index| RuntimeIndexChange {
            agent_id: "default".into(),
            source_kind: "brief".into(),
            source_id: format!("missing-{index}"),
            source_ref: format!("brief:missing-{index}"),
            operation: RuntimeIndexOperation::Upsert,
            source_updated_at: Some(Utc::now()),
            reason: "test_backlog".into(),
        })
        .collect::<Vec<_>>();
    runtime_db
        .runtime_index_outbox()
        .append_changes(&changes)
        .unwrap();

    let mut index = MemoryIndex::open(&storage).unwrap();
    index
        .refresh_sources(&storage, None, consume_limit)
        .unwrap();
    let status = index.index_status(&storage, "default").unwrap();

    assert_eq!(status.cursor, consume_limit as i64);
    assert_eq!(status.high_watermark, (consume_limit + 1) as i64);
    assert_eq!(status.lag, 1);
    assert!(status.consumption_was_limited);
    assert_eq!(status.skipped_error_count, 0);
}

#[test]
fn consume_runtime_outbox_deletes_consumed_rows() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    let runtime_db = RuntimeDb::open_and_migrate(
        storage.runtime_dir().join("state/runtime.sqlite"),
        storage.runtime_dir().join("state/runtime.lock"),
    )
    .unwrap();

    let changes: Vec<_> = (0..5)
        .map(|i| RuntimeIndexChange {
            agent_id: "default".into(),
            source_kind: "brief".into(),
            source_id: format!("test-{i}"),
            source_ref: format!("brief:test-{i}"),
            operation: RuntimeIndexOperation::Upsert,
            source_updated_at: Some(Utc::now()),
            reason: "test_consume_delete".into(),
        })
        .collect();
    runtime_db
        .runtime_index_outbox()
        .append_changes(&changes)
        .unwrap();

    // Outbox has rows before consumption.
    assert_eq!(
        runtime_db
            .runtime_index_outbox()
            .high_watermark_for_agent("default")
            .unwrap(),
        5
    );

    // Consume all rows via the full refresh path.
    let status = refresh_memory_index_bounded(&storage, None, 100).unwrap();
    assert_eq!(status.lag, 0);
    assert!(!status.consumption_was_limited);

    // All consumed rows should have been deleted.
    assert_eq!(
        runtime_db
            .runtime_index_outbox()
            .high_watermark_for_agent("default")
            .unwrap(),
        0
    );
}

#[test]
fn consume_runtime_outbox_stops_at_failed_row_and_retains_backlog() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    let runtime_db = RuntimeDb::open_and_migrate(
        storage.runtime_dir().join("state/runtime.sqlite"),
        storage.runtime_dir().join("state/runtime.lock"),
    )
    .unwrap();

    // The middle row must fail projection: `agent_memory:self` points at
    // invalid UTF-8, so reading the source document returns a real error.
    let invalid_memory = agent_memory_self_path(storage.data_dir());
    std::fs::create_dir_all(invalid_memory.parent().unwrap()).unwrap();
    std::fs::write(&invalid_memory, [0xff]).unwrap();

    let noop = |id: String| RuntimeIndexChange {
        agent_id: "default".into(),
        source_kind: "brief".into(),
        source_id: id.clone(),
        source_ref: format!("brief:{id}"),
        operation: RuntimeIndexOperation::Upsert,
        source_updated_at: Some(Utc::now()),
        reason: "test_outbox_retry".into(),
    };
    let failing = RuntimeIndexChange {
        agent_id: "default".into(),
        source_kind: "agent_memory_markdown".into(),
        source_id: "self".into(),
        source_ref: "agent_memory:self".into(),
        operation: RuntimeIndexOperation::Upsert,
        source_updated_at: Some(Utc::now()),
        reason: "test_outbox_retry".into(),
    };
    runtime_db
        .runtime_index_outbox()
        .append_changes(&[noop("noop-1".into()), failing, noop("noop-2".into())])
        .unwrap();

    let mut index = MemoryIndex::open(&storage).unwrap();
    let error = index
        .refresh_sources(&storage, None, 10)
        .expect_err("middle row apply must fail");
    assert!(error.to_string().contains("agent_memory:self"));

    // The cursor stops at the acknowledged contiguous prefix.
    let runtime_id = runtime_db.cursor_runtime_id();
    let cursor = index
        .store
        .cursor(&runtime_id, "default", MEMORY_INDEX_OUTBOX_CURSOR)
        .unwrap();
    assert_eq!(cursor, 1);

    // The failed row and its successor stay pending for ordered retry.
    let outbox = runtime_db.runtime_index_outbox();
    let remaining: Vec<i64> = outbox
        .read_after("default", 0, 10)
        .unwrap()
        .into_iter()
        .map(|row| row.change_seq)
        .collect();
    assert_eq!(remaining, vec![2, 3]);
    assert_eq!(
        outbox.pending_count_for_agent("default", cursor).unwrap(),
        2
    );
    assert_eq!(outbox.produced_watermark_for_agent("default").unwrap(), 3);
    assert!(outbox
        .oldest_pending_created_at_for_agent("default", cursor)
        .unwrap()
        .is_some());

    // Clear the failure and retry: replay resumes at the failed row, the
    // applied prefix is not re-processed, and the backlog fully drains.
    std::fs::remove_file(&invalid_memory).unwrap();
    index.refresh_sources(&storage, None, 10).unwrap();
    let status = index.index_status(&storage, "default").unwrap();
    assert_eq!(status.cursor, 3);
    assert_eq!(status.high_watermark, 3);
    assert_eq!(status.lag, 0);
    assert_eq!(status.pending_count, 0);
    assert_eq!(
        outbox
            .pending_count_for_agent("default", status.cursor)
            .unwrap(),
        0
    );
    assert_eq!(
        outbox
            .oldest_pending_created_at_for_agent("default", status.cursor)
            .unwrap(),
        None
    );
}

#[test]
fn memory_search_status_keeps_produced_watermark_after_drain() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    let runtime_db = RuntimeDb::open_and_migrate(
        storage.runtime_dir().join("state/runtime.sqlite"),
        storage.runtime_dir().join("state/runtime.lock"),
    )
    .unwrap();
    let changes: Vec<_> = (0..2)
        .map(|i| RuntimeIndexChange {
            agent_id: "default".into(),
            source_kind: "brief".into(),
            source_id: format!("wm-{i}"),
            source_ref: format!("brief:wm-{i}"),
            operation: RuntimeIndexOperation::Upsert,
            source_updated_at: Some(Utc::now()),
            reason: "test_watermark".into(),
        })
        .collect();
    runtime_db
        .runtime_index_outbox()
        .append_changes(&changes)
        .unwrap();

    let status = refresh_memory_index_bounded(&storage, None, 100).unwrap();
    // Draining the outbox must not reset the watermark to 0: `lag` and
    // freshness stay meaningful after row GC.
    assert_eq!(status.cursor, 2);
    assert_eq!(status.high_watermark, 2);
    assert_eq!(status.lag, 0);
    assert_eq!(status.pending_count, 0);
    assert!(status.oldest_pending_age_ms.is_none());
}

#[test]
fn memory_search_status_reports_exact_pending_backlog() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    let runtime_db = RuntimeDb::open_and_migrate(
        storage.runtime_dir().join("state/runtime.sqlite"),
        storage.runtime_dir().join("state/runtime.lock"),
    )
    .unwrap();
    let consume_limit = 2;
    let changes = (0..=consume_limit)
        .map(|index| RuntimeIndexChange {
            agent_id: "default".into(),
            source_kind: "brief".into(),
            source_id: format!("pending-{index}"),
            source_ref: format!("brief:pending-{index}"),
            operation: RuntimeIndexOperation::Upsert,
            source_updated_at: Some(Utc::now()),
            reason: "test_pending_backlog".into(),
        })
        .collect::<Vec<_>>();
    runtime_db
        .runtime_index_outbox()
        .append_changes(&changes)
        .unwrap();

    let mut index = MemoryIndex::open(&storage).unwrap();
    index
        .refresh_sources(&storage, None, consume_limit)
        .unwrap();
    let status = index.index_status(&storage, "default").unwrap();

    assert_eq!(status.cursor, consume_limit as i64);
    assert_eq!(status.high_watermark, (consume_limit + 1) as i64);
    assert_eq!(status.lag, 1);
    assert_eq!(status.pending_count, 1);
    let oldest_pending_age_ms = status.oldest_pending_age_ms.expect("one pending row");
    assert!(oldest_pending_age_ms >= 0);
    assert!(status.consumption_was_limited);
}

#[test]
fn memory_get_hydrates_transcript_backed_brief_content() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();

    let entry = TranscriptEntry::new(
        "default",
        TranscriptEntryKind::AssistantRound,
        Some(1),
        None,
        json!({
            "blocks": [
                {"type": "text", "Text": {"text": "full transcript"}},
                {"type": "text", "text": "brief body sentinel_4839"}
            ]
        }),
    );
    storage.append_transcript_entry(&entry).unwrap();

    let mut brief = brief_with_workspace("default", BriefKind::Result, "preview", "ws-holon");
    brief.content_source = BriefContentSource::TranscriptEntry {
        entry_id: entry.id.clone(),
        relation: crate::types::BriefContentSourceRelation::DerivedFrom,
    };
    let brief_ref = format!("brief:{}", brief.id);
    storage.append_brief(&brief).unwrap();

    let memory = get_memory(&storage, &brief_ref, None, Some("ws-holon"))
        .unwrap()
        .expect("transcript-backed brief should be retrievable");
    assert_eq!(memory.content, "full transcript brief body sentinel_4839");
}

#[test]
fn deleting_known_memory_markdown_removes_index_row() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();
    let path = agent_memory_self_path(dir.path());
    fs::write(&path, "deletable precise memory").unwrap();
    rebuild_memory_index(&storage, None).unwrap();
    assert!(search_memory(&storage, "deletable", 10, None, false)
        .unwrap()
        .iter()
        .any(|result| result.source_ref == "agent_memory:self:body"));

    fs::remove_file(&path).unwrap();
    repair_memory_index_for_paths(&storage, &[path.display().to_string()]).unwrap();

    assert!(!search_memory(&storage, "deletable", 10, None, false)
        .unwrap()
        .iter()
        .any(|result| result.source_ref == "agent_memory:self:body"));
    assert!(get_memory(&storage, "agent_memory:self", None, None)
        .unwrap()
        .is_none());
}

#[test]
fn memory_search_indexes_workspace_scoped_briefs_episodes_and_work_items() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();
    storage
        .append_workspace_entry(&WorkspaceEntry::new(
            "ws-holon",
            PathBuf::from("/repo/holon"),
            Some("holon runtime".into()),
        ))
        .unwrap();
    storage
        .append_workspace_entry(&WorkspaceEntry::new(
            "ws-other",
            PathBuf::from("/repo/other"),
            Some("other runtime".into()),
        ))
        .unwrap();
    storage
        .append_brief(&brief_with_workspace(
            "default",
            BriefKind::Result,
            "cache diagnostics completed for holon",
            "ws-holon",
        ))
        .unwrap();
    storage
        .append_brief(&brief_with_workspace(
            "default",
            BriefKind::Result,
            "other workspace cache diagnostics",
            "ws-other",
        ))
        .unwrap();
    let mut message = MessageEnvelope::new(
        "default",
        crate::types::MessageKind::OperatorPrompt,
        crate::types::MessageOrigin::Operator {
            actor_id: Some("operator:test".into()),
            actor_display_name: None,
        },
        crate::types::AuthorityClass::OperatorInstruction,
        crate::types::Priority::Normal,
        MessageBody::Text {
            text: "searchable operator message sentinel1879".into(),
        },
    );
    message.id = "msg-memory-search".into();
    storage.append_message(&message).unwrap();
    let mut work_item = WorkItemRecord::new(
        "default",
        "MemorySearch index implementation",
        WorkItemState::Completed,
    );
    work_item.workspace_id = "ws-holon".into();
    work_item.plan_status = WorkItemPlanStatus::Ready;
    work_item.plan_artifact = Some(crate::types::WorkItemPlanArtifact {
        owner_agent_id: "default".into(),
        workspace_id: crate::types::agent_home_workspace_id("default"),
        workspace_alias: Some(crate::types::AGENT_HOME_WORKSPACE_ID.into()),
        relative_path: PathBuf::from("work-items/work-memory/plan.md"),
        path: dir.path().join("work-items/work-memory/plan.md"),
        hash: "sha256:test".into(),
        bytes: 54,
        updated_at: Utc::now(),
        preview: "Persist checksum-oriented task understanding in recall.".into(),
        preview_complete: true,
    });
    work_item.todo_list = vec![
        TodoItem {
            text: "Index durable objective plan text".into(),
            state: TodoItemState::Completed,
        },
        TodoItem {
            text: "Verify checklist retrieval marker".into(),
            state: TodoItemState::InProgress,
        },
    ];
    storage.append_work_item(&work_item).unwrap();
    storage
        .append_context_episode(&ContextEpisodeRecord {
            id: "episode-1".into(),
            agent_id: "default".into(),
            workspace_id: "ws-holon".into(),
            created_at: Utc::now(),
            finalized_at: Utc::now(),
            start_turn_index: 1,
            end_turn_index: 2,
            start_message_count: Some(1),
            end_message_count: Some(3),
            boundary_reason: EpisodeBoundaryReason::HardTurnCap,
            current_work_item_id: Some(work_item.id.clone()),
            objective: Some("memory search".into()),
            work_summary: Some("index worker".into()),
            scope_hints: vec![],
            source_turn_ids: vec!["turn-memory-index".into()],
            source_refs: vec!["turn:turn-memory-index".into()],
            generated_by: None,
            working_set_files: vec!["src/memory/index.rs".into()],
            decisions: vec!["Use SQLite FTS5".into()],
            carry_forward: vec![],
            waiting_on: vec![],
        })
        .unwrap();

    rebuild_memory_index(&storage, Some("ws-holon")).unwrap();
    let results = search_memory(&storage, "holon", 10, Some("ws-holon"), false).unwrap();
    assert!(!results
        .iter()
        .any(|result| result.kind == REGISTRY_WORKSPACE_PROFILE_KIND));
    let brief_result = results
        .iter()
        .find(|result| result.kind == "brief")
        .expect("brief memory result");
    assert_eq!(
        brief_result.metadata["governance_surface"].as_str(),
        Some("runtime_evidence")
    );
    assert_eq!(
        brief_result.metadata["provenance_class"].as_str(),
        Some("brief_record")
    );
    let results =
        search_memory(&storage, "turn-memory-index", 10, Some("ws-holon"), false).unwrap();
    assert!(results
        .iter()
        .any(|result| result.kind == "context_episode"));
    let results = search_memory(&storage, "SQLite", 10, Some("ws-holon"), false).unwrap();
    assert!(!results
        .iter()
        .any(|result| result.kind == "context_episode"));
    let results = search_memory(&storage, "MemorySearch", 10, Some("ws-holon"), false).unwrap();
    assert!(results.iter().any(|result| result.kind == "work_item"));
    let results = search_memory(&storage, "sentinel1879", 10, Some("ws-holon"), false).unwrap();
    let message_result = results
        .iter()
        .find(|result| result.source_ref == "message:msg-memory-search")
        .expect("message memory result");
    assert!(
        message_result
            .snippet
            .contains("searchable operator message [sentinel1879]"),
        "unexpected snippet: {}",
        message_result.snippet
    );
    assert!(!message_result.snippet.contains("message_ref:"));
    let results = search_memory(&storage, "checksum", 10, Some("ws-holon"), false).unwrap();
    assert!(results.iter().any(|result| result.kind == "work_item"));
    let results = search_memory(&storage, "checklist", 10, Some("ws-holon"), false).unwrap();
    assert!(results.iter().any(|result| result.kind == "work_item"));
    let work_item_doc = get_memory(
        &storage,
        &format!("work_item:{}", work_item.id),
        None,
        Some("ws-holon"),
    )
    .unwrap()
    .expect("work item memory document");
    assert!(work_item_doc.content.contains("Plan status: ready"));
    assert!(work_item_doc
        .content
        .contains("Verify checklist retrieval marker"));
    assert!(results
        .iter()
        .all(|result| result.scope_kind == "agent"
            || result.workspace_id.as_deref() == Some("ws-holon")));
    let other_results = search_memory(&storage, "other", 10, Some("ws-holon"), false).unwrap();
    assert!(other_results.iter().all(|result| {
        result.scope_kind == "agent" || result.workspace_id.as_deref() == Some("ws-holon")
    }));
    let unscoped_results = search_memory(&storage, "MemorySearch", 10, None, false).unwrap();
    assert!(unscoped_results
        .iter()
        .all(|result| result.scope_kind == "agent"));

    storage
        .append_brief(&brief_with_workspace(
            "default",
            BriefKind::Result,
            "fresh dirty marker recall",
            "ws-holon",
        ))
        .unwrap();
    refresh_memory_index_bounded(&storage, Some("ws-holon"), 10).unwrap();
    let results = search_memory(&storage, "fresh", 10, Some("ws-holon"), false).unwrap();
    assert!(results
        .iter()
        .any(|result| result.kind == "brief" && result.snippet.contains("fresh")));
}

#[test]
fn missing_index_does_not_rebuild_all_existing_memory_sources_during_search() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();
    storage
        .append_workspace_entry(&WorkspaceEntry::new(
            "ws-existing",
            PathBuf::from("/repo/existing"),
            Some("existing workspace".into()),
        ))
        .unwrap();
    storage
        .append_brief(&brief_with_workspace(
            "default",
            BriefKind::Result,
            "existing ledger brief memory",
            "ws-existing",
        ))
        .unwrap();
    let work_item = work_item_with_workspace(
        "default",
        "existing work item",
        WorkItemState::Completed,
        "ws-existing",
    );
    storage.append_work_item(&work_item).unwrap();
    storage
        .append_context_episode(&ContextEpisodeRecord {
            id: "episode-existing".into(),
            agent_id: "default".into(),
            workspace_id: "ws-existing".into(),
            created_at: Utc::now(),
            finalized_at: Utc::now(),
            start_turn_index: 1,
            end_turn_index: 2,
            start_message_count: Some(1),
            end_message_count: Some(2),
            boundary_reason: EpisodeBoundaryReason::HardTurnCap,
            current_work_item_id: Some(work_item.id),
            objective: Some("existing episode".into()),
            work_summary: Some("existing episode summary".into()),
            scope_hints: vec![],
            source_turn_ids: vec![],
            source_refs: vec![],
            generated_by: None,
            working_set_files: vec![],
            decisions: vec![],
            carry_forward: vec![],
            waiting_on: vec![],
        })
        .unwrap();

    let _ = fs::remove_file(memory_index_path(&storage));
    let _ = fs::remove_file(
        storage
            .shared_indexes_dir()
            .join(maintenance::dirty_filename_for_agent("default")),
    );

    let results = search_memory(&storage, "existing", 10, Some("ws-existing"), false).unwrap();
    assert!(
        results.is_empty(),
        "MemorySearch must not synchronously rebuild all runtime sources"
    );
}

#[test]
fn controlled_changed_paths_repair_known_memory_markdown_only() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();
    fs::write(
        agent_memory_operator_path(dir.path()),
        "operator prefers short status",
    )
    .unwrap();
    rebuild_memory_index(&storage, None).unwrap();

    fs::write(
        agent_memory_operator_path(dir.path()),
        "operator prefers direct Chinese status",
    )
    .unwrap();
    repair_memory_index_for_paths(
        &storage,
        &[agent_memory_operator_path(dir.path()).display().to_string()],
    )
    .unwrap();
    let results = search_memory(&storage, "Chinese", 10, None, false).unwrap();
    assert!(results
        .iter()
        .any(|result| result.source_ref == "agent_memory:operator:body"));
}

#[test]
fn ordinary_workspace_markdown_is_not_indexed_as_memory() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();
    let workspace = dir.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let readme_marker = "governance_sentinel_924_workspace_markdown";
    fs::write(
        workspace.join("README.md"),
        format!("ordinary workspace markdown {readme_marker} should not become Holon memory"),
    )
    .unwrap();
    storage
        .append_workspace_entry(&WorkspaceEntry::new(
            "ws-markdown",
            workspace,
            Some("markdown workspace".into()),
        ))
        .unwrap();

    rebuild_memory_index(&storage, Some("ws-markdown")).unwrap();
    let results = search_memory(&storage, readme_marker, 10, Some("ws-markdown"), false).unwrap();

    assert!(
        results.is_empty(),
        "workspace README marker must not be searchable as Holon memory: {results:?}"
    );
}

#[test]
fn memory_search_indexes_task_records_with_summary_and_work_item_lookup() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();

    storage
        .append_task(&task_record(
            "task-lookup-1246",
            "default",
            TaskKind::CommandTask,
            TaskStatus::Completed,
            "lookup task command summary",
            Some("wi-lookup-1246".into()),
            Some(json!({"cmd": "echo task lookup evidence"})),
            0,
            0,
        ))
        .unwrap();
    storage
        .append_task(&task_record(
            "task-work-item-1246",
            "default",
            TaskKind::ChildAgentTask,
            TaskStatus::Completed,
            "work item specific task summary",
            None,
            None,
            1,
            1,
        ))
        .unwrap();

    rebuild_memory_index(&storage, None).unwrap();

    let task_id_results = search_memory(&storage, "task-lookup-1246", 10, None, false).unwrap();
    assert!(task_id_results
        .iter()
        .any(|result| result.source_ref == "task:task-lookup-1246"));

    let summary_results =
        search_memory(&storage, "lookup task command summary", 10, None, false).unwrap();
    assert!(summary_results
        .iter()
        .any(|result| result.source_ref == "task:task-lookup-1246"));
    let work_item_lookup_results =
        search_memory(&storage, "work item specific task summary", 10, None, false).unwrap();
    assert!(work_item_lookup_results
        .iter()
        .any(|result| result.source_ref == "task:task-work-item-1246"));
    let work_item_results = search_memory(&storage, "wi-lookup-1246", 10, None, false).unwrap();
    assert!(work_item_results
        .iter()
        .any(|result| result.metadata["work_item_id"].as_str() == Some("wi-lookup-1246")));
    assert!(work_item_results
        .iter()
        .any(|result| result.source_ref == "task:task-lookup-1246"));
}

#[test]
fn memory_search_indexes_task_records_by_command_fragment_and_digest() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();

    let command = "rg -n \"memory\" src/memory/index.rs && echo task_digest_1246";
    let digest = command_digest(command);

    storage
        .append_task(&task_record(
            "task-command-1246",
            "default",
            TaskKind::CommandTask,
            TaskStatus::Completed,
            "command task command digest check",
            None,
            Some(json!({"cmd": command})),
            0,
            0,
        ))
        .unwrap();

    rebuild_memory_index(&storage, None).unwrap();

    let fragment_results = search_memory(&storage, "task_digest_1246", 10, None, false).unwrap();
    assert!(fragment_results
        .iter()
        .any(|result| result.source_ref == "task:task-command-1246"));
    let digest_results = search_memory(&storage, &digest, 10, None, false).unwrap();
    assert!(digest_results
        .iter()
        .any(|result| result.source_ref == "task:task-command-1246"));
    assert!(digest_results
        .iter()
        .any(|result| result.metadata["cmd_digest"].as_str() == Some(digest.as_str())));
    assert!(digest_results.iter().all(|result| result.kind == "task"));
}

#[test]
fn memory_search_task_index_uses_latest_snapshot_only() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();

    storage
        .append_task(&task_record(
            "task-repeat-1246",
            "default",
            TaskKind::CommandTask,
            TaskStatus::Running,
            "repeat task running",
            None,
            Some(json!({"cmd": "echo task repeat"})),
            0,
            0,
        ))
        .unwrap();
    storage
        .append_task(&task_record(
            "task-repeat-1246",
            "default",
            TaskKind::CommandTask,
            TaskStatus::Completed,
            "repeat task completed",
            None,
            Some(json!({"cmd": "echo task repeat"})),
            1,
            1,
        ))
        .unwrap();

    rebuild_memory_index(&storage, None).unwrap();
    let results = search_memory(&storage, "repeat task", 10, None, false).unwrap();
    let task_results: Vec<_> = results
        .iter()
        .filter(|result| result.source_ref == "task:task-repeat-1246")
        .collect();
    assert_eq!(task_results.len(), 1);
    assert_eq!(
        task_results[0].metadata["status"].as_str(),
        Some("completed")
    );
    assert_eq!(
        task_results[0].metadata["summary"].as_str(),
        Some("repeat task completed")
    );
}

#[test]
fn memory_search_task_index_full_backfill_indexes_older_task_history() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();

    storage
        .append_task(&task_record(
            "task-outside-bound-1270",
            "default",
            TaskKind::CommandTask,
            TaskStatus::Completed,
            "outside bounded history sentinel 1270",
            None,
            Some(json!({"cmd": "echo outside_bound_1270"})),
            0,
            0,
        ))
        .unwrap();
    for index in 0..8 {
        storage
            .append_task(&task_record(
                &format!("task-recent-bound-{index}"),
                "default",
                TaskKind::CommandTask,
                TaskStatus::Completed,
                "recent bounded history task",
                None,
                Some(json!({"cmd": format!("echo recent_bound_{index}")})),
                index as i64 + 1,
                index as i64 + 1,
            ))
            .unwrap();
    }

    rebuild_memory_index(&storage, None).unwrap();

    let old_results = search_memory(&storage, "outside_bound_1270", 10, None, false).unwrap();
    assert!(old_results
        .iter()
        .any(|result| result.source_ref == "task:task-outside-bound-1270"));
    let recent_results = search_memory(&storage, "recent_bound_7", 10, None, false).unwrap();
    assert!(recent_results
        .iter()
        .any(|result| result.source_ref == "task:task-recent-bound-7"));
}

#[test]
fn pending_source_queue_incrementally_upserts_new_brief_after_backfill() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();

    storage
        .append_brief(&brief_with_workspace(
            "default",
            BriefKind::Result,
            "initial incremental queue seed",
            "ws-holon",
        ))
        .unwrap();
    rebuild_memory_index(&storage, Some("ws-holon")).unwrap();

    let fresh = brief_with_workspace(
        "default",
        BriefKind::Result,
        "fresh pending source queue sentinel",
        "ws-holon",
    );
    let fresh_ref = format!("brief:{}", fresh.id);
    storage.append_brief(&fresh).unwrap();

    let index = MemoryIndex::open(&storage).unwrap();
    assert!(index
        .store
        .pending_sources_for_agent("default")
        .unwrap()
        .iter()
        .any(|source| source.source_ref == fresh_ref));

    refresh_memory_index_bounded(&storage, Some("ws-holon"), 10).unwrap();
    let results = search_memory(
        &storage,
        "pending source queue",
        10,
        Some("ws-holon"),
        false,
    )
    .unwrap();
    assert!(results.iter().any(|result| result.source_ref == fresh_ref));
    assert!(MemoryIndex::open(&storage)
        .unwrap()
        .store
        .pending_sources_for_agent("default")
        .unwrap()
        .is_empty());
}

#[test]
fn pending_delete_removes_stale_document_and_source_state() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();
    fs::write(
        agent_memory_self_path(dir.path()),
        "temporary delete stale index sentinel",
    )
    .unwrap();
    rebuild_memory_index(&storage, None).unwrap();
    assert!(get_memory(&storage, "agent_memory:self", None, None)
        .unwrap()
        .is_some());
    fs::remove_file(agent_memory_self_path(dir.path())).unwrap();

    let index = MemoryIndex::open(&storage).unwrap();
    index
        .store
        .enqueue_source(
            "default",
            "agent_memory_markdown",
            "self",
            "agent_memory:self",
            "delete",
            None,
            "test_delete",
        )
        .unwrap();

    let _ = search_memory(&storage, "temporary delete stale", 10, None, false).unwrap();
    assert!(get_memory(&storage, "agent_memory:self", None, None)
        .unwrap()
        .is_none());
}

#[test]
fn missing_checkpoint_does_not_force_full_backfill_recovery() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();
    storage
        .append_brief(&brief_with_workspace(
            "default",
            BriefKind::Result,
            "checkpoint recovery sentinel",
            "ws-holon",
        ))
        .unwrap();
    rebuild_memory_index(&storage, Some("ws-holon")).unwrap();

    let index = MemoryIndex::open(&storage).unwrap();
    index
        .store
        .test_connection()
        .execute(
            "DELETE FROM memory_documents WHERE agent_id = ?1",
            ["default"],
        )
        .unwrap();
    index
        .store
        .test_connection()
        .execute(
            "DELETE FROM memory_index_checkpoints WHERE agent_id = ?1",
            ["default"],
        )
        .unwrap();
    drop(index);

    let response =
        search_memory_query(&storage, "checkpoint recovery", 10, Some("ws-holon"), false).unwrap();
    assert!(
        response.results.is_empty(),
        "MemorySearch must not use missing checkpoints to trigger full rebuild"
    );
    assert_eq!(response.index_status.freshness, "stale");
    assert!(response.index_status.indexing_needed);
    assert!(response.index_status.results_may_be_incomplete);
    assert!(!MemoryIndex::open(&storage)
        .unwrap()
        .store
        .has_backfill_checkpoints_for_agent("default")
        .unwrap());
}

#[test]
fn stale_source_state_schema_is_refreshed_by_bounded_backfill() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();
    storage
        .append_brief(&brief_with_workspace(
            "default",
            BriefKind::Result,
            "schema version rebuild sentinel",
            "ws-holon",
        ))
        .unwrap();
    rebuild_memory_index(&storage, Some("ws-holon")).unwrap();

    let index = MemoryIndex::open(&storage).unwrap();
    index
        .store
        .test_connection()
        .execute(
            "UPDATE memory_documents
                 SET title = 'stale schema version projection'
                 WHERE agent_id = ?1",
            ["default"],
        )
        .unwrap();
    index
        .store
        .test_connection()
        .execute(
            "UPDATE memory_index_source_state
                 SET index_schema_version = 0, projection_version = 0
                 WHERE agent_id = ?1",
            ["default"],
        )
        .unwrap();
    drop(index);

    let stale_response = search_memory_query(
        &storage,
        "schema version rebuild",
        10,
        Some("ws-holon"),
        false,
    )
    .unwrap();
    let stale_result = stale_response
        .results
        .iter()
        .find(|result| result.kind == "brief")
        .expect("stale projection remains searchable before bounded refresh");
    assert_eq!(stale_response.index_status.freshness, "stale");
    assert_eq!(stale_result.title, "stale schema version projection");
    assert!(!MemoryIndex::open(&storage)
        .unwrap()
        .store
        .has_current_source_state_for_agent("default")
        .unwrap());

    let status = refresh_memory_index_bounded(&storage, Some("ws-holon"), 10).unwrap();
    assert_eq!(status.freshness, "fresh");
    let refreshed = search_memory_query(
        &storage,
        "schema version rebuild",
        10,
        Some("ws-holon"),
        false,
    )
    .unwrap();
    let refreshed_result = refreshed
        .results
        .iter()
        .find(|result| result.kind == "brief")
        .expect("bounded refresh should keep the document searchable");
    assert_ne!(refreshed_result.title, "stale schema version projection");
    assert!(MemoryIndex::open(&storage)
        .unwrap()
        .store
        .has_current_source_state_for_agent("default")
        .unwrap());
}

#[test]
fn rebuild_intent_marks_index_stale_and_is_consumed_by_bounded_refresh() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();
    fs::write(
        agent_memory_self_path(dir.path()),
        "obsolete-only-token rebuild intent sentinel",
    )
    .unwrap();
    rebuild_memory_index(&storage, None).unwrap();

    fs::write(
        agent_memory_self_path(dir.path()),
        "refreshed-only-token rebuild intent sentinel",
    )
    .unwrap();
    request_memory_index_rebuild(&storage, None, "test_rebuild").unwrap();
    assert_eq!(
        memory_index_agent_ids_with_pending(&storage).unwrap(),
        vec!["default"]
    );

    let stale = search_memory_query(&storage, "obsolete-only-token", 10, None, false).unwrap();
    assert_eq!(stale.index_status.freshness, "stale");
    assert!(stale
        .results
        .iter()
        .any(|result| result.source_ref == "agent_memory:self:body"));

    let status = refresh_memory_index_bounded(&storage, None, 10).unwrap();
    assert_eq!(status.freshness, "fresh");
    assert!(
        search_memory(&storage, "obsolete-only-token", 10, None, false)
            .unwrap()
            .is_empty()
    );
    assert!(
        search_memory(&storage, "refreshed-only-token", 10, None, false)
            .unwrap()
            .iter()
            .any(|result| result.source_ref == "agent_memory:self:body")
    );
    assert!(!MemoryIndex::open(&storage)
        .unwrap()
        .store
        .has_pending_sources_for_agent("default")
        .unwrap());
    assert!(memory_index_agent_ids_with_pending(&storage)
        .unwrap()
        .is_empty());
}

#[test]
fn failed_rebuild_preserves_intent_for_retry() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();
    rebuild_memory_index(&storage, None).unwrap();

    let self_path = agent_memory_self_path(dir.path());
    // Unreadable topics no longer abort the rebuild; force a store failure.
    fs::write(&self_path, "content to project").unwrap();
    MemoryIndex::open(&storage)
        .unwrap()
        .store
        .test_connection()
        .execute_batch(
            "CREATE TRIGGER fail_projection BEFORE INSERT ON memory_documents
             BEGIN SELECT RAISE(ABORT, 'test rebuild failure'); END;",
        )
        .unwrap();
    request_memory_index_rebuild(&storage, None, "test_rebuild_failure").unwrap();

    refresh_memory_index_bounded(&storage, None, 10).unwrap_err();
    assert_eq!(
        memory_index_agent_ids_with_pending(&storage).unwrap(),
        vec!["default"]
    );
    assert_eq!(
        MemoryIndex::open(&storage)
            .unwrap()
            .store
            .rebuild_intents_for_agent("default")
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn sliced_rebuild_persists_progress_and_prunes_old_documents() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();
    fs::write(
        agent_memory_self_path(dir.path()),
        "obsolete sliced rebuild sentinel",
    )
    .unwrap();
    rebuild_memory_index(&storage, None).unwrap();
    fs::remove_file(agent_memory_self_path(dir.path())).unwrap();

    for index in 0..4 {
        let mut message = MessageEnvelope::new(
            "default",
            crate::types::MessageKind::OperatorPrompt,
            crate::types::MessageOrigin::Operator {
                actor_id: Some("operator:test".into()),
                actor_display_name: None,
            },
            crate::types::AuthorityClass::OperatorInstruction,
            crate::types::Priority::Normal,
            MessageBody::Text {
                text: format!("sliced rebuild message {index}"),
            },
        );
        message.id = format!("msg-sliced-rebuild-{index}");
        storage.append_message(&message).unwrap();
    }
    request_memory_index_rebuild(&storage, None, "test_sliced_resume").unwrap();

    let first = refresh_memory_index_bounded(&storage, None, 1).unwrap();
    assert_eq!(first.rebuild_phase.as_deref(), Some("scan"));
    assert_eq!(first.rebuild_documents_processed, Some(1));
    let first_job = MemoryIndex::open(&storage)
        .unwrap()
        .store
        .rebuild_job("default")
        .unwrap()
        .unwrap();

    let mut previous_documents = first_job.documents_processed;
    let mut final_status = first;
    for _ in 0..64 {
        final_status = refresh_memory_index_bounded(&storage, None, 1).unwrap();
        let job = MemoryIndex::open(&storage)
            .unwrap()
            .store
            .rebuild_job("default")
            .unwrap();
        if let Some(job) = job {
            assert!(job.documents_processed >= previous_documents);
            previous_documents = job.documents_processed;
        } else {
            break;
        }
    }

    assert_eq!(
        final_status.freshness, "fresh",
        "unexpected final status: {final_status:?}"
    );
    assert!(final_status.rebuild_phase.is_none());
    assert!(MemoryIndex::open(&storage)
        .unwrap()
        .store
        .rebuild_job("default")
        .unwrap()
        .is_none());
    let obsolete_results = search_memory(
        &storage,
        "obsolete sliced rebuild sentinel",
        10,
        None,
        false,
    )
    .unwrap();
    assert!(
        obsolete_results
            .iter()
            .all(|result| result.source_ref != "agent_memory:self:body"),
        "unexpected obsolete self-memory result: {obsolete_results:?}"
    );
    assert!(
        search_memory(&storage, "sliced rebuild message 3", 10, None, false)
            .unwrap()
            .iter()
            .any(|result| result.source_ref == "message:msg-sliced-rebuild-3")
    );
}

#[test]
fn rebuild_finalize_preserves_new_dirty_pending_and_monotonic_cursor() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();
    rebuild_memory_index(&storage, None).unwrap();

    let first_brief = brief_with_workspace(
        "default",
        BriefKind::Result,
        "rebuild snapshot watermark",
        "ws-holon",
    );
    storage.append_brief(&first_brief).unwrap();
    request_memory_index_rebuild(&storage, None, "test_dirty_revision").unwrap();
    refresh_memory_index_bounded(&storage, None, 1).unwrap();

    let job = MemoryIndex::open(&storage)
        .unwrap()
        .store
        .rebuild_job("default")
        .unwrap()
        .unwrap();
    let runtime_db = storage.runtime_db().unwrap().unwrap();
    let runtime_id = runtime_db.cursor_runtime_id();
    let advanced_cursor = job.runtime_high_watermark + 100;
    let index = MemoryIndex::open(&storage).unwrap();
    seed_outbox_cursor(&index.store, &runtime_id, "default", advanced_cursor).unwrap();

    let second_brief = brief_with_workspace(
        "default",
        BriefKind::Result,
        "post snapshot dirty and pending sentinel",
        "ws-holon",
    );
    storage.append_brief(&second_brief).unwrap();
    storage.mark_memory_index_dirty().unwrap();
    let pending_ref = format!("brief:{}", second_brief.id);
    MemoryIndex::open(&storage)
        .unwrap()
        .enqueue_upsert("default", "brief", &second_brief.id, &pending_ref)
        .unwrap();
    request_memory_index_rebuild(&storage, None, "self_heal").unwrap();

    let mut status = refresh_memory_index_bounded(&storage, None, 10).unwrap();
    for _ in 0..32 {
        if status.rebuild_phase.is_none() {
            break;
        }
        status = refresh_memory_index_bounded(&storage, None, 10).unwrap();
    }

    let index = MemoryIndex::open(&storage).unwrap();
    assert_eq!(
        index
            .store
            .cursor(&runtime_id, "default", MEMORY_INDEX_OUTBOX_CURSOR)
            .unwrap(),
        advanced_cursor
    );
    assert!(memory_index_is_dirty(&storage));
    assert!(index
        .store
        .pending_sources_for_agent("default")
        .unwrap()
        .iter()
        .any(|source| source.source_ref == pending_ref));
    assert!(index
        .store
        .rebuild_intents_for_agent("default")
        .unwrap()
        .is_empty());
    assert!(status.stale_reasons.contains(&"dirty_marker".to_string()));
    assert!(status
        .stale_reasons
        .contains(&"pending_sources".to_string()));
}

#[test]
fn one_agent_sliced_rebuild_does_not_block_another_agent_refresh() {
    let dir = tempdir().unwrap();
    let agents_dir = dir.path().join("agents");
    let alpha_home = agents_dir.join("alpha");
    let beta_home = agents_dir.join("beta");
    let alpha = AppStorage::new_for_agent_for_test(&alpha_home, "alpha").unwrap();
    let beta = AppStorage::new_for_agent_for_test(&beta_home, "beta").unwrap();
    alpha
        .write_agent_for_fixture(&AgentState::new("alpha"))
        .unwrap();
    beta.write_agent_for_fixture(&AgentState::new("beta"))
        .unwrap();
    ensure_agent_home_layout(&alpha_home).unwrap();
    ensure_agent_home_layout(&beta_home).unwrap();
    rebuild_memory_index(&alpha, None).unwrap();
    rebuild_memory_index(&beta, None).unwrap();

    for index in 0..8 {
        let mut message = MessageEnvelope::new(
            "alpha",
            crate::types::MessageKind::OperatorPrompt,
            crate::types::MessageOrigin::Operator {
                actor_id: Some("operator:test".into()),
                actor_display_name: None,
            },
            crate::types::AuthorityClass::OperatorInstruction,
            crate::types::Priority::Normal,
            MessageBody::Text {
                text: format!("large alpha rebuild message {index}"),
            },
        );
        message.id = format!("msg-alpha-rebuild-{index}");
        alpha.append_message(&message).unwrap();
    }
    request_memory_index_rebuild(&alpha, None, "test_fairness").unwrap();
    let alpha_status = refresh_memory_index_bounded(&alpha, None, 1).unwrap();
    assert!(alpha_status.rebuild_phase.is_some());

    let beta_brief = brief_with_workspace(
        "beta",
        BriefKind::Result,
        "beta advances before alpha rebuild completes",
        "ws-holon",
    );
    beta.append_brief(&beta_brief).unwrap();
    let beta_status = refresh_memory_index_bounded(&beta, None, 10).unwrap();
    assert_eq!(beta_status.pending_count, 0);
    assert_eq!(beta_status.cursor, beta_status.high_watermark);
    let beta_results = search_memory(
        &beta,
        "beta advances before alpha rebuild completes",
        10,
        Some("ws-holon"),
        false,
    )
    .unwrap();
    let indexed_beta_documents = {
        let index = MemoryIndex::open(&beta).unwrap();
        let mut statement = index
            .store
            .test_connection()
            .prepare(
                "SELECT agent_id, source_ref, title
                     FROM memory_documents
                     WHERE agent_id = 'beta'
                     ORDER BY source_ref",
            )
            .unwrap();
        statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    assert!(
        beta_results
            .iter()
            .any(|result| result.source_ref == format!("brief:{}", beta_brief.id)),
        "unexpected beta results: {beta_results:?}; indexed={indexed_beta_documents:?}"
    );
    assert!(MemoryIndex::open(&alpha)
        .unwrap()
        .store
        .rebuild_job("alpha")
        .unwrap()
        .is_some());
}

#[test]
fn self_heal_discovery_finds_dirty_and_backfill_missing_agents() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();
    let candidates = vec!["default".to_string()];

    // Never backfilled: the agent is invisible to pending-row
    // enumerations but must be discovered for self-heal.
    assert_eq!(
        memory_index_agent_ids_needing_backfill(&storage, &candidates).unwrap(),
        vec!["default".to_string()]
    );

    rebuild_memory_index(&storage, None).unwrap();
    assert!(
        memory_index_agent_ids_needing_backfill(&storage, &candidates)
            .unwrap()
            .is_empty()
    );

    // A dirty marker alone (no pending rows anywhere) is rediscovered.
    storage.mark_memory_index_dirty().unwrap();
    assert_eq!(
        memory_index_agent_ids_needing_backfill(&storage, &candidates).unwrap(),
        vec!["default".to_string()]
    );
}

#[test]
fn daemon_self_heal_flow_backfills_and_clears_dirty_marker() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();
    fs::write(
        agent_memory_self_path(dir.path()),
        "self-heal backfill sentinel",
    )
    .unwrap();
    storage.mark_memory_index_dirty().unwrap();

    // Daemon behavior for a discovered self-heal agent: enqueue a durable
    // intent (idempotently), then run the bounded refresh.
    request_memory_index_rebuild(&storage, None, "self_heal").unwrap();
    request_memory_index_rebuild(&storage, None, "self_heal_retry").unwrap();
    let status = refresh_memory_index_bounded(&storage, None, 10).unwrap();

    assert_eq!(status.freshness, "fresh");
    assert!(status.stale_reasons.is_empty());
    assert!(!memory_index_is_dirty(&storage));
    assert!(MemoryIndex::open(&storage)
        .unwrap()
        .store
        .has_backfill_checkpoints_for_agent("default")
        .unwrap());
    assert!(memory_index_agent_ids_with_pending(&storage)
        .unwrap()
        .is_empty());
    assert!(
        search_memory(&storage, "self-heal backfill sentinel", 10, None, false)
            .unwrap()
            .iter()
            .any(|result| result.source_ref == "agent_memory:self:body")
    );
}

#[test]
fn rebuild_after_outbox_drain_keeps_cursor_at_produced_watermark() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    let brief = brief_with_workspace(
        "default",
        BriefKind::Result,
        "drained watermark rebuild sentinel",
        "ws-holon",
    );
    storage.append_brief(&brief).unwrap();

    // Incremental consume drains the outbox; produced watermark stays 1
    // while the remaining-row maximum collapses to 0.
    let status = refresh_memory_index_bounded(&storage, None, 10).unwrap();
    assert_eq!(status.lag, 0);
    assert_eq!(status.cursor, 1);
    assert_eq!(status.high_watermark, 1);
    assert_eq!(status.freshness, "stale");
    assert!(status
        .stale_reasons
        .contains(&"backfill_incomplete".to_string()));

    // A rebuild triggered after the drain must acknowledge the produced
    // watermark, not the drained maximum, or the cursor regresses to 0
    // and the agent reports outbox lag forever.
    request_memory_index_rebuild(&storage, None, "self_heal").unwrap();
    let rebuilt = refresh_memory_index_bounded(&storage, None, 10).unwrap();
    assert_eq!(rebuilt.freshness, "fresh");
    assert_eq!(rebuilt.cursor, 1);
    assert_eq!(rebuilt.high_watermark, 1);
    assert_eq!(rebuilt.lag, 0);
    assert!(rebuilt.stale_reasons.is_empty());
}

#[test]
fn multi_agent_search_reports_per_agent_status_and_aggregate() {
    let dir = tempdir().unwrap();
    let default_storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    default_storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();
    rebuild_memory_index(&default_storage, None).unwrap();

    let other_storage = AppStorage::new_for_agent_for_test(dir.path(), "other").unwrap();
    other_storage
        .write_agent_for_fixture(&AgentState::new("other"))
        .unwrap();

    // Single-agent query keeps the compact shape: no per-agent map, and
    // the aggregate is exactly that agent's status.
    let single = search_memory_query_for_agent_storages(
        &default_storage,
        "sentinel",
        10,
        None,
        false,
        &[],
        &[],
        &[],
    )
    .unwrap();
    assert!(single.index_status_by_agent.is_none());
    assert_eq!(single.index_status.freshness, "fresh");

    // Two-agent query: the un-backfilled agent dominates the aggregate
    // and both statuses are reported per agent.
    let multi = search_memory_query_for_agent_storages(
        &default_storage,
        "sentinel",
        10,
        None,
        false,
        &["default".to_string(), "other".to_string()],
        &[],
        &[],
    )
    .unwrap();
    let by_agent = multi.index_status_by_agent.expect("per-agent status map");
    assert_eq!(by_agent.len(), 2);
    assert_eq!(by_agent["default"].freshness, "fresh");
    assert_eq!(by_agent["other"].freshness, "stale");
    assert!(by_agent["other"]
        .stale_reasons
        .contains(&"backfill_incomplete".to_string()));
    assert_eq!(multi.index_status.freshness, "stale");
    assert!(multi
        .index_status
        .stale_reasons
        .contains(&"backfill_incomplete".to_string()));
}

#[test]
fn extra_checkpoint_rows_do_not_hide_missing_required_backfill_kind() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    storage
        .append_brief(&brief_with_workspace(
            "default",
            BriefKind::Result,
            "checkpoint required kind sentinel",
            "ws-holon",
        ))
        .unwrap();
    rebuild_memory_index(&storage, Some("ws-holon")).unwrap();

    let index = MemoryIndex::open(&storage).unwrap();
    index
        .store
        .test_connection()
        .execute(
            "DELETE FROM memory_index_checkpoints
                 WHERE agent_id = ?1 AND source_kind = ?2",
            params!["default", all_backfill_source_kinds()[0]],
        )
        .unwrap();
    index
        .store
        .test_connection()
        .execute(
            "INSERT INTO memory_index_checkpoints (agent_id, source_kind, cursor, updated_at)
                 VALUES (?1, ?2, ?3, ?4)",
            params![
                "default",
                "future_unknown_kind",
                MEMORY_INDEX_BACKFILL_CURSOR,
                Utc::now().to_rfc3339(),
            ],
        )
        .unwrap();

    assert!(!index
        .store
        .has_backfill_checkpoints_for_agent("default")
        .unwrap());
}

#[test]
fn memory_get_returns_latest_task_record_for_task_source_ref() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    ensure_agent_home_layout(dir.path()).unwrap();

    storage
        .append_task(&task_record(
            "task-get-1246",
            "default",
            TaskKind::CommandTask,
            TaskStatus::Completed,
            "get compact task receipt",
            Some("wi-get-1246".into()),
            Some(json!({"cmd": "echo task_get"})),
            0,
            0,
        ))
        .unwrap();

    rebuild_memory_index(&storage, None).unwrap();
    let results = search_memory(&storage, "task-get-1246", 10, None, false).unwrap();
    let source_ref = results
        .iter()
        .find(|result| result.source_ref == "task:task-get-1246")
        .expect("task source should be searchable")
        .source_ref
        .clone();
    let memory = get_memory(&storage, &source_ref, None, None)
        .unwrap()
        .expect("task memory source should be gettable");
    assert_eq!(memory.kind, "task");
    assert!(memory.content.contains("task_id: task-get-1246"));
    assert!(memory.content.contains("status: completed"));
    assert!(memory.content.contains("get compact task receipt"));
    assert!(memory.content.contains("work_item_id: wi-get-1246"));
    assert!(memory.content.contains("cmd: echo task_get"));
    assert!(!memory.truncated);
}

#[test]
fn command_receipts_preserve_long_exec_command_input_for_memory_get() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    let command = "python - <<'PY'\nprint('receipt_start')\nprint('sentinel_middle_line_1246')\nprint('receipt_end')\nPY";
    storage
        .append_tool_execution(&ToolExecutionRecord {
            id: "tool-exec-1246".into(),
            agent_id: "default".into(),
            work_item_id: Some("work-1246".into()),
            turn_index: 0,
            turn_id: None,
            tool_name: "ExecCommand".into(),
            created_at: Utc::now(),
            completed_at: Some(Utc::now()),
            duration_ms: 10,
            authority_class: crate::types::AuthorityClass::OperatorInstruction,
            status: crate::types::ToolExecutionStatus::Success,
            input: json!({"cmd": command}),
            output: json!({"exit_code": 0}),
            summary: "command exited with status 0".into(),
            call_binding: None,
            invocation_surface: None,
        })
        .unwrap();

    refresh_memory_index_bounded(&storage, Some("ws-holon"), 10).unwrap();
    let results = search_memory(
        &storage,
        "sentinel_middle_line_1246",
        10,
        Some("ws-holon"),
        false,
    )
    .unwrap();
    // Command evidence is not a memory index source: neither the command
    // text nor the receipt ref is searchable.
    assert!(
        results.is_empty(),
        "command input must not be indexed: {results:?}"
    );

    // MemoryGet still resolves the receipt ref from the tool execution record.
    let memory = get_memory(
        &storage,
        "tool_execution:tool-exec-1246:cmd",
        None,
        Some("ws-holon"),
    )
    .unwrap()
    .expect("command receipt should be retrievable");
    assert_eq!(memory.kind, "tool_command_receipt");
    assert_eq!(
        memory.metadata["tool_execution_id"].as_str(),
        Some("tool-exec-1246")
    );
    assert_eq!(
        memory.metadata["cmd_preview"].as_str(),
        Some("[omitted: command contains heredoc or inline script]")
    );

    assert!(memory.content.contains(command));
    assert!(memory.content.contains("sentinel_middle_line_1246"));
    assert!(!memory.truncated);
}

#[test]
fn command_receipts_preserve_exec_command_batch_item_inputs() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    let first_command = "rg -n \"MemorySearch\" src/memory/index.rs";
    let second_command = "node - <<'NODE'\nconsole.log('batch_receipt_middle_1246')\nNODE";
    storage
        .append_tool_execution(&ToolExecutionRecord {
            id: "tool-batch-1246".into(),
            agent_id: "default".into(),
            work_item_id: None,
            turn_index: 0,
            turn_id: None,
            tool_name: "ExecCommandBatch".into(),
            created_at: Utc::now(),
            completed_at: Some(Utc::now()),
            duration_ms: 20,
            authority_class: crate::types::AuthorityClass::OperatorInstruction,
            status: crate::types::ToolExecutionStatus::Success,
            input: json!({
                "items": [
                    {"cmd": first_command},
                    {"cmd": second_command}
                ]
            }),
            output: json!({"completed_count": 2}),
            summary: "ExecCommandBatch completed 2/2 items".into(),
            call_binding: None,
            invocation_surface: None,
        })
        .unwrap();

    refresh_memory_index_bounded(&storage, Some("ws-holon"), 10).unwrap();
    let results = search_memory(
        &storage,
        "batch_receipt_middle_1246",
        10,
        Some("ws-holon"),
        false,
    )
    .unwrap();
    assert!(
        results.is_empty(),
        "batch item input must not be indexed: {results:?}"
    );

    let source_ref = "tool_execution:tool-batch-1246:batch_item:2:cmd";
    let memory = get_memory(&storage, source_ref, None, Some("ws-holon"))
        .unwrap()
        .expect("batch command receipt should be retrievable");
    assert_eq!(memory.source_ref, source_ref);
    assert_eq!(memory.metadata["batch_item_index"].as_u64(), Some(2));
    assert_eq!(
        memory.metadata["cmd_preview"].as_str(),
        Some("[omitted: command contains heredoc or inline script]")
    );
    assert!(memory.content.contains(second_command));
    assert!(!memory.content.contains(first_command));
}

#[test]
fn pending_exec_command_batch_item_upsert_resolves_tool_execution_record() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    storage
        .append_brief(&brief_with_workspace(
            "default",
            BriefKind::Result,
            "seed before pending batch command receipt",
            "ws-holon",
        ))
        .unwrap();
    rebuild_memory_index(&storage, Some("ws-holon")).unwrap();

    let first_command = "echo first_pending_batch_1246";
    let second_command = "python - <<'PY'\nprint('pending_batch_receipt_middle_1246')\nPY";
    storage
        .append_tool_execution(&ToolExecutionRecord {
            id: "tool-pending-batch-1246".into(),
            agent_id: "default".into(),
            work_item_id: None,
            turn_index: 0,
            turn_id: None,
            tool_name: "ExecCommandBatch".into(),
            created_at: Utc::now(),
            completed_at: Some(Utc::now()),
            duration_ms: 20,
            authority_class: crate::types::AuthorityClass::OperatorInstruction,
            status: crate::types::ToolExecutionStatus::Success,
            input: json!({
                "items": [
                    {"cmd": first_command},
                    {"cmd": second_command}
                ]
            }),
            output: json!({"completed_count": 2}),
            summary: "ExecCommandBatch completed 2/2 items".into(),
            call_binding: None,
            invocation_surface: None,
        })
        .unwrap();

    let source_ref = "tool_execution:tool-pending-batch-1246:batch_item:2:cmd";
    let pending = || {
        MemoryIndex::open(&storage)
            .unwrap()
            .store
            .pending_sources_for_agent("default")
            .unwrap()
    };
    // A tool execution reaches neither the pending queue nor the runtime outbox.
    assert!(pending()
        .iter()
        .all(|source| source.source_ref != source_ref));
    let outbox = storage
        .runtime_db()
        .unwrap()
        .unwrap()
        .runtime_index_outbox()
        .read_after("default", 0, 10)
        .unwrap();
    assert!(outbox.iter().all(|row| row.source_ref != source_ref));

    refresh_memory_index_bounded(&storage, Some("ws-holon"), 10).unwrap();
    let results = search_memory(
        &storage,
        "pending_batch_receipt_middle_1246",
        10,
        Some("ws-holon"),
        false,
    )
    .unwrap();
    assert!(results.iter().all(|result| result.source_ref != source_ref));
    // MemoryGet resolves the record without an index row.
    let memory = get_memory(&storage, source_ref, None, Some("ws-holon"))
        .unwrap()
        .expect("pending batch command receipt should be retrievable");
    assert!(memory.content.contains(second_command));
    assert!(!memory.content.contains(first_command));
    assert!(pending().is_empty());
}

#[test]
fn command_output_resolves_exec_command_batch_envelope_items() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    storage
            .append_tool_execution(&ToolExecutionRecord {
                id: "tool-batch-output-1246".into(),
                agent_id: "default".into(),
                work_item_id: None,
                turn_index: 0,
                turn_id: None,
                tool_name: "ExecCommandBatch".into(),
                created_at: Utc::now(),
                completed_at: Some(Utc::now()),
                duration_ms: 20,
                authority_class: crate::types::AuthorityClass::OperatorInstruction,
                status: crate::types::ToolExecutionStatus::Success,
                input: json!({
                    "items": [
                        {"cmd": "echo first"},
                        {"cmd": "echo second"}
                    ]
                }),
                output: json!({
                    "envelope": {
                        "result": {
                            "items": [
                                {"result": {"stdout_preview": "first_batch_output_1246\n", "stderr_preview": "", "truncated": false, "artifacts": []}},
                                {"result": {"stdout_preview": "second_batch_output_1246\n", "stderr_preview": "", "truncated": false, "artifacts": []}}
                            ]
                        }
                    }
                }),
                summary: "ExecCommandBatch completed 2/2 items".into(),
                call_binding: None,
                invocation_surface: None,
            })
            .unwrap();

    let memory = get_memory(
        &storage,
        "tool_execution:tool-batch-output-1246:batch_item:2:stdout",
        None,
        Some("ws-holon"),
    )
    .unwrap()
    .expect("batch command output should be retrievable");

    assert!(memory.content.contains("second_batch_output_1246"));
    assert!(!memory.content.contains("first_batch_output_1246"));
}

#[test]
fn command_output_resolves_exec_command_batch_top_level_output() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    storage
            .append_tool_execution(&ToolExecutionRecord {
                id: "tool-batch-top-output-1246".into(),
                agent_id: "default".into(),
                work_item_id: None,
                turn_index: 0,
                turn_id: None,
                tool_name: "ExecCommandBatch".into(),
                created_at: Utc::now(),
                completed_at: Some(Utc::now()),
                duration_ms: 20,
                authority_class: crate::types::AuthorityClass::OperatorInstruction,
                status: crate::types::ToolExecutionStatus::Success,
                input: json!({
                    "items": [
                        {"cmd": "echo first"},
                        {"cmd": "echo second"}
                    ]
                }),
                output: json!({
                    "envelope": {
                        "result": {
                            "completed_count": 2,
                            "item_count": 2,
                            "items": [
                                {"index": 1, "result": {"stdout_preview": "first_batch_top_output_1246\n"}},
                                {"index": 2, "result": {"stdout_preview": "second_batch_top_output_1246\n"}}
                            ]
                        }
                    },
                    "is_error": false
                }),
                summary: "ExecCommandBatch completed 2/2 items".into(),
                call_binding: None,
                invocation_surface: None,
            })
            .unwrap();

    let memory = get_memory(
        &storage,
        "tool_execution:tool-batch-top-output-1246:output",
        None,
        Some("ws-holon"),
    )
    .unwrap()
    .expect("top-level batch output should be retrievable");

    assert!(memory.content.contains("first_batch_top_output_1246"));
    assert!(memory.content.contains("second_batch_top_output_1246"));
    assert!(memory
        .content
        .contains("\"source_type\": \"tool_execution_output\""));
    assert!(get_memory(
        &storage,
        "tool_execution:tool-batch-top-output-1246:stdout",
        None,
        Some("ws-holon"),
    )
    .unwrap()
    .is_none());
}

#[test]
fn command_output_is_retrievable_but_not_search_indexed() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    storage
        .append_tool_execution(&ToolExecutionRecord {
            id: "tool-output-search-1246".into(),
            agent_id: "default".into(),
            work_item_id: None,
            turn_index: 0,
            turn_id: None,
            tool_name: "ExecCommand".into(),
            created_at: Utc::now(),
            completed_at: Some(Utc::now()),
            duration_ms: 10,
            authority_class: crate::types::AuthorityClass::OperatorInstruction,
            status: crate::types::ToolExecutionStatus::Success,
            input: json!({"cmd": "printf searchable_command_input_1246"}),
            output: json!({
                "result": {
                    "stdout_preview": "command_output_only_sentinel_1246\n",
                    "stderr_preview": "",
                    "truncated": false,
                    "artifacts": []
                }
            }),
            summary: "command exited with status 0".into(),
            call_binding: None,
            invocation_surface: None,
        })
        .unwrap();

    let memory = get_memory(
        &storage,
        "tool_execution:tool-output-search-1246:stdout",
        None,
        Some("ws-holon"),
    )
    .unwrap()
    .expect("command output should remain retrievable by explicit source ref");
    assert!(memory.content.contains("command_output_only_sentinel_1246"));

    // Consume pending sources before searching. The background memory indexer
    // normally handles this, but tests run without a runtime loop.
    ensure_memory_index_current(&storage, Some("ws-holon")).unwrap();

    let output_results = search_memory(
        &storage,
        "command_output_only_sentinel_1246",
        10,
        Some("ws-holon"),
        false,
    )
    .unwrap();
    assert!(output_results.is_empty());

    let receipt_results = search_memory(
        &storage,
        "searchable_command_input_1246",
        10,
        Some("ws-holon"),
        false,
    )
    .unwrap();
    assert!(
        receipt_results.is_empty(),
        "command input must not be indexed: {receipt_results:?}"
    );
}

#[test]
fn command_output_indexes_unavailable_batch_item_without_result() {
    let dir = tempdir().unwrap();
    let storage = AppStorage::new_for_agent_for_test(dir.path(), "default").unwrap();
    storage
        .write_agent_for_fixture(&AgentState::new("default"))
        .unwrap();
    storage
        .append_tool_execution(&ToolExecutionRecord {
            id: "tool-batch-unavailable-1246".into(),
            agent_id: "default".into(),
            work_item_id: None,
            turn_index: 0,
            turn_id: None,
            tool_name: "ExecCommandBatch".into(),
            created_at: Utc::now(),
            completed_at: Some(Utc::now()),
            duration_ms: 20,
            authority_class: crate::types::AuthorityClass::OperatorInstruction,
            status: crate::types::ToolExecutionStatus::Success,
            input: json!({"items": [{"cmd": "echo skipped"}]}),
            output: json!({
                "result": {
                    "items": [
                        {"disposition": "skipped"}
                    ]
                }
            }),
            summary: "ExecCommandBatch completed 0/1 items".into(),
            call_binding: None,
            invocation_surface: None,
        })
        .unwrap();

    let memory = get_memory(
        &storage,
        "tool_execution:tool-batch-unavailable-1246:batch_item:1:stdout",
        None,
        Some("ws-holon"),
    )
    .unwrap()
    .expect("unavailable batch command output should still be retrievable");

    assert!(memory
        .content
        .contains("\"availability\": \"output_unavailable\""));
}
