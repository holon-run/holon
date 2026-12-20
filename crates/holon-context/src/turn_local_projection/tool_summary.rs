//! Tool result summarization, state continuity anchor extraction, and 3-part frozen recap generation.

use std::collections::BTreeSet;

use holon_provider::provider::ModelBlock;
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

pub const STATE_ANCHOR_OPEN_TAG: &str = "<state_anchor>";
pub const STATE_ANCHOR_CLOSE_TAG: &str = "</state_anchor>";
pub const STATE_ANCHOR_MAX_CHARS: usize = 1_200;
const MAX_FOOTPRINT_MODIFIED_FILES: usize = 24;
const MAX_FOOTPRINT_WORK_ITEM_RECEIPTS: usize = 12;
const RECAP_HEADER: &str =
    "Turn-local recap for older completed rounds (runtime-generated deterministic summary):";

#[derive(Debug, Clone)]
pub(super) struct FrozenRecapResult {
    pub(super) text: String,
    pub(super) carried_state_anchor: Option<String>,
    pub(super) carried_state_anchor_explicit: bool,
    pub(super) state_anchor_source: Option<&'static str>,
}

/// Sanitize untrusted model-authored text before embedding it inside the
/// runtime-generated recap so it cannot contain raw anchor tags or control chars.
fn sanitize_model_anchor_text(raw: &str, max_chars: usize) -> String {
    let stripped = strip_state_anchor_blocks(raw);
    let cleaned: String = stripped
        .chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
        .collect();
    truncate_receipt_text(cleaned.trim(), max_chars)
}

/// Frame untrusted model-authored anchor text with Markdown blockquotes so
/// model lines cannot spoof top-level runtime recap headers or round receipts.
fn format_quoted_model_anchor_section(anchor_text: &str) -> String {
    let quoted = anchor_text
        .lines()
        .map(|line| format!("> {}", line.trim_end()))
        .collect::<Vec<_>>()
        .join("\n");
    format!("[State continuity anchor (untrusted model note)]\n{quoted}")
}

/// Extract the last non-empty `<state_anchor>...</state_anchor>` payload from
/// text, stripping the tags and bounding the result to `<= 1,200` chars.
pub fn extract_last_state_anchor_tag(text: &str) -> Option<String> {
    let mut search_end = text.len();
    while let Some(close_idx) = text[..search_end].rfind(STATE_ANCHOR_CLOSE_TAG) {
        if let Some(open_idx) = text[..close_idx].rfind(STATE_ANCHOR_OPEN_TAG) {
            let content_start = open_idx + STATE_ANCHOR_OPEN_TAG.len();
            let inner = text[content_start..close_idx].trim();
            if !inner.is_empty() {
                let sanitized = sanitize_model_anchor_text(inner, STATE_ANCHOR_MAX_CHARS);
                if !sanitized.is_empty() {
                    return Some(sanitized);
                }
            }
            search_end = open_idx;
        } else {
            break;
        }
    }
    None
}

fn round_assistant_texts(round: &TurnRoundRecord) -> Vec<&str> {
    let block_texts = round
        .assistant_blocks
        .iter()
        .filter_map(|block| match block {
            ModelBlock::Text { text } => {
                let trimmed = text.trim();
                (!trimmed.is_empty()).then_some(trimmed)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    if !block_texts.is_empty() {
        return block_texts;
    }
    round
        .text_blocks
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .collect()
}

/// Extract the last `<state_anchor>...</state_anchor>` emitted in one completed
/// round's assistant text blocks.
pub fn extract_state_anchor_from_round(round: &TurnRoundRecord) -> Option<String> {
    round_assistant_texts(round)
        .into_iter()
        .rev()
        .find_map(extract_last_state_anchor_tag)
}

pub(super) fn resolve_state_continuity_anchor(
    newly_compacted_rounds: &[TurnRoundRecord],
    previous_carried_anchor: Option<&str>,
    previous_carried_explicit: bool,
) -> (Option<String>, bool, Option<&'static str>) {
    // Priority 1: latest explicit `<state_anchor>...</state_anchor>` in `rounds[old_cut..new_cut]`.
    if let Some(tag_anchor) = newly_compacted_rounds
        .iter()
        .rev()
        .find_map(extract_state_anchor_from_round)
    {
        return (Some(tag_anchor), true, Some("tag"));
    }

    // Priority 2: preserve an explicit `<state_anchor>` carried from an earlier
    // epoch rather than letting ordinary unanchored assistant prose overwrite it.
    if previous_carried_explicit {
        if let Some(carried) = previous_carried_anchor
            .map(|text| sanitize_model_anchor_text(text, STATE_ANCHOR_MAX_CHARS))
            .filter(|text| !text.is_empty())
        {
            return (Some(carried), true, Some("carried"));
        }
    }

    // Priority 3: fallback to the last 1-2 non-empty AssistantBlock::Text
    // segments in `rounds[old_cut..new_cut]` (combined limit <= 1,200 chars).
    let mut fallback_segments = Vec::new();
    for round in newly_compacted_rounds.iter().rev() {
        for text in round_assistant_texts(round).into_iter().rev() {
            let cleaned = strip_state_anchor_blocks(text);
            if !cleaned.is_empty() {
                fallback_segments.push(cleaned);
            }
            if fallback_segments.len() >= 2 {
                break;
            }
        }
        if fallback_segments.len() >= 2 {
            break;
        }
    }
    if !fallback_segments.is_empty() {
        fallback_segments.reverse();
        let combined = fallback_segments.join("\n\n");
        let sanitized = sanitize_model_anchor_text(&combined, STATE_ANCHOR_MAX_CHARS);
        if !sanitized.is_empty() {
            return (Some(sanitized), false, Some("assistant_text"));
        }
    }

    // Priority 4: pure tool-call slice carries forward the previous epoch's anchor.
    if let Some(carried) = previous_carried_anchor
        .map(|text| sanitize_model_anchor_text(text, STATE_ANCHOR_MAX_CHARS))
        .filter(|text| !text.is_empty())
    {
        return (Some(carried), previous_carried_explicit, Some("carried"));
    }

    (None, false, None)
}

fn push_unique_path(paths: &mut Vec<String>, seen: &mut BTreeSet<String>, raw: &str) {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "/dev/null" {
        return;
    }
    let normalized = trimmed
        .strip_prefix("a/")
        .or_else(|| trimmed.strip_prefix("b/"))
        .unwrap_or(trimmed);
    if normalized.is_empty() || normalized == "/dev/null" {
        return;
    }
    if seen.insert(normalized.to_string()) {
        paths.push(normalized.to_string());
    }
}

fn extract_paths_from_apply_patch_result(
    result: &Value,
    paths: &mut Vec<String>,
    seen: &mut BTreeSet<String>,
) {
    let Some(map) = result.as_object() else {
        return;
    };
    if let Some(changed_paths) = map.get("changed_paths").and_then(Value::as_array) {
        for item in changed_paths {
            if let Some(path) = item.as_str() {
                push_unique_path(paths, seen, path);
            }
        }
    }
    if let Some(changed_files) = map.get("changed_files").and_then(Value::as_array) {
        for item in changed_files {
            if let Some(obj) = item.as_object() {
                for key in ["path", "new_path", "previous_path", "old_path"] {
                    if let Some(path) = obj.get(key).and_then(Value::as_str) {
                        push_unique_path(paths, seen, path);
                    }
                }
            } else if let Some(path) = item.as_str() {
                push_unique_path(paths, seen, path);
            }
        }
    }
    if let Some(path) = map.get("path").and_then(Value::as_str) {
        push_unique_path(paths, seen, path);
    }
}

fn extract_paths_from_apply_patch_input(
    input: &Value,
    paths: &mut Vec<String>,
    seen: &mut BTreeSet<String>,
) {
    let patch_text = input
        .as_str()
        .or_else(|| input.get("patch").and_then(Value::as_str));
    let Some(patch_text) = patch_text else {
        return;
    };
    for line in patch_text.lines() {
        let trimmed = line.trim();
        for prefix in [
            "*** Update File: ",
            "*** Add File: ",
            "*** Delete File: ",
            "*** Move to: ",
        ] {
            if let Some(rest) = trimmed.strip_prefix(prefix) {
                push_unique_path(paths, seen, rest);
            }
        }
        if let Some(rest) = trimmed.strip_prefix("+++ ") {
            let path = rest.split('\t').next().unwrap_or(rest);
            push_unique_path(paths, seen, path);
        } else if let Some(rest) = trimmed.strip_prefix("--- ") {
            let path = rest.split('\t').next().unwrap_or(rest);
            push_unique_path(paths, seen, path);
        }
    }
}

fn collect_apply_patch_modified_files(rounds: &[TurnRoundRecord]) -> Vec<String> {
    let mut paths = Vec::new();
    let mut seen = BTreeSet::new();
    for round in rounds {
        for (index, envelope) in round.tool_result_envelopes.iter().enumerate() {
            if envelope.tool_name != tn::APPLY_PATCH || envelope.status != ToolResultStatus::Success
            {
                continue;
            }
            let before = paths.len();
            if let Some(result) = envelope.result.as_ref() {
                extract_paths_from_apply_patch_result(result, &mut paths, &mut seen);
            }
            if paths.len() == before {
                if let Some(call) = round
                    .tool_calls
                    .get(index)
                    .filter(|call| call.name == tn::APPLY_PATCH)
                {
                    extract_paths_from_apply_patch_input(&call.input, &mut paths, &mut seen);
                }
            }
        }
    }
    paths
}

fn collect_work_item_mutation_receipts(rounds: &[TurnRoundRecord]) -> Vec<String> {
    let mut receipts = Vec::new();
    for round in rounds {
        for envelope in &round.tool_result_envelopes {
            if envelope.status != ToolResultStatus::Success {
                continue;
            }
            if matches!(
                envelope.tool_name.as_str(),
                tn::CREATE_WORK_ITEM
                    | tn::PICK_WORK_ITEM
                    | tn::UPDATE_WORK_ITEM
                    | tn::COMPLETE_WORK_ITEM
            ) {
                receipts.push(format!(
                    "  - Round {}: {}",
                    round.round,
                    summarize_tool_result_envelope(envelope)
                ));
            }
        }
    }
    receipts
}

fn build_footprint_block(rounds: &[TurnRoundRecord], max_tokens: usize) -> Option<String> {
    if max_tokens < 16 {
        return None;
    }
    let modified_files = collect_apply_patch_modified_files(rounds);
    let work_item_receipts = collect_work_item_mutation_receipts(rounds);
    if modified_files.is_empty() && work_item_receipts.is_empty() {
        return None;
    }
    let header = "[Changed files and work item footprint]";
    let format_block = |file_limit: usize, wi_limit: usize| -> Option<String> {
        if file_limit == 0 && wi_limit == 0 {
            return None;
        }
        let mut lines = vec![header.to_string()];
        if file_limit > 0 && !modified_files.is_empty() {
            let take = file_limit.min(modified_files.len());
            let start = modified_files.len().saturating_sub(take);
            let omitted = start;
            let list = modified_files[start..].join(", ");
            if omitted > 0 {
                lines.push(format!(
                    "- Modified files (ApplyPatch, latest {take} of {}): {list} (+{omitted} earlier)",
                    modified_files.len()
                ));
            } else {
                lines.push(format!("- Modified files (ApplyPatch): {list}"));
            }
        }
        if wi_limit > 0 && !work_item_receipts.is_empty() {
            let take = wi_limit.min(work_item_receipts.len());
            let start = work_item_receipts.len().saturating_sub(take);
            let omitted = start;
            if omitted > 0 {
                lines.push(format!(
                    "- WorkItem mutations (latest {take} of {}, +{omitted} earlier):",
                    work_item_receipts.len()
                ));
            } else {
                lines.push("- WorkItem mutations:".to_string());
            }
            lines.extend(work_item_receipts[start..].iter().cloned());
        }
        Some(lines.join("\n"))
    };

    let mut file_limit = modified_files.len().min(MAX_FOOTPRINT_MODIFIED_FILES);
    let mut wi_limit = work_item_receipts
        .len()
        .min(MAX_FOOTPRINT_WORK_ITEM_RECEIPTS);
    while file_limit > 0 || wi_limit > 0 {
        if let Some(block) = format_block(file_limit, wi_limit) {
            if estimate_text_tokens(&block) <= max_tokens {
                return Some(block);
            }
        }
        if wi_limit > 1 {
            wi_limit /= 2;
        } else if file_limit > 4 {
            file_limit /= 2;
        } else if wi_limit > 0 {
            wi_limit = 0;
        } else if file_limit > 1 {
            file_limit = 1;
        } else {
            break;
        }
    }
    None
}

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

/// Remove the model-authored state-anchor protocol block from text that is
/// shown to an operator or projected back into a future model request.
///
/// The raw assistant blocks remain available on `TurnRoundRecord` for anchor
/// extraction and audit purposes. This helper is for the visible projection
/// boundary only.
pub fn strip_state_anchor_blocks(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open_idx) = rest.find(STATE_ANCHOR_OPEN_TAG) {
        out.push_str(&rest[..open_idx]);
        let after_open = &rest[open_idx + STATE_ANCHOR_OPEN_TAG.len()..];
        let close_idx = after_open.find(STATE_ANCHOR_CLOSE_TAG);
        let next_open_idx = after_open.find(STATE_ANCHOR_OPEN_TAG);
        match (close_idx, next_open_idx) {
            (Some(close_idx), Some(next_open_idx)) if next_open_idx < close_idx => {
                // Treat a nested opening marker as evidence that the first
                // marker was malformed. Preserve the visible prefix and scan
                // the later marker independently.
                out.push_str(&after_open[..next_open_idx]);
                rest = &after_open[next_open_idx..];
            }
            (Some(close_idx), _) => {
                rest = &after_open[close_idx + STATE_ANCHOR_CLOSE_TAG.len()..];
            }
            (None, _) => {
                // A malformed model response must not hide the rest of the
                // visible report. Remove the protocol marker and preserve the
                // tail while continuing to scan for later complete blocks.
                rest = after_open;
            }
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

pub(super) fn build_round_recap_line(round: &TurnRoundRecord) -> String {
    let assistant_text = round
        .text_blocks
        .iter()
        .map(|text| strip_state_anchor_blocks(text))
        .map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let assistant_preview = if assistant_text.is_empty() {
        None
    } else {
        let escaped = assistant_text.replace('"', "'");
        Some(truncate_preview(&escaped, RECAP_TEXT_PREVIEW_LIMIT))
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

    let fallback = format!(
        "{RECAP_HEADER}\n- {} older rounds compacted; consult transcript or referenced artifacts if exact details are needed.",
        rounds.len()
    );
    if estimate_text_tokens(&fallback) > recap_budget {
        if estimate_text_tokens(RECAP_HEADER) <= recap_budget {
            return RECAP_HEADER.to_string();
        }
        return String::new();
    }

    render_round_recap_with_prefix(RECAP_HEADER, rounds, recap_budget)
        .unwrap_or_else(|| RECAP_HEADER.to_string())
}

fn render_round_recap_with_precomputed_lines(
    prefix: &str,
    all_lines: &[String],
    recap_budget: usize,
) -> Option<String> {
    if estimate_text_tokens(prefix) > recap_budget {
        return None;
    }
    let prefix_tokens = estimate_text_tokens(prefix);
    let all_lines_tokens: usize = all_lines
        .iter()
        .map(|line| estimate_text_tokens(line).saturating_add(1))
        .sum();
    if prefix_tokens.saturating_add(all_lines_tokens) <= recap_budget {
        let full_recap = format!("{prefix}\n{}", all_lines.join("\n"));
        if estimate_text_tokens(&full_recap) <= recap_budget {
            return Some(full_recap);
        }
    }

    let omission_placeholder =
        "- Older compacted rounds omitted from this recap due to budget: 9999";
    let omission_overhead = estimate_text_tokens(omission_placeholder).saturating_add(1);
    let mut kept_reversed: Vec<&str> = Vec::new();
    let mut running_tokens = prefix_tokens;
    let mut omitted = 0usize;
    for (idx, line) in all_lines.iter().enumerate().rev() {
        let line_tokens = estimate_text_tokens(line).saturating_add(1);
        let need_omission = if idx > 0 { omission_overhead } else { 0 };
        if running_tokens
            .saturating_add(line_tokens)
            .saturating_add(need_omission)
            > recap_budget
        {
            omitted = idx + 1;
            break;
        }
        running_tokens = running_tokens.saturating_add(line_tokens);
        kept_reversed.push(line.as_str());
    }

    let render = |kept_reversed: &[&str], omitted: usize| -> String {
        let mut lines = Vec::with_capacity(kept_reversed.len() + usize::from(omitted > 0) + 1);
        lines.push(prefix.to_string());
        if omitted > 0 {
            lines.push(format!(
                "- Older compacted rounds omitted from this recap due to budget: {omitted}"
            ));
        }
        lines.extend(kept_reversed.iter().rev().map(|line| (*line).to_string()));
        lines.join("\n")
    };

    // Trim any boundary rounding discrepancy without quadratic re-joins.
    while !kept_reversed.is_empty() {
        let recap = render(&kept_reversed, omitted);
        if estimate_text_tokens(&recap) <= recap_budget {
            return Some(recap);
        }
        kept_reversed.pop();
        omitted = omitted.saturating_add(1);
    }
    let recap_only_omitted = render(&[], omitted);
    if estimate_text_tokens(&recap_only_omitted) <= recap_budget {
        return Some(recap_only_omitted);
    }
    Some(prefix.to_string())
}

fn render_round_recap_with_prefix(
    prefix: &str,
    rounds: &[TurnRoundRecord],
    recap_budget: usize,
) -> Option<String> {
    let all_lines = rounds
        .iter()
        .map(build_round_recap_line)
        .collect::<Vec<_>>();
    render_round_recap_with_precomputed_lines(prefix, &all_lines, recap_budget)
}

/// Assemble the deterministic 3-part `frozen_recap` when advancing
/// `ActiveCompactionCut` from `old_cut` to `new_cut`:
/// 1. State continuity anchor (`<state_anchor>` tag > explicit carried > last 1-2 assistant texts > carried).
/// 2. Bounded changed files (`ApplyPatch`) and successful `WorkItem` mutation footprint across `rounds[..new_cut]`.
/// 3. Reverse-prioritized, forward-rendered round tool receipt stream across `rounds[..new_cut]`.
pub(super) fn build_frozen_compacted_recap(
    rounds: &[TurnRoundRecord],
    precomputed_recap_lines: &[String],
    old_cut: usize,
    new_cut: usize,
    previous_carried_anchor: Option<&str>,
    previous_carried_explicit: bool,
    recap_budget: usize,
) -> FrozenRecapResult {
    let clamped_new_cut = new_cut.min(rounds.len());
    let clamped_old_cut = old_cut.min(clamped_new_cut);
    let all_compacted = &rounds[..clamped_new_cut];
    let newly_compacted = &rounds[clamped_old_cut..clamped_new_cut];
    let (carried_state_anchor, carried_state_anchor_explicit, state_anchor_source) =
        resolve_state_continuity_anchor(
            newly_compacted,
            previous_carried_anchor,
            previous_carried_explicit,
        );

    let header_tokens = estimate_text_tokens(RECAP_HEADER);
    if all_compacted.is_empty() || header_tokens > recap_budget {
        return FrozenRecapResult {
            text: String::new(),
            carried_state_anchor,
            carried_state_anchor_explicit,
            state_anchor_source,
        };
    }

    let compacted_lines = &precomputed_recap_lines[..clamped_new_cut];
    let last_round_line_tokens = compacted_lines
        .last()
        .map(|line| estimate_text_tokens(line).saturating_add(1))
        .unwrap_or(0);

    // Budget Part 1 (anchor) and Part 2 (footprint) independently so an
    // oversized footprint never evicts the state continuity anchor.
    let prefix_headroom = recap_budget
        .saturating_sub(header_tokens)
        .saturating_sub(last_round_line_tokens)
        .saturating_sub(4);

    let anchor_section = carried_state_anchor.as_deref().and_then(|anchor| {
        let full = format_quoted_model_anchor_section(anchor);
        if estimate_text_tokens(&full) <= prefix_headroom {
            Some(full)
        } else {
            let max_anchor_tokens = prefix_headroom.saturating_mul(2) / 3;
            let max_chars = max_anchor_tokens.saturating_sub(14).saturating_mul(4);
            (max_chars >= 48)
                .then(|| {
                    format_quoted_model_anchor_section(&truncate_receipt_text(anchor, max_chars))
                })
                .filter(|section| estimate_text_tokens(section) <= prefix_headroom)
        }
    });
    let anchor_tokens = anchor_section
        .as_deref()
        .map(|section| estimate_text_tokens(section).saturating_add(2))
        .unwrap_or(0);
    let footprint_budget = prefix_headroom.saturating_sub(anchor_tokens);
    let footprint_block = build_footprint_block(all_compacted, footprint_budget);

    let mut sections = vec![RECAP_HEADER.to_string()];
    if let Some(anchor) = anchor_section {
        sections.push(anchor);
    }
    if let Some(footprint) = footprint_block {
        sections.push(footprint);
    }
    let mut prefix = sections.join("\n\n");
    if estimate_text_tokens(&prefix) > recap_budget {
        // Under extreme budget pressure, still try keeping anchor before falling back to header only.
        let header_plus_anchor = carried_state_anchor
            .as_deref()
            .and_then(|anchor| {
                let remaining = recap_budget
                    .saturating_sub(header_tokens)
                    .saturating_sub(16);
                let max_chars = remaining.saturating_mul(4);
                (max_chars >= 48).then(|| {
                    format!(
                        "{RECAP_HEADER}\n\n{}",
                        format_quoted_model_anchor_section(&truncate_receipt_text(
                            anchor, max_chars
                        ))
                    )
                })
            })
            .filter(|text| estimate_text_tokens(text) <= recap_budget);
        prefix = header_plus_anchor.unwrap_or_else(|| RECAP_HEADER.to_string());
    }

    let text = render_round_recap_with_precomputed_lines(&prefix, compacted_lines, recap_budget)
        .unwrap_or_else(|| build_compacted_round_recap(all_compacted, recap_budget));

    FrozenRecapResult {
        text,
        carried_state_anchor,
        carried_state_anchor_explicit,
        state_anchor_source,
    }
}
