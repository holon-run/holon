//! Collect references from tool records that belong to the current WorkItem and Turn.

pub use holon_domain::work_item::{merge_work_refs, MAX_ACTIVE_WORK_REFS};
pub use holon_tools::work_item_refs::{extract_tool_refs, message_work_refs};

use crate::types::{ToolExecutionRecord, WorkItemRef};

pub fn current_turn_tool_refs(
    tools: &[ToolExecutionRecord],
    current_turn_id: Option<&str>,
    current_turn_index: u64,
    current_work_item_id: &str,
) -> Vec<WorkItemRef> {
    let mut refs = Vec::new();
    for tool in tools {
        if !tool_belongs_to_current_turn(tool, current_turn_id, current_turn_index) {
            continue;
        }
        if tool
            .work_item_id
            .as_deref()
            .is_some_and(|id| id != current_work_item_id)
        {
            continue;
        }
        refs.extend(extract_tool_refs(tool));
    }
    refs
}

fn tool_belongs_to_current_turn(
    tool: &ToolExecutionRecord,
    current_turn_id: Option<&str>,
    current_turn_index: u64,
) -> bool {
    if let Some(turn_id) = current_turn_id {
        return tool.turn_id.as_deref() == Some(turn_id);
    }
    tool.turn_index == current_turn_index.max(1)
}
