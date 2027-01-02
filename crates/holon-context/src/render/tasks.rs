//! Prompt text for the bounded active Task window.
use super::sanitize_inline;
use holon_domain::{
    is_active_task_status, tool_names as tn, ChildSupervisionProjection, CommandTaskStatusSnapshot,
    TaskRecord, ToolSpec,
};
use holon_system::utf8::truncate_text;

pub const ACTIVE_TASKS_CONTEXT_LIMIT: usize = 5;
const ACTIVE_TASK_SUMMARY_CHAR_BUDGET: usize = 240;
const ACTIVE_TASK_CMD_PREVIEW_CHAR_BUDGET: usize = 240;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TaskInspectionSurface {
    #[default]
    NativeTools,
    HolonCli,
}

impl TaskInspectionSurface {
    pub fn from_available_tools(available_tools: &[ToolSpec]) -> Self {
        let has_exec_command = available_tools
            .iter()
            .any(|tool| tool.name == tn::EXEC_COMMAND);
        let has_native_task_tools = available_tools
            .iter()
            .any(|tool| matches!(tool.name.as_str(), tn::LIST_TASKS | tn::TASK_STATUS));
        if has_exec_command && !has_native_task_tools {
            Self::HolonCli
        } else {
            Self::NativeTools
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RenderedActiveTaskEvidence {
    pub start_byte: usize,
    pub task_id: String,
    pub work_item_id: Option<String>,
    pub work_item_ref_start_byte: Option<usize>,
}

pub fn render_active_tasks(
    tasks: &[TaskRecord],
    total_count: usize,
    surface: TaskInspectionSurface,
    redacted_command_preview: fn(&str) -> String,
) -> String {
    render_active_tasks_with_evidence(tasks, total_count, surface, redacted_command_preview).0
}

pub(crate) fn render_active_tasks_with_evidence(
    tasks: &[TaskRecord],
    total_count: usize,
    surface: TaskInspectionSurface,
    redacted_command_preview: fn(&str) -> String,
) -> (String, Vec<RenderedActiveTaskEvidence>) {
    let list_hint = match surface {
        TaskInspectionSurface::NativeTools => "ListTasks",
        TaskInspectionSurface::HolonCli => "holon task list",
    };
    let mut lines = vec![format!(
        "Active managed tasks (bounded to {ACTIVE_TASKS_CONTEXT_LIMIT}; use {list_hint} for the full list):"
    )];
    let mut rendered_bytes = lines[0].len();
    let mut evidence = Vec::new();

    for task in tasks
        .iter()
        .filter(|task| is_active_task_status(&task.status))
    {
        let start_byte = rendered_bytes + 1;
        let line_count_before = lines.len();
        let mut work_item_ref_line_idx = None;
        let task_id = sanitize_inline(&task.id);
        lines.push(format!("- task_id: {task_id}"));
        lines.push(format!("  task_ref: task:{task_id}"));
        lines.push(format!("  kind: {}", sanitize_inline(task.kind.as_str())));
        if let Some(summary) = task
            .summary
            .as_deref()
            .filter(|summary| !summary.trim().is_empty())
        {
            lines.push(format!(
                "  summary: {}",
                sanitize_inline(&truncate_text(summary, ACTIVE_TASK_SUMMARY_CHAR_BUDGET))
            ));
        }
        if let Some(work_item_id) = task.effective_work_item_id() {
            work_item_ref_line_idx = Some(lines.len());
            lines.push(format!(
                "  associated_work_item: {}",
                sanitize_inline(work_item_id)
            ));
        }

        if let Some(command) = CommandTaskStatusSnapshot::from_task_record(task) {
            lines.push("  command:".to_string());
            render_active_task_command(&mut lines, &command, redacted_command_preview);
        }

        if let Some(child) = ChildSupervisionProjection::from_task_record(task) {
            lines.push("  child_agent:".to_string());
            lines.push(format!(
                "    child_agent_id: {}",
                sanitize_inline(&child.child_agent_id)
            ));
            if let Some(workspace_mode) = child.workspace_mode {
                lines.push(format!(
                    "    workspace_mode: {}",
                    sanitize_inline(workspace_mode.label())
                ));
            }
            lines.push(format!(
                "    followup_target: {}",
                sanitize_inline(&child.followup_target)
            ));
            lines.push(format!(
                "    cleanup_owner: {}",
                sanitize_inline(&child.cleanup_owner)
            ));
            if let Some(worktree) = child.worktree {
                if let Some(path) = worktree.worktree_path {
                    lines.push(format!("    worktree_path: {}", sanitize_inline(&path)));
                }
            }
        }

        lines.push("  retrieval:".to_string());
        match surface {
            TaskInspectionSurface::NativeTools => {
                lines.push(format!(
                    "    status: use TaskStatus({}) for lifecycle details",
                    task_id
                ));
            }
            TaskInspectionSurface::HolonCli => {
                lines.push(format!(
                    "    status: use holon task status {} for lifecycle details",
                    task_id
                ));
            }
        }
        lines.push("    output: boundedly read only runtime-confirmed command files when available; observe agent progress with bounded holon tail --agent; neither is task completion".to_string());
        lines.push(format!(
            "    completion: use WaitFor(wake=task_result, resource={}) and result re-entry when only completion remains",
            task_id
        ));

        let mut work_item_ref_start_byte = None;
        for (offset, added) in lines[line_count_before..].iter().enumerate() {
            let line_start = rendered_bytes + 1;
            if work_item_ref_line_idx == Some(line_count_before + offset) {
                work_item_ref_start_byte = Some(line_start);
            }
            rendered_bytes = line_start + added.len();
        }
        evidence.push(RenderedActiveTaskEvidence {
            start_byte,
            task_id: task.id.clone(),
            work_item_id: task.effective_work_item_id().map(str::to_owned),
            work_item_ref_start_byte,
        });
    }

    if total_count > tasks.len() {
        lines.push(format!(
            "... {} more active tasks not shown; use {list_hint} for the full active task list.",
            total_count - tasks.len()
        ));
    }

    (lines.join("\n"), evidence)
}

fn render_active_task_command(
    lines: &mut Vec<String>,
    command: &CommandTaskStatusSnapshot,
    redacted_command_preview: fn(&str) -> String,
) {
    if let Some(cmd) = command.cmd.as_deref().filter(|cmd| !cmd.trim().is_empty()) {
        lines.push(format!(
            "    cmd_preview: {}",
            sanitize_inline(&truncate_text(
                &redacted_command_preview(cmd),
                ACTIVE_TASK_CMD_PREVIEW_CHAR_BUDGET
            ))
        ));
    }
    if let Some(cmd_digest) = command.cmd_digest.as_deref() {
        lines.push(format!("    cmd_digest: {}", sanitize_inline(cmd_digest)));
    }
    if let Some(workdir) = command.workdir.as_deref() {
        lines.push(format!("    workdir: {}", sanitize_inline(workdir)));
    }
    if command.tty == Some(true) {
        lines.push("    tty: true".to_string());
    }
    if command.accepts_input == Some(true) {
        lines.push("    accepts_input: true".to_string());
        if let Some(input_target) = command.input_target.as_deref() {
            lines.push(format!(
                "    input_target: {}",
                sanitize_inline(input_target)
            ));
        }
    }
    if let Some(output_path) = command.output_path.as_deref() {
        lines.push(format!("    output_path: {}", sanitize_inline(output_path)));
    }
}

#[cfg(test)]
mod tests;
