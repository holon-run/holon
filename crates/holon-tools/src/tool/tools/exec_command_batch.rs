use super::exec_command::{
    input_coercion_notice_tokens, render_completed_body, resolve_model_budget,
    resolve_stream_source, stream_tokens, CompletedStreamsInput,
};
use super::{estimated_tokens, BuiltinToolDefinition, ToolModelRenderContext};
use crate::tool::helpers::command_preview;
use crate::tool::helpers::invalid_tool_input;
use crate::tool::helpers::parse_tool_args_with_recovery_hint;
use crate::tool::helpers::prepare_tool_args;
use crate::tool::spec::{
    ExecCommandStreamCapture, ModelRenderPayload, ToolOutcome, ToolResultStatus,
};
use crate::types::ExecCommandBatchItemStatus;
use crate::types::ExecCommandBatchResult;
use crate::types::ExecCommandOutcome;
use crate::types::ExecCommandResult;
use crate::types::ToolCapabilityFamily;
use anyhow::anyhow;
use anyhow::Result;
use schemars::JsonSchema;
use serde::de::IgnoredAny;
use serde::Deserialize;
use serde::Serialize;
use serde_json::json;
use serde_json::Value;
use std::collections::HashMap;

pub const NAME: &str = crate::tool::names::EXEC_COMMAND_BATCH;

pub const MAX_ITEMS: usize = 12;

pub const DEFAULT_BATCH_YIELD_TIME_MS: u64 = 30_000;

#[cfg(test)]
mod tests;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExecCommandBatchArgs {
    /// One to twelve sequential commands; every array entry (including an
    /// empty object) counts toward the batch limit.
    #[schemars(length(min = 1, max = 12))]
    pub items: Vec<ExecCommandBatchItemArgs>,
    pub stop_on_error: Option<bool>,
    pub workdir: Option<String>,
    pub shell: Option<String>,
    pub login: Option<bool>,
    pub yield_time_ms: Option<u64>,
    pub max_output_tokens: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExecCommandBatchItemArgs {
    pub cmd: String,
    pub workdir: Option<String>,
    pub shell: Option<String>,
    pub login: Option<bool>,
    pub yield_time_ms: Option<u64>,
    pub max_output_tokens: Option<u64>,
}

pub fn definition() -> Result<BuiltinToolDefinition> {
    Ok(BuiltinToolDefinition {
        family: ToolCapabilityFamily::LocalEnvironment,
        spec: crate::tool::spec::typed_spec::<ExecCommandBatchArgs>(
            NAME,
            include_str!("../tool_descriptions/exec_command_batch.md"),
        )?,
    })
}

pub fn parse_batch_args(input: &Value) -> Result<ExecCommandBatchArgs> {
    // Inspect the same recovered shape as round admission, without typed
    // item parsing, recovery-hint scanning, or coercion recording.
    if let Ok(shape) = parse_batch_shape(input) {
        validate_batch_item_count(shape.items.len())?;
    }
    parse_tool_args_with_recovery_hint(NAME, input, || exec_command_batch_recovery_hint(input))
}

// Known names preserve envelope recovery, but malformed defaults must not
// hide an oversized items array from the shared admission/parser gate.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchShape {
    items: Vec<IgnoredAny>,
    #[serde(rename = "stop_on_error")]
    _stop_on_error: Option<IgnoredAny>,
    #[serde(rename = "workdir")]
    _workdir: Option<IgnoredAny>,
    #[serde(rename = "shell")]
    _shell: Option<IgnoredAny>,
    #[serde(rename = "login")]
    _login: Option<IgnoredAny>,
    #[serde(rename = "yield_time_ms")]
    _yield_time_ms: Option<IgnoredAny>,
    #[serde(rename = "max_output_tokens")]
    _max_output_tokens: Option<IgnoredAny>,
}

fn parse_batch_shape(input: &Value) -> Result<BatchShape> {
    prepare_tool_args(NAME, input, || {
        format!("provide input for {NAME} that matches the published tool schema")
    })
    .map(|(shape, _)| shape)
}

/// Count the recovered batch array without parsing individual command types
/// or recording a tool-input coercion. Round admission must check the raw
/// input byte budgets before calling this bounded shape inspection.
/// Inputs without a recoverable batch shape keep the normal typed error path.
pub fn batch_item_count(input: &Value) -> Option<usize> {
    parse_batch_shape(input).ok().map(|shape| shape.items.len())
}

fn exec_command_batch_recovery_hint(input: &Value) -> String {
    let Some(object) = input.as_object() else {
        return format!("provide input for {NAME} as {{\"items\":[{{\"cmd\":\"...\"}}]}}");
    };

    let per_item_fields = ["cmd"];
    let top_level_per_item_fields = per_item_fields
        .iter()
        .copied()
        .filter(|field| object.contains_key(*field))
        .collect::<Vec<_>>();

    if object.contains_key("cmd") {
        if top_level_per_item_fields.len() > 1 {
            return format!(
                "Top-level {} are not valid for {NAME}. If this is a single command, use ExecCommand: {{\"cmd\":\"...\"}}. For a batch, move per-command fields into items[]: {{\"items\":[{{\"cmd\":\"...\"}}]}}.",
                top_level_per_item_fields.join("/")
            );
        }
        return format!(
            "{NAME} requires {{\"items\":[{{\"cmd\":\"...\"}}]}}. If you only need to run one command, use ExecCommand instead: {{\"cmd\":\"...\"}}. Use {NAME} only when running multiple sequential commands: {{\"items\":[{{\"cmd\":\"...\"}},{{\"cmd\":\"...\"}}]}}."
        );
    }

    if !top_level_per_item_fields.is_empty() {
        return format!(
            "Top-level {} are not valid for {NAME}; they are per-item fields. If this is a single command, use ExecCommand. For a batch, move them into items[]: {{\"items\":[{{\"cmd\":\"...\"}}]}}.",
            top_level_per_item_fields.join("/")
        );
    }

    let item_has_interactive_field =
        object
            .get("items")
            .and_then(Value::as_array)
            .is_some_and(|items| {
                items.iter().any(|item| {
                    item.as_object().is_some_and(|item| {
                        item.contains_key("tty") || item.contains_key("accepts_input")
                    })
                })
            });
    if item_has_interactive_field {
        return "ExecCommandBatch items do not accept `tty` or `accepts_input`; use ExecCommand for interactive commands, or remove those fields from batch items.".to_string();
    }

    format!("provide input for {NAME} that matches the published tool schema")
}

pub fn validate_batch_shape(args: &ExecCommandBatchArgs) -> Result<()> {
    validate_batch_item_count(args.items.len())
}

fn validate_batch_item_count(item_count: usize) -> Result<()> {
    if item_count == 0 {
        return Err(invalid_tool_input(
            NAME,
            format!("{NAME} requires at least one item"),
            json!({
                "field": "items",
                "validation_error": "must not be empty",
            }),
            "provide one or more ExecCommandBatch items",
        ));
    }
    if item_count > MAX_ITEMS {
        return Err(invalid_tool_input(
            NAME,
            format!("{NAME} accepts at most {MAX_ITEMS} items"),
            json!({
                "field": "items",
                "validation_error": "too_many_items",
                "max_items": MAX_ITEMS,
                "actual_items": item_count,
            }),
            "split the command batch into smaller bounded batches",
        ));
    }
    Ok(())
}

pub struct ExecCommandBatchDefaults {
    pub workdir: Option<String>,
    pub shell: Option<String>,
    pub login: Option<bool>,
    pub yield_time_ms: Option<u64>,
    pub max_output_tokens: Option<u64>,
}

pub fn apply_batch_defaults(
    mut item: ExecCommandBatchItemArgs,
    defaults: &ExecCommandBatchDefaults,
) -> ExecCommandBatchItemArgs {
    if item.workdir.is_none() {
        item.workdir.clone_from(&defaults.workdir);
    }
    if item.shell.is_none() {
        item.shell.clone_from(&defaults.shell);
    }
    if item.login.is_none() {
        item.login = defaults.login;
    }
    if item.yield_time_ms.is_none() {
        item.yield_time_ms = defaults.yield_time_ms;
    }
    if item.max_output_tokens.is_none() {
        item.max_output_tokens = defaults.max_output_tokens;
    }
    item
}

pub fn render_for_model(result: &ToolOutcome<impl Default>) -> Result<String> {
    render_for_model_with_context(result, None)
}

pub fn render_for_model_with_context(
    result: &ToolOutcome<impl Default>,
    context: Option<&ToolModelRenderContext<'_>>,
) -> Result<String> {
    if matches!(result.envelope.status, ToolResultStatus::Error) {
        let error = result
            .tool_error()
            .ok_or_else(|| anyhow!("{NAME} error result missing tool error"))?;
        return Ok(format!("{NAME} failed\n{}\n", error.render()));
    }

    let value = result
        .envelope
        .result
        .clone()
        .ok_or_else(|| anyhow!("{NAME} result missing payload"))?;
    let parsed: ExecCommandBatchResult = serde_json::from_value(value)?;
    let captures: HashMap<usize, &ExecCommandStreamCapture> =
        match result.model_render_payload.as_ref() {
            Some(ModelRenderPayload::ExecCommandBatch(entries)) => entries
                .iter()
                .map(|(index, capture)| (*index, capture))
                .collect(),
            _ => HashMap::new(),
        };
    let total_budget =
        resolve_model_budget(None, context).saturating_sub(input_coercion_notice_tokens(result));

    let fixed_overhead = estimate_batch_fixed_overhead(&parsed);
    let mut items_stream_budget = total_budget.saturating_sub(fixed_overhead);

    for _ in 0..4 {
        let rendered = render_batch_with_stream_budget(&parsed, &captures, items_stream_budget);
        let actual_tokens = estimated_tokens(&rendered);
        if actual_tokens <= total_budget || items_stream_budget == 0 {
            return Ok(rendered);
        }
        let excess = actual_tokens.saturating_sub(total_budget);
        items_stream_budget = items_stream_budget.saturating_sub(excess.saturating_add(4));
    }

    Ok(render_batch_with_stream_budget(&parsed, &captures, 0))
}

fn estimate_batch_fixed_overhead(result: &ExecCommandBatchResult) -> usize {
    let mut overhead = 16usize;
    for item in &result.items {
        overhead += estimated_tokens(&command_preview(&item.cmd)) + 16;
        if let Some(exec_result) = item.result.as_ref() {
            if let ExecCommandOutcome::Completed {
                stdout_preview,
                stderr_preview,
                artifacts,
                ..
            } = &exec_result.outcome
            {
                let streams = usize::from(stdout_preview.as_ref().is_some_and(|s| !s.is_empty()))
                    + usize::from(stderr_preview.as_ref().is_some_and(|s| !s.is_empty()));
                overhead += 24 + streams * 32;
                for artifact in artifacts {
                    overhead += estimated_tokens(&artifact.path) + 2;
                }
            }
        }
        if let Some(message) = item.error_message.as_deref() {
            overhead += estimated_tokens(message) + 4;
        }
    }
    overhead
}

/// Water-filling budget allocation across completed batch items so small items
/// keep full output and spare budget flows to larger items.
fn allocate_batch_item_budgets(
    demands: &[(usize, usize)],
    total_budget: usize,
) -> HashMap<usize, usize> {
    let mut allocations = HashMap::new();
    let mut remaining_budget = total_budget;
    let mut remaining: Vec<(usize, usize)> = demands.to_vec();
    remaining.sort_by_key(|&(_, demand)| demand);

    for (pos, &(item_index, demand)) in remaining.iter().enumerate() {
        let count_left = remaining.len() - pos;
        let fair_share = remaining_budget / count_left;
        let granted = demand.min(fair_share);
        allocations.insert(item_index, granted);
        remaining_budget = remaining_budget.saturating_sub(granted);
    }
    allocations
}

fn render_batch_with_stream_budget(
    result: &ExecCommandBatchResult,
    captures: &HashMap<usize, &ExecCommandStreamCapture>,
    items_stream_budget: usize,
) -> String {
    let mut demands = Vec::new();
    for item in &result.items {
        if !matches!(
            item.status,
            ExecCommandBatchItemStatus::Completed | ExecCommandBatchItemStatus::Failed
        ) {
            continue;
        }
        if let Some(exec_result) = item.result.as_ref() {
            if let ExecCommandOutcome::Completed {
                stdout_preview,
                stderr_preview,
                truncated,
                stdout_total_lines,
                stdout_total_chars,
                stderr_total_lines,
                stderr_total_chars,
                stdout_artifact,
                stderr_artifact,
                ..
            } = &exec_result.outcome
            {
                let capture = captures.get(&item.index).copied();
                let stdout = resolve_stream_source(
                    capture.and_then(|c| c.stdout.as_deref()),
                    stdout_preview.as_deref(),
                    stdout_artifact.is_some() || (*truncated && capture.is_none()),
                    *stdout_total_lines,
                    *stdout_total_chars,
                );
                let stderr = resolve_stream_source(
                    capture.and_then(|c| c.stderr.as_deref()),
                    stderr_preview.as_deref(),
                    stderr_artifact.is_some() || (*truncated && capture.is_none()),
                    *stderr_total_lines,
                    *stderr_total_chars,
                );
                let raw_demand = stdout.as_ref().map_or(0, stream_tokens)
                    + stderr.as_ref().map_or(0, stream_tokens);
                let capped_demand = capture
                    .and_then(|c| c.requested_max_output_tokens)
                    .map_or(raw_demand, |req| raw_demand.min(req as usize));
                if capped_demand > 0 {
                    demands.push((item.index, capped_demand));
                }
            }
        }
    }
    let item_budgets = allocate_batch_item_budgets(&demands, items_stream_budget);

    let mut lines = vec![format!(
        "{NAME} completed {}/{} items",
        result.completed_count, result.item_count
    )];
    for item in &result.items {
        lines.push(String::new());
        lines.push(format!("[{}] {}", item.index, command_preview(&item.cmd)));
        match item.status {
            ExecCommandBatchItemStatus::Completed | ExecCommandBatchItemStatus::Failed => {
                let item_budget = item_budgets.get(&item.index).copied().unwrap_or(0);
                render_exec_item(
                    &mut lines,
                    item.result.as_ref(),
                    captures.get(&item.index).copied(),
                    item_budget,
                );
                if let Some(message) = item.error_message.as_deref() {
                    lines.push(format!("error: {message}"));
                }
            }
            ExecCommandBatchItemStatus::Rejected => {
                lines.push(format!(
                    "rejected={}",
                    item.error_kind.as_deref().unwrap_or("rejected")
                ));
                if let Some(message) = item.error_message.as_deref() {
                    lines.push(message.to_string());
                }
            }
            ExecCommandBatchItemStatus::Skipped => {
                lines.push("skipped=stop_on_error".to_string());
            }
        }
    }
    lines.join("\n")
}

fn render_exec_item(
    lines: &mut Vec<String>,
    result: Option<&ExecCommandResult>,
    capture: Option<&ExecCommandStreamCapture>,
    item_budget: usize,
) {
    let Some(result) = result else {
        lines.push("failed=no_result".to_string());
        return;
    };
    match &result.outcome {
        ExecCommandOutcome::Completed {
            exit_status,
            stdout_preview,
            stderr_preview,
            artifacts,
            truncated,
            stdout_total_lines,
            stdout_total_chars,
            stderr_total_lines,
            stderr_total_chars,
            stdout_artifact,
            stderr_artifact,
        } => {
            let status_line = match exit_status {
                Some(code) => format!("exit={code}"),
                None => "exit=unknown".to_string(),
            };
            let input = CompletedStreamsInput {
                exit_status: *exit_status,
                stdout: resolve_stream_source(
                    capture.and_then(|c| c.stdout.as_deref()),
                    stdout_preview.as_deref(),
                    stdout_artifact.is_some() || (*truncated && capture.is_none()),
                    *stdout_total_lines,
                    *stdout_total_chars,
                ),
                stderr: resolve_stream_source(
                    capture.and_then(|c| c.stderr.as_deref()),
                    stderr_preview.as_deref(),
                    stderr_artifact.is_some() || (*truncated && capture.is_none()),
                    *stderr_total_lines,
                    *stderr_total_chars,
                ),
                artifacts,
            };
            let effective_item_budget = capture
                .and_then(|c| c.requested_max_output_tokens)
                .map_or(item_budget, |req| item_budget.min(req as usize));
            lines.push(render_completed_body(
                &status_line,
                &input,
                effective_item_budget,
                false,
            ));
        }
        ExecCommandOutcome::PromotedToTask { task_handle, .. } => {
            lines.push("failed=promoted_to_task".to_string());
            lines.push(format!("task={}", task_handle.task_id));
        }
        ExecCommandOutcome::AlreadyRunning { task_handle, .. } => {
            lines.push("failed=already_running".to_string());
            lines.push(format!("task={}", task_handle.task_id));
        }
    }
}
