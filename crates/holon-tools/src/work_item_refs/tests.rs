use chrono::Utc;
use serde_json::json;

use super::*;
use holon_domain::{AuthorityClass, ToolExecutionStatus};

fn tool(id: &str, name: &str, input: Value) -> ToolExecutionRecord {
    ToolExecutionRecord {
        id: id.to_string(),
        agent_id: "default".into(),
        tool_name: name.into(),
        input,
        status: ToolExecutionStatus::Success,
        output: Value::Null,
        summary: String::new(),
        created_at: Utc::now(),
        completed_at: None,
        duration_ms: 0,
        authority_class: AuthorityClass::RuntimeInstruction,
        turn_index: 1,
        turn_id: Some("turn-1".into()),
        work_item_id: Some("work-1".into()),
        call_binding: None,
        invocation_surface: None,
    }
}

#[test]
fn apply_patch_extracts_file_refs() {
    let refs = extract_tool_refs(&tool(
        "tool-patch",
        "ApplyPatch",
        json!({
            "patch": "--- a/src/old.rs\n+++ b/src/new.rs\n@@\n-old\n+new"
        }),
    ));

    assert!(refs
        .iter()
        .any(|work_ref| work_ref.kind == WorkItemRefKind::File && work_ref.ref_id == "src/old.rs"));
    assert!(refs
        .iter()
        .any(|work_ref| work_ref.kind == WorkItemRefKind::File && work_ref.ref_id == "src/new.rs"));
}

#[test]
fn github_refs_are_conservative() {
    let refs = extract_github_refs(
        "gh issue view 1662 --repo holon-run/holon",
        "test",
        Some("tool_execution:tool-1:cmd".into()),
    );
    assert_eq!(refs[0].kind, WorkItemRefKind::Issue);
    assert_eq!(refs[0].ref_id, "github:holon-run/holon#1662");

    let ambiguous = extract_github_refs("see #1662", "test", None);
    assert!(ambiguous.is_empty());
}
