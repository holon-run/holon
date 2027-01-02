//! Tool-specific prompt guidance
//!
//! This module provides registry-style organization for tool usage guidance.
//! Each tool section is emitted only when that tool is available.

// This registry emits only fixed guidance conditioned on the actual tool surface.
use super::{shared_section as section, PromptSection, PromptStability};
use holon_domain::tool_names as tn;
use holon_domain::{ApplyPatchSurface, ToolSpec};

const AGENT_INVOCATION_CORE_GUIDANCE: &str = include_str!("tool_guidance/tool_agent_invocation.md");

const AGENT_DELEGATION_GUIDANCE: &str = "\
Default to doing the work yourself; delegate only for real parallelism, a specialist role/template (read missing skills yourself; templates grant no authority; agent review is not human approval), or context isolation. Record the bounded deliverable, acceptance criteria, known evidence, and file/Cargo ownership, and retain integration, verification, and child cleanup responsibility.";

const AGENT_SUPERVISION_CLI_GUIDANCE: &str = "\
Observe child progress read-only via bounded `holon tail` (`holon docs agents`); use `holon task status` for exact state, `holon task input` only after confirming input acceptance, and `holon task stop` for active control. Terminal tasks are historical evidence, not reusable channels.";

const AGENT_SUPERVISION_NO_CLI_GUIDANCE: &str = "\
Use `TaskStatus` (when available) for exact state, `TaskInput` only after `TaskStatus` confirms input acceptance, and `TaskStop` for active control; terminal tasks are historical evidence, not reusable channels.";

const CREATE_AGENT_GUIDANCE: &str = "\
`CreateAgent` creates an independent persistent identity without a result-bearing task.";

const INVOKE_AGENT_GUIDANCE: &str = "\
`InvokeAgent` starts either a one-shot peer wait (`existing_agent`, satisfied by a durable `SendAgentMessage` reply) or a supervised child task (`new_subagent`).";

const SEND_AGENT_MESSAGE_GUIDANCE: &str = "\
`SendAgentMessage` is async delivery only (no task handle or completion guarantee); use `reply_context_id` and `forward=true` per its tool schema.";

fn build_agent_invocation_guidance(names: &[&str]) -> String {
    let has_create_agent = names.contains(&tn::CREATE_AGENT);
    let has_invoke_agent = names.contains(&tn::INVOKE_AGENT);
    let has_send_agent_message = names.contains(&tn::SEND_AGENT_MESSAGE);
    let has_exec_command = names.contains(&tn::EXEC_COMMAND);

    let mut blocks = Vec::new();
    if has_create_agent || has_invoke_agent {
        blocks.push(AGENT_DELEGATION_GUIDANCE.to_string());
    }
    blocks.push(guidance(AGENT_INVOCATION_CORE_GUIDANCE));
    if has_create_agent {
        blocks.push(CREATE_AGENT_GUIDANCE.to_string());
    }
    if has_invoke_agent {
        blocks.push(INVOKE_AGENT_GUIDANCE.to_string());
    }
    if has_send_agent_message {
        blocks.push(SEND_AGENT_MESSAGE_GUIDANCE.to_string());
    }
    if has_create_agent || has_invoke_agent {
        if has_exec_command {
            blocks.push(AGENT_SUPERVISION_CLI_GUIDANCE.to_string());
        } else {
            blocks.push(AGENT_SUPERVISION_NO_CLI_GUIDANCE.to_string());
        }
    }
    blocks.join("\n\n")
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ToolPromptContext {
    pub apply_patch_surface: Option<ApplyPatchSurface>,
}

fn guidance(content: &'static str) -> String {
    content
        .replace("\r\n", "\n")
        .trim_end_matches('\n')
        .to_string()
}

fn guidance_template(content: &'static str, replacements: &[(&str, &str)]) -> String {
    let mut rendered = guidance(content);
    for (placeholder, replacement) in replacements {
        rendered = rendered.replace(placeholder, replacement);
    }
    rendered
}

/// Build tool-specific prompt sections based on available tools.
///
/// This function implements a registry pattern: each tool has an associated
/// guidance section that is emitted only when that tool is present in the
/// available tools list.
pub fn tool_sections(available_tools: &[ToolSpec]) -> Vec<PromptSection> {
    tool_sections_with_context(available_tools, ToolPromptContext::default())
}

pub fn tool_sections_with_context(
    available_tools: &[ToolSpec],
    context: ToolPromptContext,
) -> Vec<PromptSection> {
    let mut sections = Vec::new();
    let names = available_tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect::<Vec<_>>();
    let apply_patch_tool = available_tools
        .iter()
        .find(|tool| tool.name == tn::APPLY_PATCH);

    if names.contains(&tn::WAIT_FOR) {
        sections.push(section(
            "tool_wait_for",
            PromptStability::Stable,
            guidance(include_str!("tool_guidance/tool_wait_for.md")),
        ));
    }
    if names.contains(&tn::CREATE_TIMER)
        || names.contains(&tn::LIST_TIMERS)
        || names.contains(&tn::GET_TIMER)
        || names.contains(&tn::EDIT_TIMER_CONTENT)
        || names.contains(&tn::CANCEL_TIMER)
    {
        sections.push(section(
            "tool_timer",
            PromptStability::Stable,
            guidance(include_str!("tool_guidance/tool_timer.md")),
        ));
    }
    if names.contains(&tn::CREATE_AGENT)
        || names.contains(&tn::INVOKE_AGENT)
        || names.contains(&tn::SEND_AGENT_MESSAGE)
    {
        sections.push(section(
            "tool_agent_invocation",
            PromptStability::Stable,
            build_agent_invocation_guidance(&names),
        ));
    }
    if names.contains(&tn::GET_AGENT) {
        sections.push(section(
            "tool_get_agent",
            PromptStability::Stable,
            guidance(include_str!("tool_guidance/tool_get_agent.md")),
        ));
    }
    if names.contains(&tn::ENQUEUE) {
        sections.push(section(
            "tool_enqueue",
            PromptStability::Stable,
            guidance(include_str!("tool_guidance/tool_enqueue.md")),
        ));
    }
    if names.contains(&tn::CREATE_WORK_ITEM)
        || names.contains(&tn::PICK_WORK_ITEM)
        || names.contains(&tn::UPDATE_WORK_ITEM)
        || names.contains(&tn::COMPLETE_WORK_ITEM)
    {
        let mut transition_tools = vec!["WaitFor"];
        if names.contains(&tn::PICK_WORK_ITEM) {
            transition_tools.push("PickWorkItem");
        }
        transition_tools.push("UpdateWorkItem");
        transition_tools.push("CompleteWorkItem");
        let transition_tools_text = format!(
            "{}, or {}",
            transition_tools[..transition_tools.len() - 1].join(", "),
            transition_tools[transition_tools.len() - 1]
        );
        let existing_work_item_sources = match (
            names.contains(&tn::LIST_WORK_ITEMS),
            names.contains(&tn::EXEC_COMMAND),
        ) {
            (true, true) => {
                "`current_work_item`, `queued_blocked_work_items`, in-turn recap footprint, or `ListWorkItems` / `holon work-item list`"
            }
            (true, false) => {
                "`current_work_item`, `queued_blocked_work_items`, in-turn recap footprint, or `ListWorkItems`"
            }
            (false, true) => {
                "`current_work_item`, `queued_blocked_work_items`, in-turn recap footprint, or `holon work-item list`"
            }
            (false, false) => {
                "`current_work_item`, `queued_blocked_work_items`, or in-turn recap footprint"
            }
        };
        let pick_work_item_clause = if names.contains(&tn::PICK_WORK_ITEM) {
            "`PickWorkItem` activates an open item and records any runnable caller continuation; "
        } else {
            ""
        };
        sections.push(section(
            "tool_work_item_scheduling",
            PromptStability::Stable,
            guidance_template(
                include_str!("tool_guidance/tool_work_item_scheduling.md"),
                &[("{transition_tools}", &transition_tools_text)],
            ),
        ));
        sections.push(section(
            "tool_work_item_write",
            PromptStability::Stable,
            guidance_template(
                include_str!("tool_guidance/tool_work_item_write.md"),
                &[
                    ("{existing_work_item_sources}", existing_work_item_sources),
                    ("{pick_work_item_clause}", pick_work_item_clause),
                ],
            ),
        ));
    }
    if names.contains(&tn::GET_WORK_ITEM) || names.contains(&tn::LIST_WORK_ITEMS) {
        sections.push(section(
            "tool_work_item_read",
            PromptStability::Stable,
            guidance(include_str!("tool_guidance/tool_work_item_read.md")),
        ));
    }
    if names.contains(&tn::LIST_TASKS)
        || names.contains(&tn::TASK_LIST)
        || names.contains(&tn::TASK_STATUS)
        || names.contains(&tn::TASK_INPUT)
        || names.contains(&tn::TASK_STOP)
    {
        sections.push(section(
            "tool_task_control",
            PromptStability::Stable,
            guidance(include_str!("tool_guidance/tool_task_control.md")),
        ));
    }
    if names.contains(&tn::EXEC_COMMAND) {
        sections.push(section(
            "tool_exec_command",
            PromptStability::Stable,
            guidance(include_str!("tool_guidance/tool_exec_command.md")),
        ));
        sections.push(section(
            "holon_cli_contract",
            PromptStability::Stable,
            guidance(include_str!("tool_guidance/tool_holon_cli.md")),
        ));
    }
    if names.contains(&tn::EXEC_COMMAND_BATCH) {
        sections.push(section(
            "tool_exec_command_batch",
            PromptStability::Stable,
            guidance(include_str!("tool_guidance/tool_exec_command_batch.md")),
        ));
    }
    if let Some(apply_patch_tool) = apply_patch_tool {
        let apply_patch_surface = context.apply_patch_surface.unwrap_or_else(|| {
            if apply_patch_tool.freeform_grammar.is_some() {
                ApplyPatchSurface::CodexDslFreeform
            } else {
                ApplyPatchSurface::UnifiedDiffJson
            }
        });
        let (invocation_contract, format_guidance) = if matches!(
            apply_patch_surface,
            ApplyPatchSurface::CodexDslFreeform
        ) {
            (
                "Current ApplyPatch surface is Codex DSL freeform: send raw `*** Begin Patch` / `*** End Patch` text directly (never JSON, `patch`, or `input`).",
                "Use Codex DSL file hunks (`*** Add File: `, `*** Delete File: `, `*** Update File: `, optional `*** Move to: `, and `@@` chunks) with unambiguous context and a leading space on blank context lines.",
            )
        } else {
            (
                "Current ApplyPatch surface is a JSON/function tool: pass `{\"patch\":\"...\"}` (never `input` or raw freeform text).",
                "Use unified diff `--- a/relative/path` (or `--- /abs/path` without `a/`) and matching `+++` headers unless moving with `rename from`/`rename to`, with >=3 context lines (5-10 around repeated patterns) and a leading space on blank context lines.",
            )
        };
        sections.push(section(
            "tool_apply_patch",
            PromptStability::Stable,
            guidance_template(
                include_str!("tool_guidance/tool_apply_patch.md"),
                &[
                    ("{invocation_contract}", invocation_contract),
                    ("{format_guidance}", format_guidance),
                ],
            ),
        ));
    }
    if names.contains(&tn::GET_WORKSPACE_STATE)
        || names.contains(&tn::ATTACH_WORKSPACE)
        || names.contains(&tn::DETACH_WORKSPACE)
        || names.contains(&tn::SWITCH_WORKSPACE)
        || names.contains(&tn::CREATE_WORKTREE)
        || names.contains(&tn::REMOVE_WORKTREE)
        || names.contains(&tn::USE_WORKSPACE)
    {
        sections.push(section(
            "tool_workspace",
            PromptStability::Stable,
            guidance(include_str!("tool_guidance/tool_workspace.md")),
        ));
    }
    sections
}

#[cfg(test)]
mod tests;
