//! Tool result summarization and round recap generation.

use serde_json::Value;

use holon_tools::{
    helpers::command_digest,
    names as tn,
    spec::{ToolResultEnvelope, ToolResultStatus},
    summary::tool_result_summary,
    ToolCall,
};

use super::{
    estimate_text_tokens, find_output_ref, truncate_receipt_text, TurnRoundRecord,
    RECAP_TEXT_PREVIEW_LIMIT,
};
use crate::checkpoint_prompts::truncate_preview;

fn format_recap_recovery_hint(hint: &str) -> Option<String> {
    let normalized = hint.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        return None;
    }
    Some(truncate_receipt_text(&normalized, RECAP_TEXT_PREVIEW_LIMIT))
}

fn result_is_truncated(value: &Value) -> bool {
    match value {
        Value::Object(map) => {
            [
                "truncated",
                "content_truncated",
                "output_truncated",
                "initial_output_truncated",
            ]
            .iter()
            .any(|key| map.get(*key).and_then(Value::as_bool) == Some(true))
                || map.values().any(result_is_truncated)
        }
        Value::Array(values) => values.iter().any(result_is_truncated),
        _ => false,
    }
}

fn truncated_output_ref(envelope: &ToolResultEnvelope) -> Option<&str> {
    let result = envelope.result.as_ref()?;
    if !result_is_truncated(result) {
        return None;
    }
    find_output_ref(result)
}

fn summarize_tool_result_envelope(envelope: &ToolResultEnvelope) -> String {
    let mut rendered = match envelope.status {
        ToolResultStatus::Deferred => {
            format!(
                "{} deferred: {}",
                envelope.tool_name,
                tool_result_summary(envelope)
            )
        }
        ToolResultStatus::Error => {
            let error = envelope.error.as_ref();
            let kind = error
                .map(|error| error.kind.as_str())
                .unwrap_or("tool_execution_failed");
            let mut summary = format!(
                "{} error {}: {}",
                envelope.tool_name,
                kind,
                tool_result_summary(envelope)
            );
            if let Some(hint) = error
                .and_then(|error| error.recovery_hint.as_deref())
                .and_then(format_recap_recovery_hint)
            {
                summary.push_str(&format!(" recovery_hint=\"{hint}\""));
            }
            summary
        }
        ToolResultStatus::Success => {
            format!("{} {}", envelope.tool_name, tool_result_summary(envelope))
        }
    };
    if let Some(output_ref) = truncated_output_ref(envelope) {
        if !rendered.contains(output_ref) {
            rendered.push_str(&format!(" output_ref={output_ref}"));
        }
    }
    rendered
}

pub(super) fn build_round_recap_line(round: &TurnRoundRecord) -> String {
    let assistant_text = round
        .text_blocks
        .iter()
        .map(|text| text.trim())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let assistant_preview = if assistant_text.is_empty() {
        None
    } else {
        Some(truncate_preview(&assistant_text, RECAP_TEXT_PREVIEW_LIMIT))
    };
    let tool_calls = round
        .tool_calls
        .iter()
        .map(|call| call.name.as_str())
        .collect::<Vec<_>>();
    let tool_results = round
        .tool_result_envelopes
        .iter()
        .map(summarize_tool_result_envelope)
        .collect::<Vec<_>>();

    let mut parts = Vec::new();
    if let Some(preview) = assistant_preview {
        parts.push(format!("assistant=\"{preview}\""));
    }
    if !tool_calls.is_empty() {
        parts.push(format!("tool_calls=[{}]", tool_calls.join(", ")));
    }
    let command_receipts = round
        .tool_calls
        .iter()
        .filter_map(command_recap_receipt)
        .collect::<Vec<_>>();
    if !command_receipts.is_empty() {
        parts.push(format!(
            "recoverable_command_inputs=[{}]",
            command_receipts.join(", ")
        ));
    }
    if !tool_results.is_empty() {
        parts.push(format!("results=[{}]", tool_results.join(" | ")));
    }
    if !round.follow_up_user_texts.is_empty() {
        parts.push(format!(
            "follow_up_user_texts={}",
            round.follow_up_user_texts.len()
        ));
    }

    let detail = if parts.is_empty() {
        "no compactable detail".into()
    } else {
        parts.join("; ")
    };
    format!("- Round {}: {}", round.round, detail)
}

fn command_recap_receipt(call: &ToolCall) -> Option<String> {
    match call.name.as_str() {
        tn::EXEC_COMMAND => {
            let cmd = call.input.get("cmd").and_then(Value::as_str)?;
            Some(format!(
                "ExecCommand tool_call_id={} cmd_digest={}",
                call.id,
                command_digest(cmd)
            ))
        }
        tn::EXEC_COMMAND_BATCH => {
            let items = call.input.get("items").and_then(Value::as_array)?;
            let refs = items
                .iter()
                .enumerate()
                .filter_map(|(offset, item)| {
                    let cmd = item.get("cmd").and_then(Value::as_str)?;
                    Some(format!(
                        "item={} cmd_digest={}",
                        offset + 1,
                        command_digest(cmd)
                    ))
                })
                .collect::<Vec<_>>();
            (!refs.is_empty()).then(|| {
                format!(
                    "ExecCommandBatch tool_call_id={} {}",
                    call.id,
                    refs.join(" | ")
                )
            })
        }
        _ => None,
    }
}

pub(super) fn build_compacted_round_recap(
    rounds: &[TurnRoundRecord],
    recap_budget: usize,
) -> String {
    if rounds.is_empty() {
        return String::new();
    }

    let header =
        "Turn-local recap for older completed rounds (runtime-generated deterministic summary):";
    let fallback = format!(
        "{header}\n- {} older rounds compacted; consult transcript or referenced artifacts if exact details are needed.",
        rounds.len()
    );
    if estimate_text_tokens(&fallback) > recap_budget {
        if estimate_text_tokens(header) <= recap_budget {
            return header.to_string();
        }
        return String::new();
    }

    let all_lines = rounds
        .iter()
        .map(build_round_recap_line)
        .collect::<Vec<_>>();
    let full_recap = format!("{header}\n{}", all_lines.join("\n"));
    if estimate_text_tokens(&full_recap) <= recap_budget {
        return full_recap;
    }

    let render = |kept_reversed: &[&str], omitted: usize| -> String {
        let mut lines = Vec::with_capacity(kept_reversed.len() + usize::from(omitted > 0) + 1);
        lines.push(header.to_string());
        if omitted > 0 {
            lines.push(format!(
                "- Older compacted rounds omitted from this recap due to budget: {omitted}"
            ));
        }
        lines.extend(kept_reversed.iter().rev().map(|line| (*line).to_string()));
        lines.join("\n")
    };

    let mut kept_reversed: Vec<&str> = Vec::new();
    let mut omitted = 0usize;
    for (idx, line) in all_lines.iter().enumerate().rev() {
        let mut candidate_kept = kept_reversed.clone();
        candidate_kept.push(line.as_str());
        let candidate = render(&candidate_kept, idx);
        if estimate_text_tokens(&candidate) > recap_budget {
            omitted = idx + 1;
            break;
        }
        kept_reversed = candidate_kept;
    }

    let recap = render(&kept_reversed, omitted);
    if estimate_text_tokens(&recap) <= recap_budget {
        return recap;
    }
    let without_omission = render(&kept_reversed, 0);
    if estimate_text_tokens(&without_omission) <= recap_budget {
        return without_omission;
    }
    header.to_string()
}
