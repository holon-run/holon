use serde_json::json;

use super::tool_result_summary;
use crate::tool::{ToolError, ToolResult};

#[test]
fn result_summary_falls_back_to_completed_instead_of_the_tool_name() {
    let result = ToolResult::success(
        "GetAgent",
        json!({
            "profile": {"name": "default"},
            "active_tasks": [{"id": "task-1"}]
        }),
        None,
    );
    assert_eq!(tool_result_summary(&result.envelope), "completed");

    let error = ToolResult::error("ExecCommand", ToolError::new("failure", "command exploded"));
    assert_eq!(tool_result_summary(&error.envelope), "command exploded");
}

#[test]
fn result_summary_uses_tool_specific_result_fields() {
    let result = ToolResult::success(
        "ExecCommand",
        json!({
            "disposition": "completed",
            "exit_status": 2,
            "truncated": false
        }),
        None,
    );
    assert_eq!(
        tool_result_summary(&result.envelope),
        "completed exit_status=2 truncated=false"
    );
}

#[test]
fn view_image_result_summary_trims_observation_text() {
    let result = ToolResult::success(
        "ViewImage",
        json!({
            "visual_reference": {
                "id": "image-1",
                "mime": "image/png"
            },
            "observation": {
                "schema": "visual_observation.v1",
                "prompt": "  inspect this  ",
                "summary": "  a diagram  ",
                "ocr": [{"text": "  label  "}]
            }
        }),
        None,
    );

    assert_eq!(
        tool_result_summary(&result.envelope),
        concat!(
            "visual_observation schema=visual_observation.v1 ",
            "ref=image-1 mime=image/png prompt=\"inspect this\" ",
            "summary=\"a diagram\" ocr=[label]"
        )
    );
}

#[test]
fn work_item_mutation_and_pick_summaries_preserve_id_and_objective() {
    let created = ToolResult::success(
        "CreateWorkItem",
        json!({
            "work_item": {
                "id": "work_pr_5719",
                "objective": "Review & merge\nholon-run/holon PR #5719: fix quota incidents",
                "state": "open",
                "plan_status": "ready",
                "is_current": false
            }
        }),
        None,
    );
    assert_eq!(
        tool_result_summary(&created.envelope),
        "id=work_pr_5719 state=open plan_status=ready objective=\"Review & merge holon-run/holon PR #5719: fix quota incidents\""
    );

    let picked = ToolResult::success(
        "PickWorkItem",
        json!({
            "current_work_item_id": "work_pr_5719",
            "terminal_transition": false,
            "current_work_item": {
                "id": "work_pr_5719",
                "objective": "Review & merge holon-run/holon PR #5719: fix quota incidents",
                "state": "Open",
                "plan_status": "Ready"
            }
        }),
        Some("Selected work item work_pr_5719; terminal_transition=false.".into()),
    );
    assert_eq!(
        tool_result_summary(&picked.envelope),
        "selected id=work_pr_5719 state=open plan_status=ready terminal_transition=false objective=\"Review & merge holon-run/holon PR #5719: fix quota incidents\""
    );

    let completed = ToolResult::success(
        "CompleteWorkItem",
        json!({
            "completed_transition": true,
            "continuation_resumed": {
                "active_work_item_id": "work_prev_1"
            },
            "work_item": {
                "id": "work_pr_5719",
                "objective": "Review & merge holon-run/holon PR #5719: fix quota incidents",
                "state": "completed",
                "plan_status": "ready"
            }
        }),
        None,
    );
    assert_eq!(
        tool_result_summary(&completed.envelope),
        "id=work_pr_5719 state=completed resumed_id=work_prev_1 objective=\"Review & merge holon-run/holon PR #5719: fix quota incidents\""
    );
}
