//! Tool result summarization, changed-file footprint, and frozen recap generation.

use std::collections::{BTreeMap, BTreeSet};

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

const MAX_FOOTPRINT_MODIFIED_FILES: usize = 24;
const MAX_FOOTPRINT_WORK_ITEM_RECEIPTS: usize = 12;
const RECAP_HEADER: &str =
    "Turn-local recap for older completed rounds (runtime-generated deterministic summary):";

#[derive(Debug, Clone)]
pub(super) struct FrozenRecapResult {
    pub(super) text: String,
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

fn normalize_work_item_objective(raw: &str) -> Option<String> {
    let normalized = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace('"', "'");
    (!normalized.is_empty()).then(|| truncate_receipt_text(&normalized, 100))
}

fn collect_work_item_footprint(rounds: &[TurnRoundRecord]) -> (Option<String>, Vec<String>) {
    let mut receipts = Vec::new();
    let mut objectives_by_id: BTreeMap<String, String> = BTreeMap::new();
    let mut completed_ids: BTreeSet<String> = BTreeSet::new();
    let mut active_focus_id: Option<String> = None;

    for round in rounds {
        for (idx, envelope) in round.tool_result_envelopes.iter().enumerate() {
            if envelope.status != ToolResultStatus::Success {
                continue;
            }
            if !matches!(
                envelope.tool_name.as_str(),
                tn::CREATE_WORK_ITEM
                    | tn::PICK_WORK_ITEM
                    | tn::UPDATE_WORK_ITEM
                    | tn::COMPLETE_WORK_ITEM
            ) {
                continue;
            }
            let matching_call = round
                .tool_calls
                .get(idx)
                .filter(|call| call.name == envelope.tool_name);
            let result = envelope.result.as_ref();
            let wi_obj = result
                .and_then(|res| {
                    res.get("work_item")
                        .or_else(|| res.get("current_work_item"))
                })
                .and_then(Value::as_object);
            let id = wi_obj
                .and_then(|wi| wi.get("id"))
                .and_then(Value::as_str)
                .or_else(|| {
                    result
                        .and_then(|res| res.get("current_work_item_id"))
                        .and_then(Value::as_str)
                })
                .or_else(|| {
                    result
                        .and_then(|res| res.get("work_item_id"))
                        .and_then(Value::as_str)
                })
                .or_else(|| {
                    matching_call
                        .and_then(|call| call.input.get("work_item_id"))
                        .and_then(Value::as_str)
                })
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned);

            let objective = wi_obj
                .and_then(|wi| wi.get("objective"))
                .and_then(Value::as_str)
                .or_else(|| {
                    matching_call
                        .and_then(|call| call.input.get("objective"))
                        .and_then(Value::as_str)
                })
                .and_then(normalize_work_item_objective);

            if let (Some(id), Some(obj)) = (&id, &objective) {
                objectives_by_id.insert(id.clone(), obj.clone());
            }

            let is_completed = (envelope.tool_name == tn::COMPLETE_WORK_ITEM
                && result
                    .and_then(|res| res.get("completed_transition"))
                    .and_then(Value::as_bool)
                    != Some(false))
                || wi_obj
                    .and_then(|wi| wi.get("state"))
                    .and_then(Value::as_str)
                    .is_some_and(|state| state.eq_ignore_ascii_case("completed"));

            if is_completed {
                if let Some(id) = &id {
                    completed_ids.insert(id.clone());
                }
                if let Some(resumed_id) = result
                    .and_then(|res| res.get("continuation_resumed"))
                    .and_then(|cont| cont.get("active_work_item_id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|resumed| !resumed.is_empty())
                {
                    active_focus_id = Some(resumed_id.to_owned());
                } else if active_focus_id.as_deref() == id.as_deref() {
                    active_focus_id = None;
                }
            } else {
                if let Some(id) = &id {
                    completed_ids.remove(id);
                }
                match envelope.tool_name.as_str() {
                    tn::PICK_WORK_ITEM => {
                        let terminal_transition = result
                            .and_then(|res| res.get("terminal_transition"))
                            .and_then(Value::as_bool)
                            == Some(true);
                        if !terminal_transition {
                            if let Some(id) = &id {
                                active_focus_id = Some(id.clone());
                            }
                        }
                    }
                    tn::CREATE_WORK_ITEM | tn::UPDATE_WORK_ITEM => {
                        let is_current = wi_obj
                            .and_then(|wi| wi.get("is_current"))
                            .and_then(Value::as_bool)
                            == Some(true);
                        if is_current || active_focus_id.is_none() {
                            if let Some(id) = &id {
                                active_focus_id = Some(id.clone());
                            }
                        }
                    }
                    _ => {}
                }
            }

            let mut summary = summarize_tool_result_envelope(envelope);
            if let Some(id) = &id {
                if !summary.contains(id.as_str()) {
                    summary.push_str(&format!(" id={id}"));
                }
            }
            if !summary.contains("objective=") {
                if let Some(obj) = id
                    .as_ref()
                    .and_then(|id| objectives_by_id.get(id))
                    .or(objective.as_ref())
                {
                    summary.push_str(&format!(" objective=\"{obj}\""));
                }
            }
            receipts.push(format!("  - Round {}: {summary}", round.round));
        }
    }

    let active_focus_line = active_focus_id
        .filter(|id| !completed_ids.contains(id))
        .map(|focus_id| {
            if let Some(obj) = objectives_by_id.get(&focus_id) {
                format!(
                    "- Active WorkItem in this turn (supersedes frozen turn-start current_work_item snapshot; reuse instead of creating a duplicate): id={focus_id} objective=\"{obj}\""
                )
            } else {
                format!(
                    "- Active WorkItem in this turn (supersedes frozen turn-start current_work_item snapshot; reuse instead of creating a duplicate): id={focus_id}"
                )
            }
        });

    (active_focus_line, receipts)
}

fn build_footprint_block(rounds: &[TurnRoundRecord], max_tokens: usize) -> Option<String> {
    if max_tokens < 16 {
        return None;
    }
    let modified_files = collect_apply_patch_modified_files(rounds);
    let (active_focus_line, work_item_receipts) = collect_work_item_footprint(rounds);
    if modified_files.is_empty() && work_item_receipts.is_empty() && active_focus_line.is_none() {
        return None;
    }
    let header = "[Changed files and work item footprint]";
    let format_block = |file_limit: usize,
                        wi_limit: usize,
                        include_focus: bool|
     -> Option<String> {
        if file_limit == 0 && wi_limit == 0 && !include_focus {
            return None;
        }
        let mut lines = vec![header.to_string()];
        if include_focus {
            if let Some(focus_line) = active_focus_line.as_ref() {
                lines.push(focus_line.clone());
            }
        }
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
        (lines.len() > 1).then(|| lines.join("\n"))
    };

    let mut file_limit = modified_files.len().min(MAX_FOOTPRINT_MODIFIED_FILES);
    let mut wi_limit = work_item_receipts
        .len()
        .min(MAX_FOOTPRINT_WORK_ITEM_RECEIPTS);
    let mut include_focus = active_focus_line.is_some();
    while file_limit > 0 || wi_limit > 0 || include_focus {
        if let Some(block) = format_block(file_limit, wi_limit, include_focus) {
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
        } else if include_focus {
            include_focus = false;
            file_limit = 0;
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

pub(super) fn build_round_recap_line(round: &TurnRoundRecord) -> String {
    let assistant_text = round
        .text_blocks
        .iter()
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

/// Assemble the deterministic `frozen_recap` when advancing
/// `ActiveCompactionCut` from `old_cut` to `new_cut`:
/// 1. Bounded changed files (`ApplyPatch`) and successful `WorkItem` mutation footprint across `rounds[..new_cut]`.
/// 2. Reverse-prioritized, forward-rendered round tool receipt stream across `rounds[..new_cut]`.
pub(super) fn build_frozen_compacted_recap(
    rounds: &[TurnRoundRecord],
    precomputed_recap_lines: &[String],
    old_cut: usize,
    new_cut: usize,
    recap_budget: usize,
) -> FrozenRecapResult {
    let clamped_new_cut = new_cut.min(rounds.len());
    let clamped_old_cut = old_cut.min(clamped_new_cut);
    let all_compacted = &rounds[..clamped_new_cut];
    let _ = clamped_old_cut;

    let header_tokens = estimate_text_tokens(RECAP_HEADER);
    if all_compacted.is_empty() || header_tokens > recap_budget {
        return FrozenRecapResult {
            text: String::new(),
        };
    }

    let compacted_lines = &precomputed_recap_lines[..clamped_new_cut];
    let last_round_line_tokens = compacted_lines
        .last()
        .map(|line| estimate_text_tokens(line).saturating_add(1))
        .unwrap_or(0);

    let prefix_headroom = recap_budget
        .saturating_sub(header_tokens)
        .saturating_sub(last_round_line_tokens)
        .saturating_sub(4);
    let footprint_block = build_footprint_block(all_compacted, prefix_headroom);

    let mut sections = vec![RECAP_HEADER.to_string()];
    if let Some(footprint) = footprint_block {
        sections.push(footprint);
    }
    let prefix = sections.join("\n\n");
    let prefix = if estimate_text_tokens(&prefix) > recap_budget {
        RECAP_HEADER.to_string()
    } else {
        prefix
    };

    let text = render_round_recap_with_precomputed_lines(&prefix, compacted_lines, recap_budget)
        .unwrap_or_else(|| build_compacted_round_recap(all_compacted, recap_budget));

    FrozenRecapResult { text }
}
