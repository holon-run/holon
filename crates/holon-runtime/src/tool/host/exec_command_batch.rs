use super::serialize_success;
use crate::runtime::RuntimeHandle;
use crate::tool::spec::ToolExecutionContext;
use crate::tool::ToolResult;
use crate::types::AuthorityClass;
use crate::types::CommandTaskSpec;
use crate::types::ExecCommandBatchItemResult;
use crate::types::ExecCommandBatchItemStatus;
use crate::types::ExecCommandBatchResult;
use crate::types::ExecCommandOutcome;
use anyhow::Result;
use serde_json::Value;
use std::time::Instant;

pub(crate) use holon_tools::builtins::exec_command_batch::*;

pub(crate) async fn execute(
    runtime: &RuntimeHandle,
    _agent_id: &str,
    authority_class: &AuthorityClass,
    input: &Value,
    context: &ToolExecutionContext,
) -> Result<ToolResult> {
    let args = parse_batch_args(input)?;
    validate_batch_shape(&args)?;

    let ExecCommandBatchArgs {
        items,
        stop_on_error,
        workdir,
        shell,
        login,
        yield_time_ms,
        max_output_tokens,
    } = args;

    let defaults = ExecCommandBatchDefaults {
        workdir,
        shell,
        login,
        yield_time_ms,
        max_output_tokens,
    };
    let stop_on_error = stop_on_error.unwrap_or(false);
    let mut results = Vec::with_capacity(items.len());
    let mut captures = Vec::new();
    let mut stop_requested = false;

    for (offset, item) in items.into_iter().enumerate() {
        let index = offset + 1;
        let item = apply_batch_defaults(item, &defaults);
        if stop_requested {
            results.push(ExecCommandBatchItemResult {
                index,
                cmd: item.cmd,
                status: ExecCommandBatchItemStatus::Skipped,
                result: None,
                error_kind: Some("skipped_after_previous_error".into()),
                error_message: Some("skipped because stop_on_error was set".into()),
                duration_ms: None,
            });
            continue;
        }

        let (item_result, capture) =
            execute_batch_item(runtime, authority_class, index, item, input, context).await?;
        if let Some(capture) = capture {
            captures.push((index, capture));
        }
        if stop_on_error
            && matches!(
                item_result.status,
                ExecCommandBatchItemStatus::Failed | ExecCommandBatchItemStatus::Rejected
            )
        {
            stop_requested = true;
        }
        results.push(item_result);
    }

    let completed_count = results
        .iter()
        .filter(|item| item.status == ExecCommandBatchItemStatus::Completed)
        .count();
    let failed_count = results
        .iter()
        .filter(|item| item.status == ExecCommandBatchItemStatus::Failed)
        .count();
    let rejected_count = results
        .iter()
        .filter(|item| item.status == ExecCommandBatchItemStatus::Rejected)
        .count();
    let skipped_count = results
        .iter()
        .filter(|item| item.status == ExecCommandBatchItemStatus::Skipped)
        .count();
    let item_count = results.len();
    let mut batch_result = ExecCommandBatchResult {
        item_count,
        completed_count,
        failed_count,
        rejected_count,
        skipped_count,
        stop_on_error,
        items: results,
        summary_text: Some(format!(
            "{NAME} completed {completed_count}/{item_count} items"
        )),
    };
    trim_spilled_batch_previews_for_envelope_budget(&mut batch_result);
    let mut outcome = serialize_success(NAME, &batch_result)?;
    if !captures.is_empty() {
        outcome.model_render_payload = Some(
            crate::tool::spec::ModelRenderPayload::ExecCommandBatch(captures),
        );
    }
    Ok(outcome)
}

/// Keep persisted multi-item `ExecCommandBatch` envelopes compact when spilled
/// previews would otherwise push the canonical pretty-printed envelope past the
/// 4,096-character recovery spill threshold (`attach_result_recovery`).
///
/// - Previews are left untouched whenever the serialized envelope already fits
///   in `<= 4,096` chars.
/// - When over budget and trimming spilled previews can bring the envelope
///   within `<= 4,096` chars (keeping at least 1 char per non-empty preview),
///   binary-searches the largest shared per-stream cap that fits.
/// - When structural batch metadata alone already exceeds `4,096` chars (e.g.
///   many items or long inline commands), only trims spilled previews if their
///   aggregate exceeds 1,024 chars, distributing a compact 512-char preview
///   budget across spilled streams (floor 16 chars so non-empty previews stay
///   non-empty, without the old 64-char floor that bloated 12-item batches).
fn trim_spilled_batch_previews_for_envelope_budget(batch: &mut ExecCommandBatchResult) {
    // Leave a small margin for `"output_ref": "tool_execution:<id>:output"`
    // added later by `attach_result_recovery`.
    const MAX_CANONICAL_ENVELOPE_CHARS: usize = 4_096 - 128;
    const TOTAL_SPILLED_PREVIEW_TRIGGER_CHARS: usize = 1_024;
    const OVERFLOW_SPILLED_PREVIEW_BUDGET_CHARS: usize = 512;
    const MIN_NON_EMPTY_PREVIEW_CHARS: usize = 16;

    let (spilled_streams, total_spilled_chars, max_preview_chars) = spilled_preview_stats(batch);
    if spilled_streams == 0 || max_preview_chars == 0 {
        return;
    }
    if serialized_batch_envelope_chars(batch) <= MAX_CANONICAL_ENVELOPE_CHARS {
        return;
    }

    let original = batch.clone();
    let mut low = 1usize;
    let mut high = max_preview_chars;
    let mut best_fit_cap: Option<usize> = None;
    while low <= high {
        let mid = low + (high - low) / 2;
        let mut candidate = original.clone();
        cap_spilled_batch_previews(&mut candidate, mid);
        if serialized_batch_envelope_chars(&candidate) <= MAX_CANONICAL_ENVELOPE_CHARS {
            best_fit_cap = Some(mid);
            low = mid.saturating_add(1);
        } else {
            high = mid - 1;
        }
    }

    if let Some(cap) = best_fit_cap {
        cap_spilled_batch_previews(batch, cap);
    } else if spilled_streams > 1 && total_spilled_chars > TOTAL_SPILLED_PREVIEW_TRIGGER_CHARS {
        let compact_cap = (OVERFLOW_SPILLED_PREVIEW_BUDGET_CHARS / spilled_streams)
            .max(MIN_NON_EMPTY_PREVIEW_CHARS);
        cap_spilled_batch_previews(batch, compact_cap);
    }
}

fn spilled_preview_stats(batch: &ExecCommandBatchResult) -> (usize, usize, usize) {
    let mut spilled_streams = 0usize;
    let mut total_chars = 0usize;
    let mut max_chars = 0usize;
    for item in &batch.items {
        if let Some(exec) = item.result.as_ref() {
            if let ExecCommandOutcome::Completed {
                stdout_preview,
                stderr_preview,
                stdout_artifact,
                stderr_artifact,
                ..
            } = &exec.outcome
            {
                if stdout_artifact.is_some() {
                    spilled_streams += 1;
                    let chars = stdout_preview.as_deref().map_or(0, |s| s.chars().count());
                    total_chars += chars;
                    max_chars = max_chars.max(chars);
                }
                if stderr_artifact.is_some() {
                    spilled_streams += 1;
                    let chars = stderr_preview.as_deref().map_or(0, |s| s.chars().count());
                    total_chars += chars;
                    max_chars = max_chars.max(chars);
                }
            }
        }
    }
    (spilled_streams, total_chars, max_chars)
}

fn cap_spilled_batch_previews(batch: &mut ExecCommandBatchResult, per_stream_cap: usize) {
    for item in &mut batch.items {
        let Some(exec) = item.result.as_mut() else {
            continue;
        };
        if let ExecCommandOutcome::Completed {
            stdout_preview,
            stderr_preview,
            stdout_artifact,
            stderr_artifact,
            ..
        } = &mut exec.outcome
        {
            if stdout_artifact.is_some() {
                if let Some(preview) = stdout_preview.as_mut() {
                    if preview.chars().count() > per_stream_cap {
                        *preview = preview.chars().take(per_stream_cap).collect();
                    }
                }
            }
            if stderr_artifact.is_some() {
                if let Some(preview) = stderr_preview.as_mut() {
                    if preview.chars().count() > per_stream_cap {
                        *preview = preview.chars().take(per_stream_cap).collect();
                    }
                }
            }
        }
    }
}

fn serialized_batch_envelope_chars(batch: &ExecCommandBatchResult) -> usize {
    serialize_success(NAME, batch)
        .ok()
        .and_then(|outcome| serde_json::to_string_pretty(&outcome.envelope).ok())
        .map_or(usize::MAX, |pretty| pretty.chars().count())
}

async fn execute_batch_item(
    runtime: &RuntimeHandle,
    authority_class: &AuthorityClass,
    index: usize,
    item: ExecCommandBatchItemArgs,
    input: &Value,
    context: &ToolExecutionContext,
) -> Result<(
    ExecCommandBatchItemResult,
    Option<crate::tool::spec::ExecCommandStreamCapture>,
)> {
    let started = Instant::now();
    let cmd = item.cmd.clone();
    let spec = CommandTaskSpec {
        cmd: item.cmd,
        workdir: item.workdir,
        shell: item.shell,
        login: item.login.unwrap_or(true),
        tty: false,
        yield_time_ms: item.yield_time_ms.unwrap_or(DEFAULT_BATCH_YIELD_TIME_MS),
        max_output_tokens: item.max_output_tokens,
        accepts_input: false,
        terminal_reentry: false,
    };

    Ok(
        match runtime
            .managed_tasks()
            .execute_exec_command_once_with_capture(spec, authority_class, context, NAME, input)
            .await
        {
            Ok(execution) => {
                let status = match execution.result.outcome {
                    ExecCommandOutcome::Completed { exit_status, .. } if exit_status == Some(0) => {
                        ExecCommandBatchItemStatus::Completed
                    }
                    ExecCommandOutcome::Completed { .. } => ExecCommandBatchItemStatus::Failed,
                    ExecCommandOutcome::PromotedToTask { .. } => ExecCommandBatchItemStatus::Failed,
                    ExecCommandOutcome::AlreadyRunning { .. } => ExecCommandBatchItemStatus::Failed,
                };
                (
                    ExecCommandBatchItemResult {
                        index,
                        cmd,
                        status,
                        result: Some(execution.result),
                        error_kind: None,
                        error_message: None,
                        duration_ms: Some(started.elapsed().as_millis() as u64),
                    },
                    execution.capture,
                )
            }
            Err(error) if error.is::<crate::tool::spec::ExternalCommandRegistrationFailed>() => {
                return Err(error);
            }
            Err(error) => {
                let tool_error = crate::tool::tool_error_from_anyhow(&error);
                (
                    ExecCommandBatchItemResult {
                        index,
                        cmd,
                        status: ExecCommandBatchItemStatus::Failed,
                        result: None,
                        error_kind: Some(tool_error.kind),
                        error_message: Some(tool_error.message),
                        duration_ms: Some(started.elapsed().as_millis() as u64),
                    },
                    None,
                )
            }
        },
    )
}
