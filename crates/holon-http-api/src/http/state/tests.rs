use super::{
    STATE_BOOTSTRAP_FAILURE_ARTIFACT_ENTRY_LIMIT, STATE_BOOTSTRAP_JSON_ARRAY_LIMIT,
    STATE_BOOTSTRAP_TEXT_PREVIEW_LIMIT, STATE_BOOTSTRAP_TRANSCRIPT_DATA_STRING_LIMIT,
};
use crate::types::{
    FailureArtifact, FailureArtifactCategory, RuntimeFailurePhase, RuntimeFailureSummary, TaskKind,
    TaskRecord, TaskStatus, TodoItem, TodoItemState, TranscriptEntry, TranscriptEntryKind,
    WorkItemRecord, WorkItemState,
};
use serde_json::json;

#[test]
fn workspace_enrichment_selects_only_attached_ids_and_keeps_missing_id_fallback() {
    let directory = tempfile::tempdir().unwrap();
    let db = crate::runtime_db::RuntimeDb::open_and_migrate(
        directory.path().join("runtime.sqlite"),
        directory.path().join("runtime.lock"),
    )
    .unwrap();
    let mut entry =
        crate::types::WorkspaceEntry::new("selected", directory.path().join("selected"), None);
    entry.workspace_alias = Some("selected-alias".into());
    db.workspace_entries().upsert(&entry).unwrap();
    let unrelated =
        crate::types::WorkspaceEntry::new("unrelated", directory.path().join("unrelated"), None);
    db.workspace_entries().upsert(&unrelated).unwrap();
    db.connection()
        .unwrap()
        .execute(
            "UPDATE workspace_entries SET payload_json='{}' WHERE workspace_id=?1",
            [&unrelated.workspace_id],
        )
        .unwrap();
    db.prepare_workspace_context().unwrap();
    let mut agent = crate::types::AgentState::new("workspace-agent");
    agent.attached_workspaces = vec!["selected".into(), "missing".into(), "selected".into()];
    let before = db.reader_pool_stats_for_tests().checkout_attempts;
    let projection = super::state_workspace_snapshot(&agent, &db).unwrap();
    assert_eq!(db.reader_pool_stats_for_tests().checkout_attempts, before);
    assert_eq!(projection.workspaces.len(), 2);
    assert_eq!(
        projection.workspaces[0].workspace_alias.as_deref(),
        Some("selected-alias")
    );
    assert_eq!(projection.workspaces[1].workspace_id, "missing");
    assert!(projection.workspaces[1].workspace_anchor.is_none());
    assert!(projection.workspaces.iter().all(|entry| !entry.is_active));
}

#[test]
fn workspace_enrichment_propagates_scope_failure_but_preserves_ordinary_fallback() {
    use crate::runtime_db::{RuntimeDb, RuntimeDbReadScope};
    use std::time::{Duration, Instant};

    let directory = tempfile::tempdir().unwrap();
    let db = RuntimeDb::open_and_migrate(
        directory.path().join("runtime.sqlite"),
        directory.path().join("runtime.lock"),
    )
    .unwrap();
    let mut agent = crate::types::AgentState::new("workspace-agent");
    agent.attached_workspaces.push("workspace-a".into());
    let failure = super::state_workspace_snapshot(&agent, &db).unwrap_err();
    let diagnostic = failure.state_diagnostic.unwrap();
    assert_eq!(
        (diagnostic.stage, diagnostic.category),
        ("workspace", "db_busy")
    );
    assert_eq!(
        failure.status(),
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(failure.retryable(), Some(true));
    let entry = crate::types::WorkspaceEntry::new(
        "workspace-a",
        directory.path().join("workspace-a"),
        None,
    );
    db.workspace_entries().upsert(&entry).unwrap();
    db.connection()
        .unwrap()
        .execute(
            "UPDATE workspace_entries SET payload_json='{}' WHERE workspace_id=?1",
            [&entry.workspace_id],
        )
        .unwrap();
    db.prepare_workspace_context().unwrap();
    let healthy = super::state_workspace_snapshot(&agent, &db).unwrap();
    assert_eq!(healthy.workspaces.len(), 1);
    assert!(healthy.workspaces[0].workspace_anchor.is_none());
    let scope = RuntimeDbReadScope::new(Instant::now() + Duration::from_secs(30));
    let scoped = db.with_read_scope(scope.clone());
    // Cancellation happens after earlier state phases, at workspace enrichment.
    scope.cancel();
    let failure = super::state_workspace_snapshot(&agent, &scoped).unwrap_err();
    let diagnostic = failure.state_diagnostic.unwrap();
    assert_eq!(
        (diagnostic.stage, diagnostic.category),
        ("read_scope", "db_busy")
    );
    assert_eq!(
        failure.status(),
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(failure.retryable(), Some(true));
    db.connection()
        .unwrap()
        .execute_batch("DROP TABLE workspace_entries")
        .unwrap();
    let fallback = super::state_workspace_snapshot(&agent, &db).unwrap();
    assert_eq!(fallback.workspaces.len(), 1);
    let expired = db.with_read_scope(RuntimeDbReadScope::new(
        Instant::now() - Duration::from_secs(1),
    ));
    let failure = super::state_workspace_snapshot(&agent, &expired).unwrap_err();
    assert_eq!(
        failure.status(),
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(failure.retryable(), Some(true));
}

#[test]
fn state_bootstrap_omits_task_detail_and_slims_transcript_data() {
    let now = chrono::Utc::now();
    let task = TaskRecord {
        id: "task-1".into(),
        agent_id: "default".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: None,
        summary: Some("large task".into()),
        detail: Some(json!({
            "cmd": "printf test",
            "output_path": "/tmp/output.log",
            "output_summary": "x".repeat(STATE_BOOTSTRAP_TEXT_PREVIEW_LIMIT + 64),
            "lines": (0..(STATE_BOOTSTRAP_JSON_ARRAY_LIMIT + 10)).collect::<Vec<_>>()
        })),
        recovery: None,
    };
    let slimmed = crate::http_dto::SlimTaskDto::from(task);
    let value = serde_json::to_value(slimmed).expect("serialize slim task");
    assert!(value.get("detail").is_none());
    assert!(value.get("recovery").is_none());

    let entry = TranscriptEntry {
        id: "entry-1".into(),
        transcript_seq: None,
        agent_id: "default".into(),
        created_at: now,
        kind: TranscriptEntryKind::ToolResults,
        round: Some(1),
        related_message_id: None,
        stop_reason: None,
        input_tokens: None,
        output_tokens: None,
        data: json!({"content": "y".repeat(STATE_BOOTSTRAP_TRANSCRIPT_DATA_STRING_LIMIT + 64)}),
    };
    let slimmed_entry = super::slim_state_transcript_entry(entry);
    assert!(
        slimmed_entry.data["content"]
            .as_str()
            .expect("content")
            .chars()
            .count()
            <= STATE_BOOTSTRAP_TRANSCRIPT_DATA_STRING_LIMIT
    );
}

#[test]
fn state_bootstrap_slims_work_item_records() {
    let mut item = WorkItemRecord::new(
        "default",
        "x".repeat(STATE_BOOTSTRAP_TEXT_PREVIEW_LIMIT + 64),
        WorkItemState::Open,
    );
    item.todo_list = vec![TodoItem {
        text: "large todo".into(),
        state: TodoItemState::InProgress,
    }];
    item.blocked_by = Some("b".repeat(STATE_BOOTSTRAP_TEXT_PREVIEW_LIMIT + 64));
    item.result_summary = Some("r".repeat(STATE_BOOTSTRAP_TEXT_PREVIEW_LIMIT + 64));

    let projection = crate::work_item_scheduling::derive_work_item_scheduling(
        crate::work_item_scheduling::WorkItemSchedulingFacts {
            work_item: &item,
            is_current: false,
            is_yielded: false,
            active_wait_conditions: &[],
            trigger_delivery_by_id: &std::collections::BTreeMap::new(),
        },
    );
    let mut expected = crate::http_dto::SlimWorkItemDto::from(projection.clone());
    assert_eq!(
        serde_json::to_value(crate::http_dto::SlimWorkItemDto::from(&projection)).unwrap(),
        serde_json::to_value(&expected).unwrap()
    );
    let slimmed = super::slim_state_work_item_dto(&projection).unwrap();
    expected.objective = super::truncate_state_bootstrap_string(
        &expected.objective,
        STATE_BOOTSTRAP_TEXT_PREVIEW_LIMIT,
    );
    expected.blocked_by = expected.blocked_by.map(|text| {
        super::truncate_state_bootstrap_string(&text, STATE_BOOTSTRAP_TEXT_PREVIEW_LIMIT)
    });
    expected.result_summary = expected.result_summary.map(|text| {
        super::truncate_state_bootstrap_string(&text, STATE_BOOTSTRAP_TEXT_PREVIEW_LIMIT)
    });

    assert!(slimmed.objective.chars().count() <= STATE_BOOTSTRAP_TEXT_PREVIEW_LIMIT);
    let value = serde_json::to_value(&slimmed).expect("serialize slim work item");
    assert_eq!(value, serde_json::to_value(expected).unwrap());
    assert!(value.get("todo_list").is_none());
    assert!(value.get("work_refs").is_none());
    assert!(value.get("plan_artifact").is_none());
    assert!(
        slimmed
            .blocked_by
            .as_deref()
            .expect("blocker")
            .chars()
            .count()
            <= STATE_BOOTSTRAP_TEXT_PREVIEW_LIMIT
    );
    assert!(
        slimmed
            .result_summary
            .as_deref()
            .expect("result")
            .chars()
            .count()
            <= STATE_BOOTSTRAP_TEXT_PREVIEW_LIMIT
    );
}

#[test]
fn state_bootstrap_preserves_and_slims_last_runtime_failure() {
    let long_text = "x".repeat(STATE_BOOTSTRAP_TEXT_PREVIEW_LIMIT + 64);
    let failure = RuntimeFailureSummary {
        occurred_at: chrono::Utc::now(),
        summary: "s".repeat(STATE_BOOTSTRAP_TEXT_PREVIEW_LIMIT + 64),
        phase: RuntimeFailurePhase::RuntimeTurn,
        detail_hint: Some("d".repeat(STATE_BOOTSTRAP_TEXT_PREVIEW_LIMIT + 64)),
        failure_artifact: Some(FailureArtifact {
            category: FailureArtifactCategory::Transport,
            kind: long_text.clone(),
            summary: long_text.clone(),
            domain: Some(crate::runtime_error::RuntimeErrorDomain::Provider),
            retryable: Some(true),
            recovery_hint: Some(long_text.clone()),
            provider: Some(long_text.clone()),
            model_ref: Some(long_text.clone()),
            status: Some(500),
            task_id: Some(long_text.clone()),
            exit_status: None,
            source_chain: (0..STATE_BOOTSTRAP_FAILURE_ARTIFACT_ENTRY_LIMIT + 4)
                .map(|_| long_text.clone())
                .collect(),
            context: Box::new(crate::runtime_error::RuntimeErrorContext {
                message_id: Some(long_text.clone()),
                turn_id: Some(long_text.clone()),
                run_id: Some(long_text.clone()),
                work_item_id: Some(long_text.clone()),
                tool_execution_id: Some(long_text.clone()),
                task_id: Some(long_text.clone()),
                correlation_id: Some(long_text.clone()),
                causation_id: Some(long_text.clone()),
                provider: Some(long_text.clone()),
                model_ref: Some(long_text.clone()),
            }),
            metadata: (0..STATE_BOOTSTRAP_FAILURE_ARTIFACT_ENTRY_LIMIT + 4)
                .map(|index| (format!("{index}-{long_text}"), long_text.clone()))
                .collect(),
        }),
        daemon_pid: None,
    };

    let slimmed = super::slim_state_runtime_failure(failure);

    assert!(slimmed.summary.chars().count() <= STATE_BOOTSTRAP_TEXT_PREVIEW_LIMIT);
    assert!(
        slimmed
            .detail_hint
            .as_deref()
            .expect("detail hint")
            .chars()
            .count()
            <= STATE_BOOTSTRAP_TEXT_PREVIEW_LIMIT
    );
    let artifact = slimmed.failure_artifact.expect("failure artifact");
    for text in [
        artifact.kind.as_str(),
        artifact.summary.as_str(),
        artifact.recovery_hint.as_deref().expect("recovery hint"),
        artifact.provider.as_deref().expect("provider"),
        artifact.model_ref.as_deref().expect("model ref"),
        artifact.task_id.as_deref().expect("task id"),
    ] {
        assert!(text.chars().count() <= STATE_BOOTSTRAP_TEXT_PREVIEW_LIMIT);
    }
    for text in [
        artifact.context.message_id.as_deref().expect("message id"),
        artifact.context.turn_id.as_deref().expect("turn id"),
        artifact.context.run_id.as_deref().expect("run id"),
        artifact
            .context
            .work_item_id
            .as_deref()
            .expect("work item id"),
        artifact
            .context
            .tool_execution_id
            .as_deref()
            .expect("tool execution id"),
        artifact
            .context
            .task_id
            .as_deref()
            .expect("context task id"),
        artifact
            .context
            .correlation_id
            .as_deref()
            .expect("correlation id"),
        artifact
            .context
            .causation_id
            .as_deref()
            .expect("causation id"),
        artifact
            .context
            .provider
            .as_deref()
            .expect("context provider"),
        artifact
            .context
            .model_ref
            .as_deref()
            .expect("context model ref"),
    ] {
        assert!(text.chars().count() <= STATE_BOOTSTRAP_TEXT_PREVIEW_LIMIT);
    }
    assert_eq!(
        artifact.source_chain.len(),
        STATE_BOOTSTRAP_FAILURE_ARTIFACT_ENTRY_LIMIT
    );
    assert!(artifact
        .source_chain
        .iter()
        .all(|text| text.chars().count() <= STATE_BOOTSTRAP_TEXT_PREVIEW_LIMIT));
    assert_eq!(
        artifact.metadata.len(),
        STATE_BOOTSTRAP_FAILURE_ARTIFACT_ENTRY_LIMIT
    );
    assert!(artifact.metadata.iter().all(|(key, value)| {
        key.chars().count() <= STATE_BOOTSTRAP_TEXT_PREVIEW_LIMIT
            && value.chars().count() <= STATE_BOOTSTRAP_TEXT_PREVIEW_LIMIT
    }));
}

#[test]
fn state_bootstrap_preserves_idle_recovery_predicate_and_processing_states() {
    let mut metadata = std::collections::BTreeMap::from([
        ("predicate".to_string(), "activation_mismatch".to_string()),
        ("field".into(), "batch.activation_id".into()),
        ("recovery_disposition".into(), "rejected".into()),
        ("queue_status".into(), "aborted".into()),
        ("turn_status".into(), "aborted".into()),
        ("attempt_status".into(), "interrupted".into()),
        ("source_turn_id".into(), "turn_abc".into()),
    ]);
    for index in 0..32 {
        metadata.insert(format!("a-generic-{index}"), "generic".into());
    }
    let artifact: FailureArtifact = serde_json::from_value(serde_json::json!({
        "category": "runtime",
        "kind": "idle_input_recovery_activation_mismatch",
        "summary": "Recovery rejected",
        "context": {},
        "metadata": metadata,
    }))
    .unwrap();
    let slim = super::slim_state_failure_artifact(artifact);
    assert_eq!(
        slim.metadata.len(),
        STATE_BOOTSTRAP_FAILURE_ARTIFACT_ENTRY_LIMIT
    );
    for key in [
        "predicate",
        "field",
        "recovery_disposition",
        "queue_status",
        "turn_status",
        "attempt_status",
        "source_turn_id",
    ] {
        assert_eq!(slim.metadata[key], metadata[key]);
    }
}

#[test]
fn state_bootstrap_string_truncation_preserves_total_budget() {
    assert_eq!(super::truncate_state_bootstrap_string("abcdef", 0), "");
    assert_eq!(super::truncate_state_bootstrap_string("abcdef", 2), "ab");
    assert_eq!(
        super::truncate_state_bootstrap_string("abcdef", 6),
        "abcdef"
    );
    assert_eq!(
        super::truncate_state_bootstrap_string("abcdefg", 6),
        "abc..."
    );
    assert_eq!(
        super::truncate_state_bootstrap_string("你好世界", 3),
        "你好世"
    );
    assert_eq!(
        super::truncate_state_bootstrap_string("你好世界a", 4),
        "你..."
    );
}

// ── build_worktree_info tests ──

use crate::types::{WorkspaceProjectionMetadata, WorktreeInfo, WorktreeSession};
use std::path::PathBuf;

#[test]
fn build_worktree_info_merges_metadata_and_session() {
    let managed = WorkspaceProjectionMetadata::ManagedWorktree(
        crate::types::ManagedWorktreeProjectionMetadata {
            original_cwd: PathBuf::from("/tmp/project"),
            original_branch: "main".into(),
            worktree_path: PathBuf::from("/tmp/project/.worktrees/feature"),
            worktree_branch: "feature".into(),
        },
    );
    let existing = WorkspaceProjectionMetadata::ExistingGitWorktree(
        crate::types::ExistingGitWorktreeProjectionMetadata {
            worktree_root: PathBuf::from("/tmp/existing-wt"),
        },
    );
    let session = WorktreeSession {
        original_cwd: PathBuf::from("/tmp/project"),
        original_branch: "main".into(),
        worktree_path: PathBuf::from("/tmp/project/.worktrees/dev"),
        worktree_branch: "dev".into(),
    };

    for (case, metadata, session, expected) in [
        (
            "managed_with_session",
            Some(&managed),
            Some(&session),
            Some(WorktreeInfo {
                branch: Some("feature".into()),
                path: Some("/tmp/project/.worktrees/feature".into()),
                original_branch: Some("main".into()),
                original_cwd: Some("/tmp/project".into()),
            }),
        ),
        (
            "existing_git_worktree_without_session",
            Some(&existing),
            None,
            Some(WorktreeInfo {
                branch: None,
                path: Some("/tmp/existing-wt".into()),
                original_branch: None,
                original_cwd: None,
            }),
        ),
        (
            "session_only_fallback",
            None,
            Some(&session),
            Some(WorktreeInfo {
                branch: Some("dev".into()),
                path: Some("/tmp/project/.worktrees/dev".into()),
                original_branch: Some("main".into()),
                original_cwd: Some("/tmp/project".into()),
            }),
        ),
        ("absent_metadata_and_session", None, None, None),
    ] {
        assert_eq!(
            super::build_worktree_info(metadata, session),
            expected,
            "case={case}"
        );
    }
}
