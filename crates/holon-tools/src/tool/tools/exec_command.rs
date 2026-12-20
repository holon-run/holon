use super::{estimated_tokens, BuiltinToolDefinition, ToolModelRenderContext};
use crate::tool::spec::{
    typed_spec, ModelRenderPayload, ToolInputCoercion, ToolOutcome, ToolResultStatus,
};
use crate::types::{
    ExecCommandDuplicatePolicy, ExecCommandOutcome, ExecCommandResult, ToolArtifactRef,
    ToolCapabilityFamily, DEFAULT_EXEC_MODEL_OUTPUT_BUDGET_TOKENS,
};
use anyhow::{anyhow, Result};
use holon_domain::token_estimate::{
    char_token_units, text_token_units, tokens_to_max_units, units_to_tokens,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const NAME: &str = crate::tool::names::EXEC_COMMAND;

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExecCommandArgs {
    pub cmd: String,
    pub workdir: Option<String>,
    pub shell: Option<String>,
    pub login: Option<bool>,
    pub tty: Option<bool>,
    #[serde(default)]
    pub duplicate_policy: ExecCommandDuplicatePolicy,
    pub accepts_input: Option<bool>,
    pub yield_time_ms: Option<u64>,
    pub max_output_tokens: Option<u64>,
}

pub fn definition() -> Result<BuiltinToolDefinition> {
    Ok(BuiltinToolDefinition {
        family: ToolCapabilityFamily::LocalEnvironment,
        spec: typed_spec::<ExecCommandArgs>(
            NAME,
            include_str!("../tool_descriptions/exec_command.md"),
        )?,
    })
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
            .ok_or_else(|| anyhow!("ExecCommand error result missing tool error"))?;
        return Ok(format!("Command failed\n{}\n", error.render()));
    }

    let value = result
        .envelope
        .result
        .clone()
        .ok_or_else(|| anyhow!("ExecCommand result missing payload"))?;
    let parsed: ExecCommandResult = serde_json::from_value(value)?;
    let capture = match result.model_render_payload.as_ref() {
        Some(ModelRenderPayload::ExecCommand(capture)) => Some(capture),
        _ => None,
    };
    let total_budget = context
        .map_or(DEFAULT_EXEC_MODEL_OUTPUT_BUDGET_TOKENS, |ctx| {
            ctx.tool_output_budget_estimated_tokens
        })
        .saturating_sub(input_coercion_notice_tokens(result));
    let requested_stream_budget = capture
        .and_then(|c| c.requested_max_output_tokens)
        .map(|v| v as usize);

    match parsed.outcome {
        ExecCommandOutcome::Completed {
            exit_status,
            stdout_preview,
            stderr_preview,
            truncated,
            stdout_total_lines,
            stdout_total_chars,
            stderr_total_lines,
            stderr_total_chars,
            artifacts,
            stdout_artifact,
            stderr_artifact,
        } => {
            let status_line = match exit_status {
                Some(code) => format!("Process exited with code {code}"),
                None => "Process exited".to_string(),
            };
            let input = CompletedStreamsInput {
                exit_status,
                stdout: resolve_stream_source(
                    capture.and_then(|c| c.stdout.as_deref()),
                    stdout_preview.as_deref(),
                    stdout_artifact.is_some() || (truncated && capture.is_none()),
                    stdout_total_lines,
                    stdout_total_chars,
                ),
                stderr: resolve_stream_source(
                    capture.and_then(|c| c.stderr.as_deref()),
                    stderr_preview.as_deref(),
                    stderr_artifact.is_some() || (truncated && capture.is_none()),
                    stderr_total_lines,
                    stderr_total_chars,
                ),
                artifacts: &artifacts,
            };
            Ok(render_completed_with_budget(
                &status_line,
                &input,
                total_budget,
                requested_stream_budget,
                true,
            ))
        }
        ExecCommandOutcome::PromotedToTask {
            task_handle,
            initial_output_preview,
            ..
        } => {
            let mut lines = vec![
                "Command promoted to background task".to_string(),
                format!("Task: {}", task_handle.task_id),
            ];
            lines.push(String::new());
            lines.push("Initial output:".to_string());
            lines.push(
                initial_output_preview
                    .filter(|value| !value.trim().is_empty())
                    .unwrap_or_else(|| "(none captured before promotion)".to_string()),
            );
            Ok(lines.join("\n"))
        }
        ExecCommandOutcome::AlreadyRunning {
            task_handle,
            command,
            summary,
            instructions,
            ..
        } => {
            let mut lines = vec![
                "Command is already running".to_string(),
                format!("Task: {}", task_handle.task_id),
                format!("Status: {:?}", task_handle.status),
            ];
            if let Some(summary) = summary.filter(|value| !value.trim().is_empty()) {
                lines.push(format!("Task summary: {summary}"));
            }
            if let Some(command) = command {
                if let Some(cmd) = command
                    .cmd
                    .as_deref()
                    .filter(|value| !value.trim().is_empty())
                {
                    lines.push(format!("Command: {cmd}"));
                }
                if let Some(workdir) = command.workdir.as_deref() {
                    lines.push(format!("workdir={workdir}"));
                }
                if let Some(shell) = command.shell.as_deref() {
                    lines.push(format!("shell={shell}"));
                }
            }
            if let Some(instructions) = instructions.filter(|value| !value.trim().is_empty()) {
                lines.push(String::new());
                lines.push(instructions);
            }
            Ok(lines.join("\n"))
        }
    }
}

pub(super) fn resolve_model_budget(
    requested_max_output_tokens: Option<u64>,
    context: Option<&ToolModelRenderContext<'_>>,
) -> usize {
    match (context, requested_max_output_tokens) {
        (Some(ctx), Some(requested)) => {
            (requested as usize).min(ctx.tool_output_budget_estimated_tokens)
        }
        (Some(ctx), None) => ctx.tool_output_budget_estimated_tokens,
        (None, Some(requested)) => requested as usize,
        (None, None) => DEFAULT_EXEC_MODEL_OUTPUT_BUDGET_TOKENS,
    }
}

pub(super) fn input_coercion_notice_tokens(result: &ToolOutcome<impl Default>) -> usize {
    let Some(ToolInputCoercion::UnwrapToolInputEnvelope {
        envelope_key,
        outer_keys,
        inner_keys,
    }) = &result.envelope.input_coercion
    else {
        return 0;
    };
    let notice = format!(
        "\n\nInput recovery: unwrapped top-level `{envelope_key}` tool-input envelope; outer keys: {}; inner keys: {}.",
        outer_keys.join(", "),
        inner_keys.join(", "),
    );
    estimated_tokens(&notice)
}

pub(super) struct StreamSource<'a> {
    pub text: &'a str,
    /// True when `text` is already a persisted prefix preview rather than the
    /// complete in-memory stream.
    pub persisted_prefix_only: bool,
    pub total_lines: Option<usize>,
    pub total_chars: Option<usize>,
}

pub(super) struct CompletedStreamsInput<'a> {
    pub exit_status: Option<i32>,
    pub stdout: Option<StreamSource<'a>>,
    pub stderr: Option<StreamSource<'a>>,
    pub artifacts: &'a [ToolArtifactRef],
}

pub(super) fn resolve_stream_source<'a>(
    in_memory: Option<&'a str>,
    preview: Option<&'a str>,
    preview_is_truncated: bool,
    total_lines: Option<usize>,
    total_chars: Option<usize>,
) -> Option<StreamSource<'a>> {
    if let Some(full) = in_memory.filter(|s| !s.is_empty()) {
        return Some(StreamSource {
            text: full,
            persisted_prefix_only: false,
            total_lines,
            total_chars,
        });
    }
    let preview = preview.filter(|s| !s.is_empty())?;
    let persisted_prefix_only = match total_chars {
        Some(total) => preview.chars().count() < total,
        None => preview_is_truncated,
    };
    Some(StreamSource {
        text: preview,
        persisted_prefix_only,
        total_lines,
        total_chars,
    })
}

/// Split stream text into logical lines on `\n` (stripping at most one trailing `\n`).
pub fn split_stream_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    text.strip_suffix('\n')
        .unwrap_or(text)
        .split('\n')
        .collect()
}

/// Count logical lines in a stream (`0` for empty text).
pub fn count_stream_lines(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    text.strip_suffix('\n')
        .unwrap_or(text)
        .bytes()
        .filter(|&b| b == b'\n')
        .count()
        + 1
}

/// Allocate `stream_budget` across two optional streams with spillover: if one
/// stream fits completely inside half the budget, the unused budget is given to
/// the other stream.
pub(super) fn allocate_two_stream_budgets(
    stdout_tokens: Option<usize>,
    stderr_tokens: Option<usize>,
    stream_budget: usize,
) -> (usize, usize) {
    match (stdout_tokens, stderr_tokens) {
        (Some(out), Some(err)) => {
            if out.saturating_add(err) <= stream_budget {
                (out, err)
            } else {
                let half = stream_budget / 2;
                if out <= half {
                    (out, stream_budget.saturating_sub(out))
                } else if err <= half {
                    (stream_budget.saturating_sub(err), err)
                } else {
                    (half, stream_budget.saturating_sub(half))
                }
            }
        }
        (Some(_), None) => (stream_budget, 0),
        (None, Some(_)) => (0, stream_budget),
        (None, None) => (0, 0),
    }
}

pub(super) fn render_completed_with_budget(
    status_line: &str,
    input: &CompletedStreamsInput<'_>,
    total_budget: usize,
    requested_stream_budget: Option<usize>,
    blank_line_between_sections: bool,
) -> String {
    let fixed_overhead = estimate_fixed_overhead_tokens(status_line, input);
    let max_stream_content_budget = total_budget.saturating_sub(fixed_overhead);
    let mut stream_budget = requested_stream_budget.map_or(max_stream_content_budget, |req| {
        req.min(max_stream_content_budget)
    });

    for _ in 0..4 {
        let rendered = render_completed_body(
            status_line,
            input,
            stream_budget,
            blank_line_between_sections,
        );
        let actual_tokens = estimated_tokens(&rendered);
        if actual_tokens <= total_budget || stream_budget == 0 {
            return rendered;
        }
        let excess = actual_tokens.saturating_sub(total_budget);
        stream_budget = stream_budget.saturating_sub(excess.saturating_add(4));
    }

    render_completed_body(status_line, input, 0, blank_line_between_sections)
}

fn estimate_fixed_overhead_tokens(status_line: &str, input: &CompletedStreamsInput<'_>) -> usize {
    let mut overhead = estimated_tokens(status_line) + 2;
    let stream_count = usize::from(input.stdout.is_some()) + usize::from(input.stderr.is_some());
    if stream_count > 0 {
        // Truncation banner + head/tail labels for each non-empty stream.
        overhead += 24 + stream_count * 32;
    }
    if !input.artifacts.is_empty() {
        overhead += 6;
        for artifact in input.artifacts {
            overhead += estimated_tokens(&artifact.path) + 2;
        }
    }
    overhead
}

pub(super) fn render_completed_body(
    status_line: &str,
    input: &CompletedStreamsInput<'_>,
    stream_budget: usize,
    blank_line_between_sections: bool,
) -> String {
    let stdout_tokens = input.stdout.as_ref().map(|s| estimated_tokens(s.text));
    let stderr_tokens = input.stderr.as_ref().map(|s| estimated_tokens(s.text));
    let (stdout_budget, stderr_budget) =
        allocate_two_stream_budgets(stdout_tokens, stderr_tokens, stream_budget);

    let mut rendered_streams = Vec::new();
    let mut truncated_stats = Vec::new();

    if let Some(stdout) = input.stdout.as_ref() {
        let stream = render_stream("stdout", stdout, input.exit_status, stdout_budget);
        if stream.truncated {
            truncated_stats.push(format_truncated_stream_stat(
                "stdout",
                stream.total_lines,
                stream.total_chars,
            ));
        }
        rendered_streams.push(stream);
    }
    if let Some(stderr) = input.stderr.as_ref() {
        let stream = render_stream("stderr", stderr, input.exit_status, stderr_budget);
        if stream.truncated {
            truncated_stats.push(format_truncated_stream_stat(
                "stderr",
                stream.total_lines,
                stream.total_chars,
            ));
        }
        rendered_streams.push(stream);
    }

    let mut lines = vec![status_line.to_string()];
    if !truncated_stats.is_empty() {
        let suffix = if !input.artifacts.is_empty() {
            " Full output saved to artifacts."
        } else {
            ""
        };
        lines.push(format!(
            "Output truncated ({}).{suffix}",
            truncated_stats.join("; ")
        ));
    }

    for stream in rendered_streams {
        for block in stream.blocks {
            if blank_line_between_sections {
                lines.push(String::new());
            }
            lines.push(block.header);
            lines.push(block.body);
        }
    }

    if !input.artifacts.is_empty() {
        if blank_line_between_sections {
            lines.push(String::new());
        }
        lines.push("Artifacts:".to_string());
        lines.extend(input.artifacts.iter().map(|artifact| artifact.path.clone()));
    }

    lines.join("\n")
}

fn format_truncated_stream_stat(
    name: &str,
    total_lines: Option<usize>,
    total_chars: Option<usize>,
) -> String {
    match (total_lines, total_chars) {
        (Some(lines), Some(chars)) => format!("{name}: {lines} lines, {chars} chars"),
        (Some(lines), None) => format!("{name}: {lines} lines, unknown chars"),
        (None, Some(chars)) => format!("{name}: unknown lines, {chars} chars"),
        (None, None) => format!("{name}: truncated preview (totals unknown)"),
    }
}

fn format_total_label(total: Option<usize>) -> String {
    total.map_or_else(|| "unknown".to_string(), |value| value.to_string())
}

struct RenderedStreamBlock {
    header: String,
    body: String,
}

struct RenderedStream {
    truncated: bool,
    total_lines: Option<usize>,
    total_chars: Option<usize>,
    blocks: Vec<RenderedStreamBlock>,
}

fn render_stream(
    stream_name: &str,
    source: &StreamSource<'_>,
    exit_status: Option<i32>,
    budget_tokens: usize,
) -> RenderedStream {
    let lines = split_stream_lines(source.text);
    let local_lines = lines.len();
    let local_chars = source.text.chars().count();

    if source.persisted_prefix_only {
        // Replayed persisted envelope without in-memory full stream: show the
        // bounded prefix preview while avoiding mislabeling a mid-line prefix
        // cut as a complete line or pretending legacy preview lengths are totals.
        let total_lines = source.total_lines.map(|t| t.max(local_lines));
        let total_chars = source.total_chars.map(|t| t.max(local_chars));
        let total_lines_label = format_total_label(total_lines);
        if budget_tokens == 0 {
            return RenderedStream {
                truncated: true,
                total_lines,
                total_chars,
                blocks: Vec::new(),
            };
        }
        let max_units = tokens_to_max_units(budget_tokens);
        let preview_ends_with_newline = source.text.ends_with('\n');
        let complete_lines = if preview_ends_with_newline {
            &lines[..]
        } else {
            &lines[..lines.len().saturating_sub(1)]
        };
        let (head_count, _) = take_head_lines(complete_lines, max_units);
        let mut blocks = Vec::new();
        if head_count > 0 {
            blocks.push(RenderedStreamBlock {
                header: format!(
                    "{stream_name} head (lines 1-{head_count} of {total_lines_label}):"
                ),
                body: complete_lines[..head_count].join("\n"),
            });
        } else if let Some(&line0) = lines.first() {
            let (slice, shown_chars) = take_prefix_within_units(line0, max_units);
            if shown_chars > 0 {
                let line_total_label = if total_lines == Some(1) {
                    format_total_label(total_chars)
                } else if preview_ends_with_newline {
                    line0.chars().count().to_string()
                } else {
                    "unknown".to_string()
                };
                blocks.push(RenderedStreamBlock {
                    header: format!(
                        "{stream_name} head (line 1 of {total_lines_label}, partial line chars 0..{shown_chars} of {line_total_label}):"
                    ),
                    body: slice.to_string(),
                });
            }
        }
        return RenderedStream {
            truncated: true,
            total_lines,
            total_chars,
            blocks,
        };
    }

    let total_lines = source.total_lines.unwrap_or(local_lines).max(local_lines);
    let total_chars = source.total_chars.unwrap_or(local_chars).max(local_chars);

    // Complete stream fits within content budget: render as one continuous section.
    let single_header = format!("{stream_name}:");
    if estimated_tokens(source.text) <= budget_tokens {
        return RenderedStream {
            truncated: false,
            total_lines: Some(total_lines),
            total_chars: Some(total_chars),
            blocks: vec![RenderedStreamBlock {
                header: single_header,
                body: source.text.to_string(),
            }],
        };
    }

    if budget_tokens == 0 {
        return RenderedStream {
            truncated: true,
            total_lines: Some(total_lines),
            total_chars: Some(total_chars),
            blocks: Vec::new(),
        };
    }

    // `budget_tokens` is the content budget for this stream (headers already
    // reserved by the outer budget planner).
    let (head_budget, tail_budget) = if exit_status == Some(0) {
        let head = budget_tokens.saturating_mul(70) / 100;
        (head, budget_tokens.saturating_sub(head))
    } else {
        let head = budget_tokens.saturating_mul(25) / 100;
        (head, budget_tokens.saturating_sub(head))
    };
    let head_max_units = tokens_to_max_units(head_budget);
    let tail_max_units = tokens_to_max_units(tail_budget);

    let (head_count, _) = take_head_lines(&lines, head_max_units);
    let (tail_count, _) = take_tail_lines(&lines, tail_max_units);

    // If complete-line head and tail overlap or are adjacent (or either covers
    // all lines), merge into one continuous section without splitting.
    if head_count >= local_lines
        || tail_count >= local_lines
        || (head_count > 0
            && tail_count > 0
            && head_count.saturating_add(tail_count) >= local_lines)
    {
        return RenderedStream {
            truncated: false,
            total_lines: Some(total_lines),
            total_chars: Some(total_chars),
            blocks: vec![RenderedStreamBlock {
                header: single_header,
                body: source.text.to_string(),
            }],
        };
    }

    // Single ultra-long line fallback: check overlap on char ranges.
    if local_lines == 1 && head_count == 0 && tail_count == 0 {
        let line0 = lines[0];
        let line0_chars = line0.chars().count();
        let (head_slice, head_chars) = take_prefix_within_units(line0, head_max_units);
        let (tail_slice, tail_start_char, _) = take_suffix_within_units(line0, tail_max_units);
        if head_chars >= tail_start_char {
            return RenderedStream {
                truncated: false,
                total_lines: Some(total_lines),
                total_chars: Some(total_chars),
                blocks: vec![RenderedStreamBlock {
                    header: single_header,
                    body: source.text.to_string(),
                }],
            };
        }
        let mut blocks = Vec::with_capacity(2);
        if head_chars > 0 {
            blocks.push(RenderedStreamBlock {
                header: format!(
                    "{stream_name} head (line 1 of {total_lines}, partial line chars 0..{head_chars} of {line0_chars}):"
                ),
                body: head_slice.to_string(),
            });
        }
        if tail_start_char < line0_chars {
            blocks.push(RenderedStreamBlock {
                header: format!(
                    "{stream_name} tail (line {total_lines} of {total_lines}, partial line chars {tail_start_char}..{line0_chars} of {line0_chars}):"
                ),
                body: tail_slice.to_string(),
            });
        }
        return RenderedStream {
            truncated: true,
            total_lines: Some(total_lines),
            total_chars: Some(total_chars),
            blocks,
        };
    }

    let mut blocks = Vec::with_capacity(2);
    if head_count > 0 {
        blocks.push(RenderedStreamBlock {
            header: format!("{stream_name} head (lines 1-{head_count} of {total_lines}):"),
            body: lines[..head_count].join("\n"),
        });
    } else if let Some(&line0) = lines.first() {
        let line0_chars = line0.chars().count();
        let (head_slice, head_chars) = take_prefix_within_units(line0, head_max_units);
        if head_chars > 0 {
            blocks.push(RenderedStreamBlock {
                header: format!(
                    "{stream_name} head (line 1 of {total_lines}, partial line chars 0..{head_chars} of {line0_chars}):"
                ),
                body: head_slice.to_string(),
            });
        }
    }

    if tail_count > 0 {
        let tail_start_idx = local_lines - tail_count;
        let tail_start_line = total_lines.saturating_sub(tail_count).saturating_add(1);
        blocks.push(RenderedStreamBlock {
            header: format!(
                "{stream_name} tail (lines {tail_start_line}-{total_lines} of {total_lines}):"
            ),
            body: lines[tail_start_idx..].join("\n"),
        });
    } else if let Some(&last_line) = lines.last() {
        let (tail_slice, tail_start_char, last_line_chars) =
            take_suffix_within_units(last_line, tail_max_units);
        if tail_start_char < last_line_chars {
            blocks.push(RenderedStreamBlock {
                header: format!(
                    "{stream_name} tail (line {total_lines} of {total_lines}, partial line chars {tail_start_char}..{last_line_chars} of {last_line_chars}):"
                ),
                body: tail_slice.to_string(),
            });
        }
    }

    RenderedStream {
        truncated: true,
        total_lines: Some(total_lines),
        total_chars: Some(total_chars),
        blocks,
    }
}

fn take_head_lines(lines: &[&str], max_units: u64) -> (usize, u64) {
    let nl_units = char_token_units('\n');
    let mut used = 0u64;
    let mut count = 0usize;
    for (idx, line) in lines.iter().enumerate() {
        let line_units = text_token_units(line);
        let sep = if idx > 0 { nl_units } else { 0 };
        let next = used.saturating_add(sep).saturating_add(line_units);
        if next > max_units {
            break;
        }
        used = next;
        count += 1;
    }
    (count, used)
}

fn take_tail_lines(lines: &[&str], max_units: u64) -> (usize, u64) {
    let nl_units = char_token_units('\n');
    let mut used = 0u64;
    let mut count = 0usize;
    for (idx, line) in lines.iter().rev().enumerate() {
        let line_units = text_token_units(line);
        let sep = if idx > 0 { nl_units } else { 0 };
        let next = used.saturating_add(sep).saturating_add(line_units);
        if next > max_units {
            break;
        }
        used = next;
        count += 1;
    }
    (count, used)
}

fn take_prefix_within_units(line: &str, max_units: u64) -> (&str, usize) {
    let mut used = 0u64;
    let mut end_byte = 0usize;
    let mut char_count = 0usize;
    for (byte_idx, ch) in line.char_indices() {
        let next = used.saturating_add(char_token_units(ch));
        if next > max_units {
            break;
        }
        used = next;
        end_byte = byte_idx + ch.len_utf8();
        char_count += 1;
    }
    (&line[..end_byte], char_count)
}

fn take_suffix_within_units(line: &str, max_units: u64) -> (&str, usize, usize) {
    let total_chars = line.chars().count();
    let mut used = 0u64;
    let mut start_byte = line.len();
    let mut kept_chars = 0usize;
    for (byte_idx, ch) in line.char_indices().rev() {
        let next = used.saturating_add(char_token_units(ch));
        if next > max_units {
            break;
        }
        used = next;
        start_byte = byte_idx;
        kept_chars += 1;
    }
    let start_char = total_chars.saturating_sub(kept_chars);
    (&line[start_byte..], start_char, total_chars)
}

/// Utility used by batch rendering to estimate the token size of one stream
/// without copying.
pub(super) fn stream_tokens(source: &StreamSource<'_>) -> usize {
    units_to_tokens(text_token_units(source.text))
}
