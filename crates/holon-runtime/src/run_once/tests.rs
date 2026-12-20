use std::{path::Path, sync::Arc};

use chrono::Utc;
use serde_json::json;
use tempfile::tempdir;

use crate::{
    context::ContextConfig,
    provider::test_support::ScriptedAgentProvider,
    runtime::InitialWorkspaceBinding,
    types::{AuditEvent, TaskKind},
};

use super::*;

fn test_runtime(data_dir: &Path) -> Result<RuntimeHandle> {
    RuntimeHandle::new(
        "default",
        data_dir.to_path_buf(),
        InitialWorkspaceBinding::Detached,
        "http://localhost".into(),
        Arc::new(ScriptedAgentProvider::new(Vec::new())),
        "default".into(),
        ContextConfig::default(),
    )
}

#[tokio::test]
async fn run_terminal_status_preserves_pending_scheduler_wake() -> Result<()> {
    let dir = tempdir()?;
    let runtime = test_runtime(dir.path())?;
    let hint = crate::types::PendingWakeHint {
        reason: "task_result".into(),
        description: None,
        source: Some("run_once_test".into()),
        scope: None,
        external_trigger_id: None,
        resource: None,
        body: None,
        content_type: None,
        correlation_id: None,
        causation_id: None,
        created_at: Utc::now(),
    };
    runtime
        .update_agent_state(|state| {
            state.pending_wake_hint = Some(hint.clone());
            Ok(())
        })
        .await?;

    assert!(runtime.current_closure().await?.is_none());
    assert_eq!(
        run_terminal_status(&runtime).await?,
        (RunFinalStatus::Completed, None)
    );
    assert_eq!(runtime.agent_state().await?.pending_wake_hint, Some(hint));
    Ok(())
}

#[test]
fn render_text_uses_compact_model_labels_without_changing_response_identity() {
    let requested_model = ModelRouteRef::parse("openai@default/gpt-5.4").unwrap();
    let active_model = ModelRouteRef::parse("volcengine@plan/glm-5.2").unwrap();
    let response = RunOnceResponse {
        agent_id: "default".into(),
        final_status: RunFinalStatus::Completed,
        waiting_reason: None,
        final_text: String::new(),
        raw_final_text: None,
        sleep_reason: None,
        failure_artifact: None,
        tasks: Vec::new(),
        message_count: 0,
        changed_files: Vec::new(),
        token_usage: TokenUsage::new(0, 0),
        input_tokens: 0,
        output_tokens: 0,
        provider_cache_usage: None,
        requested_model: Some(requested_model.clone()),
        active_model: Some(active_model.clone()),
        fallback_active: true,
        model_rounds: 0,
        tool_calls: 0,
        shell_commands: 0,
        exec_command_items: 0,
        batched_exec_command_items: 0,
        _task_retention: None,
    };

    assert_eq!(
        response.render_text(),
        "Model: volcengine@plan/glm-5.2 (requested openai/gpt-5.4)"
    );
    assert_eq!(
        response.requested_model.unwrap().as_string(),
        "openai@default/gpt-5.4"
    );
    assert_eq!(
        response.active_model.unwrap().as_string(),
        "volcengine@plan/glm-5.2"
    );
}

#[tokio::test]
async fn poll_view_keeps_runtime_error_visible_after_many_events() -> Result<()> {
    let dir = tempdir()?;
    let runtime = test_runtime(dir.path())?;
    let (_, task_session) = runtime.begin_task_birth_session().await?;
    let baseline = RunBaseline {
        task_session: Some(task_session),
        ..Default::default()
    };

    runtime
        .append_audit_event("runtime_error", json!({}))
        .await?;
    for index in 0..129 {
        runtime
            .append_audit_event("state_changed", json!({ "index": index }))
            .await?;
    }

    let view = collect_run_poll_view(&runtime, &baseline, runtime.poll_activity_marker()?).await?;

    assert!(view.runtime_error);
    Ok(())
}

#[tokio::test]
async fn poll_view_keeps_early_task_ids_visible_after_many_task_updates() -> Result<()> {
    let dir = tempdir()?;
    let runtime = test_runtime(dir.path())?;
    let (_, task_session) = runtime.begin_task_birth_session().await?;
    let baseline = RunBaseline {
        task_session: Some(task_session),
        ..Default::default()
    };

    crate::runtime::tests::support::persist_task_transition(
        &runtime,
        &task_record("early-task"),
        "task_running",
    )
    .await?;
    for index in 0..129 {
        crate::runtime::tests::support::persist_task_transition(
            &runtime,
            &task_record(format!("later-task-{index}")),
            "task_running",
        )
        .await?;
    }

    let view = collect_run_poll_view(&runtime, &baseline, runtime.poll_activity_marker()?).await?;

    assert!(view.new_task_ids.iter().any(|id| id == "early-task"));
    Ok(())
}

fn task_record(id: impl Into<String>) -> TaskRecord {
    TaskRecord {
        id: id.into(),
        agent_id: "default".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: None,
        recovery: None,
    }
}

#[test]
fn extract_patch_files_includes_move_source_and_destination() {
    let files = extract_patch_files(
            "diff --git a/src/old.rs b/src/new.rs\nrename from src/old.rs\nrename to src/new.rs\n--- a/src/old.rs\n+++ b/src/new.rs\n@@ -1,1 +1,1 @@\n-old\n+new\n",
        );
    assert_eq!(files, vec!["src/old.rs", "src/new.rs"]);
}

#[test]
fn changed_files_from_tools_prefers_patch_input_and_normalizes_paths() {
    let workspace_root = Path::new("/tmp/workspace");
    let tool = ToolExecutionRecord {
        id: "tool-1".into(),
        agent_id: "default".into(),
        work_item_id: None,
        turn_index: 0,
        turn_id: None,
        tool_name: "ApplyPatch".into(),
        created_at: Utc::now(),
        completed_at: None,
        duration_ms: 0,
        authority_class: AuthorityClass::OperatorInstruction,
        status: ToolExecutionStatus::Success,
        input: json!({
            "patch": "diff --git a/notes/result.txt b/notes/final.txt\nrename from notes/result.txt\nrename to notes/final.txt\n--- a/notes/result.txt\n+++ b/notes/final.txt\n@@ -1,1 +1,1 @@\n-old\n+new\n"
        }),
        output: json!({
            "envelope": {
                "result": {
                    "changed_paths": [
                        "/tmp/workspace/notes/result.txt",
                        "/tmp/workspace/notes/final.txt"
                    ]
                }
            }
        }),
        summary: "patched".into(),
        call_binding: None,
        invocation_surface: None,
    };

    let changed = changed_files_from_tools(&[tool], workspace_root);
    assert_eq!(changed, vec!["notes/result.txt", "notes/final.txt"]);
}

#[test]
fn exec_command_task_id_reads_promoted_task_handle() {
    let tool = ToolExecutionRecord {
        id: "tool-command".into(),
        agent_id: "default".into(),
        work_item_id: None,
        turn_index: 0,
        turn_id: None,
        tool_name: "ExecCommand".into(),
        created_at: Utc::now(),
        completed_at: None,
        duration_ms: 0,
        authority_class: AuthorityClass::OperatorInstruction,
        status: ToolExecutionStatus::Success,
        input: json!({}),
        output: json!({
            "envelope": {
                "result": {
                    "disposition": "promoted_to_task",
                    "task_handle": {
                        "task_id": "task-promoted",
                        "kind": "command_task",
                        "status": "running"
                    }
                }
            }
        }),
        summary: "command promoted".into(),
        call_binding: None,
        invocation_surface: None,
    };

    assert_eq!(
        run_tool_task_id(
            &crate::runtime::resident_input_evidence::project_tool_record(&tool).unwrap()
        ),
        Some("task-promoted")
    );
}

#[test]
fn exec_command_task_id_reads_current_result_shape() {
    let tool = ToolExecutionRecord {
        id: "tool-command".into(),
        agent_id: "default".into(),
        work_item_id: None,
        turn_index: 0,
        turn_id: None,
        tool_name: "ExecCommand".into(),
        created_at: Utc::now(),
        completed_at: None,
        duration_ms: 0,
        authority_class: AuthorityClass::OperatorInstruction,
        status: ToolExecutionStatus::Success,
        input: json!({}),
        output: json!({
            "result": {
                "disposition": "promoted_to_task",
                "task_handle": {
                    "task_id": "task-promoted",
                    "kind": "command_task",
                    "status": "running"
                }
            }
        }),
        summary: "command promoted".into(),
        call_binding: None,
        invocation_surface: None,
    };

    assert_eq!(
        run_tool_task_id(
            &crate::runtime::resident_input_evidence::project_tool_record(&tool).unwrap()
        ),
        Some("task-promoted")
    );
}

#[test]
fn exec_command_event_task_id_reads_tool_executed_task_handle() {
    let event = AuditEvent::legacy(
        "tool_executed",
        json!({
            "tool_name": "ExecCommand",
            "status": "success",
            "task_handle": {
                "task_id": "task-promoted",
                "task_kind": "command_task",
                "status": "running"
            }
        }),
    );

    assert_eq!(exec_command_event_task_id(&event), Some("task-promoted"));
}

#[test]
fn batched_exec_command_items_counts_batch_result_items() {
    let tool = ToolExecutionRecord {
        id: "tool-batch".into(),
        agent_id: "default".into(),
        work_item_id: None,
        turn_index: 0,
        turn_id: None,
        tool_name: "ExecCommandBatch".into(),
        created_at: Utc::now(),
        completed_at: None,
        duration_ms: 0,
        authority_class: AuthorityClass::OperatorInstruction,
        status: ToolExecutionStatus::Success,
        input: json!({}),
        output: json!({
            "envelope": {
                "result": {
                    "item_count": 4,
                    "completed_count": 2,
                    "failed_count": 1,
                    "rejected_count": 1,
                    "skipped_count": 0
                }
            }
        }),
        summary: "batch".into(),
        call_binding: None,
        invocation_surface: None,
    };

    assert_eq!(batched_exec_command_items(&[tool]), 3);
}

#[test]
fn aggregate_provider_cache_usage_sums_round_cache_tokens() {
    let events = vec![
        AuditEvent::legacy(
            "provider_round_completed",
            json!({
                "provider_cache_usage": {
                    "read_input_tokens": 300,
                    "creation_input_tokens": 100
                }
            }),
        ),
        AuditEvent::legacy(
            "provider_round_completed",
            json!({
                "provider_cache_usage": {
                    "read_input_tokens": 200,
                    "creation_input_tokens": 400
                }
            }),
        ),
        AuditEvent::legacy("state_changed", json!({})),
    ];

    let usage = aggregate_provider_cache_usage(&events).expect("cache usage");

    assert_eq!(usage.read_input_tokens, 500);
    assert_eq!(usage.creation_input_tokens, 500);
    assert_eq!(usage.cacheable_input_tokens, 1000);
    assert_eq!(usage.hit_rate, Some(0.5));
}
