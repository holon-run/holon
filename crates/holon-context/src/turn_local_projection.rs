//! Budgeting and projection of captured provider and tool rounds.

use holon_provider::{
    provider::{
        ConversationMessage, ModelBlock, PromptContentBlock, ProviderPromptFrame, ToolResultBlock,
    },
    token_estimate::estimate_image_tokens,
};
use holon_tools::{
    builtins::semantic_projection,
    spec::{ToolResultEnvelope, ToolResultStatus},
    ToolCall, ToolSpec,
};
use serde_json::Value;
use std::collections::BTreeMap;
use tracing::debug;

use crate::PromptStability;

mod input_budget;
mod tool_summary;

pub use input_budget::{ProjectionInputEstimate, TurnInputCalibration};
#[cfg(test)]
use tool_summary::build_compacted_round_recap;
use tool_summary::{build_frozen_compacted_recap, build_round_recap_line};

const RECAP_TEXT_PREVIEW_LIMIT: usize = 160;
#[cfg(test)]
const MIN_EXACT_TAIL_ROUNDS: usize = 2;
pub const CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS: usize = 256;
pub const COMPACTION_TARGET_RATIO_PERCENT: usize = 55;
const MIN_USEFUL_RECAP_BUDGET_TOKENS: usize = 64;
const MAX_FROZEN_RECAP_BUDGET_TOKENS: usize = 16_000;
const DEGRADED_ROUND_PROVENANCE_MARKER: &str = "[runtime: last turn content trimmed to fit prompt budget — truncated sections are marked inline]";
const DEGRADED_ROUND_MINIMUM_CONTENT_TOKENS: usize = 50;

#[derive(Debug, Clone)]
pub struct TurnRoundRecord {
    pub round: usize,
    pub inference_time: Option<String>,
    pub assistant_blocks: Vec<ModelBlock>,
    pub text_blocks: Vec<String>,
    pub tool_calls: Vec<ToolCall>,
    pub tool_results: Vec<ToolResultBlock>,
    pub tool_result_envelopes: Vec<ToolResultEnvelope>,
    pub follow_up_user_texts: Vec<String>,
    pub runtime_control_texts: Vec<String>,
    /// True only when this round ended in an output-limit truncation recovery
    /// (`max_output_tokens_recovery`) and pushed an explicit continuation prompt.
    pub output_limit_recovery_continuation: bool,
    pub estimated_tokens: usize,
}

pub fn append_follow_up_user_texts(round: &mut TurnRoundRecord, texts: Vec<String>) {
    if texts.is_empty() {
        return;
    }
    round.follow_up_user_texts.extend(texts);
    round.estimated_tokens = build_round_estimated_tokens_with_controls(
        &round.assistant_blocks,
        &round.tool_results,
        &round.follow_up_user_texts,
        &round.runtime_control_texts,
    );
}

/// Monotonic, frozen compaction boundary maintained in memory for one turn.
/// `completed_rounds` remains append-only; only this projection cursor advances.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActiveCompactionCut {
    /// Leading rounds `0..cut_round` are frozen inside `frozen_recap`;
    /// rounds `cut_round..` remain the active uncompressed exact tail.
    pub cut_round: usize,
    /// Monotonic compaction epoch (`0` when uncompacted; incremented whenever
    /// `cut_round` advances and `frozen_recap` is rebuilt).
    pub epoch: u64,
    /// Byte-frozen deterministic recap (footprint + tool receipts) covering `rounds[..cut_round]`.
    pub frozen_recap: String,
}

/// Budget and coordination knobs for one turn-local continuation projection.
#[derive(Debug, Clone, Copy)]
pub struct TurnLocalProjectionOptions {
    pub request_prompt_budget: usize,
    pub compaction_trigger_budget: usize,
    pub keep_recent_budget: usize,
    pub tool_output_budget: usize,
    /// Optional input-token ceiling after reserving requested output tokens
    /// (`context_window - requested_output_tokens`). Hard bound uses the smaller
    /// of `request_prompt_budget` and this ceiling.
    pub output_headroom_input_ceiling: Option<usize>,
    /// Optional single-request reliable positive tokenizer delta
    /// (`actual_or_counted - projection_original_tokens`), deducted once from
    /// post-tool/safety continuation bounds without persisting across epochs.
    pub calibrated_positive_delta_tokens: usize,
    /// Cumulative tool output trigger across the uncompressed active tail
    /// `rounds[cut_round..]`. `None` uses `default_active_tail_tool_output_trigger`;
    /// `Some(usize::MAX)` disables cumulative active-tail tool-output triggering.
    pub active_tail_tool_output_trigger: Option<usize>,
    /// Effective input tokens of an active OpenAI remote-compaction window.
    /// When `Some`, local total-context triggering compares this value against
    /// `compaction_trigger_budget` (raised to 92%) instead of uncompacted local rounds.
    pub remote_window_effective_tokens: Option<usize>,
}

pub fn default_active_tail_tool_output_trigger(
    effective_budget: usize,
    per_tool_output_budget: usize,
) -> usize {
    if per_tool_output_budget == usize::MAX || effective_budget == 0 {
        return usize::MAX;
    }
    (effective_budget / 2)
        .min(per_tool_output_budget.saturating_mul(16))
        .max(
            per_tool_output_budget
                .saturating_mul(2)
                .min(effective_budget),
        )
}

/// Runtime-owned dynamic time follows all materialized input, never the
/// stable prompt frame. Retrying this request reuses the same sampled text.
pub fn append_inference_time(conversation: &mut Vec<ConversationMessage>, text: &str) {
    conversation.push(ConversationMessage::UserBlocks(vec![PromptContentBlock {
        text: text.to_string(),
        stability: PromptStability::TurnScoped,
        cache_breakpoint: false,
    }]));
}

/// Time snapshots are immutable request input, not regeneratable reminders.
fn push_inference_time_message(
    conversation: &mut Vec<ConversationMessage>,
    inference_time: Option<&str>,
) {
    if let Some(time) = inference_time {
        append_inference_time(conversation, time);
    }
}

/// Build a turn budget warning injected when the agent is on the last
/// allowed turn of a run. This is a cooperative hint, not enforcement;
/// the scheduling layer enforces max_turns independently.
pub fn build_turn_budget_warning(max_turns: u64, turns_elapsed: u64) -> String {
    [
        "[Runtime-generated turn budget warning]".to_string(),
        format!(
            "Turn budget: this is turn {turns_elapsed} of {max_turns} maximum turns for this run."
        ),
        "Please wrap up your work now: deliver results, write summaries, and complete any open work items. After the last allowed turn, the runtime will stop scheduling new turns.".to_string(),
    ]
    .join("\n")
}

fn push_runtime_reminder_message(
    conversation: &mut Vec<ConversationMessage>,
    runtime_reminder: Option<&str>,
) {
    if let Some(reminder) = runtime_reminder.filter(|text| !text.trim().is_empty()) {
        conversation.push(ConversationMessage::UserText(reminder.to_string()));
    }
}

#[derive(Debug, Clone)]
pub struct TurnLocalCompactionStats {
    pub trigger_reason: &'static str,
    pub compaction_epoch: u64,
    pub cut_advanced: bool,
    pub compacted_rounds: usize,
    pub exact_tail_rounds: usize,
    pub degraded_rounds: usize,
    pub pre_compaction_estimated_tokens: usize,
    pub projected_estimated_tokens: usize,
    pub prompt_budget_estimated_tokens: usize,
    pub compaction_trigger_estimated_tokens: usize,
    pub target_budget_estimated_tokens: usize,
    pub keep_recent_estimated_tokens: usize,
    pub tool_output_budget_estimated_tokens: usize,
    pub active_tail_tool_output_estimated_tokens: usize,
    pub active_tail_tool_output_trigger_estimated_tokens: Option<usize>,
    pub effective_budget_estimated_tokens: usize,
    pub tool_overhead_estimated_tokens: usize,
    pub compacted_tool_results: usize,
    pub preserved_artifact_refs: usize,
    pub trigger_budget_fallback_applied: bool,
    pub strict_fallback_applied: bool,
    pub last_round_degraded: bool,
}

#[derive(Debug, Clone)]
pub struct TurnLocalProjection {
    pub conversation: Vec<ConversationMessage>,
    pub compaction: Option<TurnLocalCompactionStats>,
    pub active_cut_round: usize,
    pub active_cut_epoch: u64,
    pub cut_advanced: bool,
}

/// Turn-scoped compaction constraints retained in memory after a successful
/// context-overflow recovery (or further compaction within the same turn).
/// Never persisted to durable history and never inherited by the next turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnLocalCompactionConstraints {
    /// Minimum number of leading completed rounds that must remain folded into
    /// the deterministic recap (monotonically non-decreasing within a turn).
    pub min_compacted_rounds: usize,
    /// Optional upper bound on how many recent completed rounds may remain in
    /// the exact tail. When set, subsequent rounds stay within this tail bound
    /// so already-compacted history cannot re-expand.
    pub max_exact_tail_rounds: Option<usize>,
    /// Per-round upper bound on structured tool-result projection tokens
    /// (keyed by `TurnRoundRecord::round`), ensuring previously summarized
    /// tool results stay compact while allowing new rounds to grow.
    pub round_tool_output_budgets: BTreeMap<usize, usize>,
}

impl TurnLocalCompactionConstraints {
    pub fn is_empty(&self) -> bool {
        self.min_compacted_rounds == 0
            && self.max_exact_tail_rounds.is_none()
            && self.round_tool_output_budgets.is_empty()
    }

    pub fn effective_tool_output_budget_for_round(
        &self,
        round: usize,
        default_budget: usize,
    ) -> usize {
        self.round_tool_output_budgets
            .get(&round)
            .copied()
            .map_or(default_budget, |cap| cap.min(default_budget))
    }

    pub fn required_tail_start(&self, total_rounds: usize) -> usize {
        if total_rounds < 2 {
            return 0;
        }
        let by_folded_prefix = self.min_compacted_rounds.min(total_rounds - 1);
        let by_tail_cap = self
            .max_exact_tail_rounds
            .filter(|&cap| cap > 0 && total_rounds > cap)
            .map(|cap| total_rounds - cap)
            .unwrap_or(0);
        by_folded_prefix.max(by_tail_cap)
    }

    /// Tighten this constraint set monotonically with another constraint set.
    pub fn tighten_from(&mut self, other: &Self) {
        self.min_compacted_rounds = self.min_compacted_rounds.max(other.min_compacted_rounds);
        if let Some(other_cap) = other.max_exact_tail_rounds {
            self.max_exact_tail_rounds = Some(
                self.max_exact_tail_rounds
                    .map_or(other_cap, |existing| existing.min(other_cap)),
            );
        }
        for (&round, &budget) in &other.round_tool_output_budgets {
            self.round_tool_output_budgets
                .entry(round)
                .and_modify(|existing| *existing = (*existing).min(budget))
                .or_insert(budget);
        }
    }
}

/// Build a bounded, strictly descending sequence of structured tool-result
/// compaction budgets for the tail rounds (`rounds[tail_start..]`) during
/// context-overflow recovery. Each budget is strictly smaller than the largest
/// currently-projected compactable tool result in the tail so
/// `semantic_projection::project` can emit a tighter valid JSON receipt
/// without raw JSON truncation.
pub fn recovery_tool_output_budget_ladder(
    rounds: &[TurnRoundRecord],
    tail_start: usize,
    default_tool_output_budget: usize,
    constraints: &TurnLocalCompactionConstraints,
) -> Vec<usize> {
    let tail = rounds.get(tail_start..).unwrap_or(&[]);
    let mut max_compactable_tokens = 0usize;
    for round in tail {
        let round_cap = constraints
            .effective_tool_output_budget_for_round(round.round, default_tool_output_budget);
        for (index, result) in round.tool_results.iter().enumerate() {
            if round.tool_result_envelopes.get(index).is_some() {
                let effective_tokens = estimate_tool_result_block_tokens(result).min(round_cap);
                max_compactable_tokens = max_compactable_tokens.max(effective_tokens);
            }
        }
    }
    if max_compactable_tokens <= 32 {
        return Vec::new();
    }
    let mut ladder = Vec::new();
    for &target in &[512usize, 256, 128, 64] {
        if target < max_compactable_tokens {
            ladder.push(target);
        }
    }
    let half = max_compactable_tokens / 2;
    if half >= 32 && half < max_compactable_tokens && half < 512 && !ladder.contains(&half) {
        ladder.push(half);
        ladder.sort_unstable_by(|a, b| b.cmp(a));
    }
    ladder.truncate(5);
    ladder
}

#[derive(Debug, Clone)]
pub struct TurnLocalBaselineOverBudget {
    pub reason: String,
    pub estimated_baseline_tokens: usize,
    pub minimum_exact_round_estimated_tokens: usize,
    pub minimum_projection_estimated_tokens: usize,
    pub effective_budget_estimated_tokens: usize,
    pub tool_overhead_estimated_tokens: usize,
    pub system_prompt_estimated_tokens: usize,
    pub context_attachment_estimated_tokens: usize,
}

#[derive(Debug, Clone)]
pub enum TurnLocalProjectionOutcome {
    Projection(TurnLocalProjection),
    BaselineOverBudget(TurnLocalBaselineOverBudget),
}

fn estimate_text_tokens(text: &str) -> usize {
    holon_domain::token_estimate::estimate_text_tokens(text)
}

fn estimate_json_tokens(value: &Value) -> usize {
    holon_domain::token_estimate::estimate_json_tokens(value)
}

fn estimate_model_block_tokens(block: &ModelBlock) -> usize {
    match block {
        ModelBlock::Text { text } => estimate_text_tokens(text),
        ModelBlock::ToolUse {
            id, name, input, ..
        } => estimate_text_tokens(id) + estimate_text_tokens(name) + estimate_json_tokens(input),
        ModelBlock::ProviderToolUse {
            id,
            name,
            input,
            provider_data,
            ..
        } => {
            estimate_text_tokens(id)
                + estimate_text_tokens(name)
                + estimate_json_tokens(input)
                + provider_data
                    .as_ref()
                    .map(|data| {
                        estimate_text_tokens(&data.format) + estimate_json_tokens(&data.payload)
                    })
                    .unwrap_or(0)
        }
        ModelBlock::ProviderToolResult {
            tool_use_id,
            content,
            provider_data,
            ..
        } => {
            tool_use_id
                .as_deref()
                .map(estimate_text_tokens)
                .unwrap_or(0)
                + estimate_json_tokens(content)
                + provider_data
                    .as_ref()
                    .map(|data| {
                        estimate_text_tokens(&data.format) + estimate_json_tokens(&data.payload)
                    })
                    .unwrap_or(0)
        }
        ModelBlock::Thinking { text, .. } => estimate_text_tokens(text),
        ModelBlock::ReasoningText { text } => estimate_text_tokens(text),
        ModelBlock::RedactedThinking { data } => estimate_text_tokens(data),
        ModelBlock::Citations { citations } => citations
            .iter()
            .map(|citation| {
                estimate_text_tokens(&citation.url)
                    + citation
                        .title
                        .as_deref()
                        .map(estimate_text_tokens)
                        .unwrap_or(0)
            })
            .sum(),
    }
}

fn estimate_tool_result_block_tokens(block: &ToolResultBlock) -> usize {
    estimate_text_tokens(&block.tool_use_id)
        .saturating_add(estimate_text_tokens(&block.content))
        .saturating_add(
            block
                .error
                .as_ref()
                .map(|error| estimate_text_tokens(&error.message))
                .unwrap_or_default(),
        )
}

pub fn build_round_estimated_tokens(
    assistant_blocks: &[ModelBlock],
    tool_results: &[ToolResultBlock],
    follow_up_user_texts: &[String],
) -> usize {
    build_round_estimated_tokens_with_controls(
        assistant_blocks,
        tool_results,
        follow_up_user_texts,
        &[],
    )
}

pub fn build_round_estimated_tokens_with_controls(
    assistant_blocks: &[ModelBlock],
    tool_results: &[ToolResultBlock],
    follow_up_user_texts: &[String],
    runtime_control_texts: &[String],
) -> usize {
    assistant_blocks
        .iter()
        .map(estimate_model_block_tokens)
        .sum::<usize>()
        .saturating_add(
            tool_results
                .iter()
                .map(estimate_tool_result_block_tokens)
                .sum::<usize>(),
        )
        .saturating_add(
            follow_up_user_texts
                .iter()
                .map(|text| estimate_text_tokens(text))
                .sum::<usize>(),
        )
        .saturating_add(
            runtime_control_texts
                .iter()
                .map(|text| estimate_text_tokens(text))
                .sum::<usize>(),
        )
}

pub fn estimate_round_tokens(round: &TurnRoundRecord) -> usize {
    round.estimated_tokens.saturating_add(
        round
            .inference_time
            .as_deref()
            .map(estimate_text_tokens)
            .unwrap_or_default(),
    )
}

pub fn estimate_round_post_response_tokens(round: &TurnRoundRecord) -> usize {
    round
        .tool_results
        .iter()
        .map(estimate_tool_result_block_tokens)
        .sum::<usize>()
        .saturating_add(
            round
                .follow_up_user_texts
                .iter()
                .map(|text| estimate_text_tokens(text))
                .sum::<usize>(),
        )
        .saturating_add(
            round
                .runtime_control_texts
                .iter()
                .map(|text| estimate_text_tokens(text))
                .sum::<usize>(),
        )
}

pub fn estimate_tool_specs_tokens(available_tools: &[ToolSpec]) -> usize {
    available_tools
        .iter()
        .map(|tool| {
            estimate_text_tokens(&tool.name)
                .saturating_add(estimate_text_tokens(&tool.description))
                .saturating_add(estimate_json_tokens(&tool.input_schema))
        })
        .sum()
}

pub fn estimate_prompt_blocks_tokens(blocks: &[PromptContentBlock]) -> usize {
    blocks
        .iter()
        .map(|block| estimate_text_tokens(&block.text))
        .sum()
}

pub fn estimate_prompt_frame_tokens(prompt_frame: &ProviderPromptFrame) -> usize {
    let structured_tokens = estimate_prompt_blocks_tokens(&prompt_frame.system_blocks);
    if structured_tokens == 0 {
        estimate_text_tokens(&prompt_frame.system_prompt)
    } else {
        structured_tokens
    }
}

fn estimate_message_tokens(message: &ConversationMessage) -> usize {
    match message {
        ConversationMessage::UserText(text) => estimate_text_tokens(text),
        ConversationMessage::UserBlocks(blocks) => estimate_prompt_blocks_tokens(blocks),
        ConversationMessage::UserImage {
            prompt,
            data_base64,
            ..
        } => estimate_text_tokens(prompt).saturating_add(estimate_image_tokens(data_base64)),
        ConversationMessage::AssistantBlocks(blocks) => blocks
            .iter()
            .map(estimate_model_block_tokens)
            .sum::<usize>(),
        ConversationMessage::UserToolResults(results) => results
            .iter()
            .map(estimate_tool_result_block_tokens)
            .sum::<usize>(),
    }
}

fn estimate_projection_tokens(
    prompt_frame: &ProviderPromptFrame,
    conversation: &[ConversationMessage],
) -> usize {
    conversation.iter().map(estimate_message_tokens).fold(
        estimate_prompt_frame_tokens(prompt_frame),
        usize::saturating_add,
    )
}

fn exact_round_messages(round: &TurnRoundRecord) -> Vec<ConversationMessage> {
    let mut messages = Vec::new();
    push_inference_time_message(&mut messages, round.inference_time.as_deref());
    messages.push(ConversationMessage::AssistantBlocks(
        round.assistant_blocks.clone(),
    ));
    let mut tool_results = round.tool_results.clone();
    extend_incomplete_tool_results(round, &mut tool_results);
    if !tool_results.is_empty() {
        messages.push(ConversationMessage::UserToolResults(tool_results));
    }
    messages.extend(
        round
            .runtime_control_texts
            .iter()
            .cloned()
            .map(ConversationMessage::UserText),
    );
    messages.extend(
        round
            .follow_up_user_texts
            .iter()
            .cloned()
            .map(ConversationMessage::UserText),
    );
    messages
}

/// Managed tool_use ids in this round's assistant blocks that never received
/// a tool_result before the turn ended.
fn incomplete_tool_use_ids(round: &TurnRoundRecord) -> Vec<String> {
    round
        .assistant_blocks
        .iter()
        .filter_map(|block| match block {
            ModelBlock::ToolUse { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .filter(|id| {
            !round
                .tool_results
                .iter()
                .any(|result| result.tool_use_id == *id)
        })
        .map(ToString::to_string)
        .collect()
}

/// A round interrupted between model output and tool execution would project
/// as an orphaned tool_use that tool_use/tool_result-pairing providers reject.
/// Synthesize a failed result per incomplete call so the round stays
/// replayable. Projection-time only; nothing is persisted.
fn extend_incomplete_tool_results(round: &TurnRoundRecord, results: &mut Vec<ToolResultBlock>) {
    let missing_ids = incomplete_tool_use_ids(round);
    if missing_ids.is_empty() {
        return;
    }
    debug!(
        target: "holon_runtime::runtime::turn::projection",
        round = round.round,
        tool_use_ids = ?missing_ids,
        "round has tool_use without tool_result; projecting synthesized failed tool_results"
    );
    results.extend(missing_ids.into_iter().map(ToolResultBlock::incomplete));
}

#[derive(Debug, Clone, Default)]
struct ToolResultProjectionStats {
    compacted_tool_results: usize,
    preserved_artifact_refs: usize,
    tool_output_tokens: usize,
}

const RECOVERABLE_MAX_DEPTH: usize = 4;
const RECOVERABLE_MAX_ARRAY_ITEMS: usize = 8;
const RECOVERABLE_MAX_NODES: usize = 64;
const RECOVERABLE_MAX_STRING_CHARS: usize = 256;

struct RecoverableValueBudget {
    remaining_nodes: usize,
}

pub(super) fn truncate_receipt_text(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let mut truncated = value
        .chars()
        .take(max_chars.saturating_sub(1))
        .collect::<String>();
    truncated.push('…');
    truncated
}

fn bounded_recoverable_scalar(value: &Value) -> Value {
    match value {
        Value::String(value) => {
            Value::String(truncate_receipt_text(value, RECOVERABLE_MAX_STRING_CHARS))
        }
        _ => value.clone(),
    }
}

fn recoverable_result_value_at(
    value: &Value,
    depth: usize,
    budget: &mut RecoverableValueBudget,
) -> Option<Value> {
    if depth > RECOVERABLE_MAX_DEPTH || budget.remaining_nodes == 0 {
        return None;
    }
    match value {
        Value::Object(map) => {
            let mut recovered = serde_json::Map::new();
            let mut keys = map.keys().collect::<Vec<_>>();
            keys.sort_by_key(|key| {
                if key.ends_with("_ref") || key.as_str() == "path" {
                    0
                } else if key.ends_with("_id") {
                    1
                } else if key.as_str() == "status" {
                    2
                } else {
                    3
                }
            });
            for key in keys {
                if budget.remaining_nodes == 0 {
                    break;
                }
                let nested = &map[key];
                let keep_scalar = key == "path"
                    || key == "status"
                    || key == "truncated"
                    || key == "content_truncated"
                    || key == "output_truncated"
                    || key == "initial_output_truncated"
                    || key.ends_with("_id")
                    || key.ends_with("_ref");
                let keep_nested = key == "artifacts"
                    || key == "task_handle"
                    || key == "work_item"
                    || key.ends_with("_refs");
                if keep_scalar {
                    budget.remaining_nodes = budget.remaining_nodes.saturating_sub(1);
                    recovered.insert(key.clone(), bounded_recoverable_scalar(nested));
                } else if keep_nested {
                    if let Some(value) = recoverable_result_value_at(nested, depth + 1, budget) {
                        recovered.insert(key.clone(), value);
                    }
                } else if let Some(value) = recoverable_result_value_at(nested, depth + 1, budget) {
                    if !matches!(&value, Value::Object(map) if map.is_empty())
                        && !matches!(&value, Value::Array(values) if values.is_empty())
                    {
                        recovered.insert(key.clone(), value);
                    }
                }
            }
            Some(Value::Object(recovered))
        }
        Value::Array(values) => {
            let items = values
                .iter()
                .take(RECOVERABLE_MAX_ARRAY_ITEMS)
                .filter_map(|value| recoverable_result_value_at(value, depth + 1, budget))
                .collect::<Vec<_>>();
            Some(serde_json::json!({
                "total": values.len(),
                "returned": items.len(),
                "truncated": items.len() < values.len(),
                "items": items,
            }))
        }
        _ => None,
    }
}

fn recoverable_result_value(value: &Value) -> Option<Value> {
    recoverable_result_value_at(
        value,
        0,
        &mut RecoverableValueBudget {
            remaining_nodes: RECOVERABLE_MAX_NODES,
        },
    )
}

fn collect_artifact_refs<'a>(
    value: &'a Value,
    allow_path: bool,
    refs: &mut std::collections::BTreeSet<&'a str>,
) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                if (allow_path && key == "path") || key.ends_with("_ref") {
                    if let Some(reference) = value.as_str().filter(|value| !value.is_empty()) {
                        refs.insert(reference);
                    }
                }
                collect_artifact_refs(
                    value,
                    matches!(
                        key.as_str(),
                        "artifacts" | "recovery_artifact" | "source_artifact"
                    ) || (allow_path && key == "items"),
                    refs,
                );
            }
        }
        Value::Array(values) => {
            for value in values {
                collect_artifact_refs(value, allow_path, refs);
            }
        }
        _ => {}
    }
}

fn count_artifact_refs(value: &Value) -> usize {
    let mut refs = std::collections::BTreeSet::new();
    collect_artifact_refs(value, true, &mut refs);
    refs.len()
}

pub(super) fn find_output_ref(value: &Value) -> Option<&str> {
    match value {
        Value::Object(map) => map
            .get("output_ref")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .or_else(|| map.values().find_map(find_output_ref)),
        Value::Array(values) => values.iter().find_map(find_output_ref),
        _ => None,
    }
}

fn compact_tool_result_envelope(
    envelope: &ToolResultEnvelope,
    budget_estimated_tokens: usize,
) -> Option<(String, usize)> {
    let output_ref = envelope.result.as_ref().and_then(find_output_ref);
    let rendered = semantic_projection::project(envelope, output_ref, budget_estimated_tokens)?;
    let mut receipt: Value = serde_json::from_str(&rendered).ok()?;
    if let Some(refs) = envelope.result.as_ref().and_then(recoverable_result_value) {
        receipt["result_refs"] = refs;
        let with_refs = serde_json::to_string(&receipt).ok()?;
        if estimate_text_tokens(&with_refs) <= budget_estimated_tokens {
            return Some((with_refs, count_artifact_refs(&receipt)));
        }
    }
    let count = count_artifact_refs(&serde_json::from_str::<Value>(&rendered).ok()?);
    Some((rendered, count))
}

fn compacted_round_messages(
    round: &TurnRoundRecord,
    tool_output_budget_estimated_tokens: usize,
) -> Option<(Vec<ConversationMessage>, ToolResultProjectionStats)> {
    let mut messages = Vec::new();
    push_inference_time_message(&mut messages, round.inference_time.as_deref());
    messages.push(ConversationMessage::AssistantBlocks(
        round.assistant_blocks.clone(),
    ));
    let mut stats = ToolResultProjectionStats::default();
    let mut projected_results = Vec::with_capacity(round.tool_results.len());
    if !round.tool_results.is_empty() {
        for (index, result) in round.tool_results.iter().enumerate() {
            let result_tokens = estimate_tool_result_block_tokens(result);
            if result_tokens <= tool_output_budget_estimated_tokens {
                stats.tool_output_tokens = stats.tool_output_tokens.saturating_add(result_tokens);
                projected_results.push(result.clone());
                continue;
            }
            let envelope = round.tool_result_envelopes.get(index)?;
            let (content, preserved_artifact_refs) =
                compact_tool_result_envelope(envelope, tool_output_budget_estimated_tokens)?;
            let compacted_block = ToolResultBlock {
                tool_use_id: result.tool_use_id.clone(),
                content,
                is_error: matches!(envelope.status, ToolResultStatus::Error),
                error: envelope.error.clone(),
            };
            stats.tool_output_tokens = stats
                .tool_output_tokens
                .saturating_add(estimate_tool_result_block_tokens(&compacted_block));
            projected_results.push(compacted_block);
            stats.compacted_tool_results = stats.compacted_tool_results.saturating_add(1);
            stats.preserved_artifact_refs = stats
                .preserved_artifact_refs
                .saturating_add(preserved_artifact_refs);
        }
    }
    extend_incomplete_tool_results(round, &mut projected_results);
    if !projected_results.is_empty() {
        messages.push(ConversationMessage::UserToolResults(projected_results));
    }
    messages.extend(
        round
            .runtime_control_texts
            .iter()
            .cloned()
            .map(ConversationMessage::UserText),
    );
    messages.extend(
        round
            .follow_up_user_texts
            .iter()
            .cloned()
            .map(ConversationMessage::UserText),
    );
    Some((messages, stats))
}

fn project_tail_rounds(
    rounds: &[TurnRoundRecord],
    default_tool_output_budget: usize,
    constraints: &TurnLocalCompactionConstraints,
) -> Option<(Vec<ConversationMessage>, ToolResultProjectionStats, bool)> {
    let mut messages = Vec::new();
    let mut stats = ToolResultProjectionStats::default();
    let mut last_round_compacted = false;
    for (idx, round) in rounds.iter().enumerate() {
        let round_tool_budget = constraints
            .effective_tool_output_budget_for_round(round.round, default_tool_output_budget);
        let (round_messages, round_stats) = compacted_round_messages(round, round_tool_budget)?;
        if idx + 1 == rounds.len() {
            last_round_compacted = round_stats.compacted_tool_results > 0;
        }
        stats.compacted_tool_results = stats
            .compacted_tool_results
            .saturating_add(round_stats.compacted_tool_results);
        stats.preserved_artifact_refs = stats
            .preserved_artifact_refs
            .saturating_add(round_stats.preserved_artifact_refs);
        stats.tool_output_tokens = stats
            .tool_output_tokens
            .saturating_add(round_stats.tool_output_tokens);
        messages.extend(round_messages);
    }
    Some((messages, stats, last_round_compacted))
}

/// Extreme fallback degradation: only trims `ModelBlock::Text` in
/// `assistant_blocks`. Never raw-truncates `ToolResultBlock::content`,
/// preserving JSON structure and tool-result contracts.
fn degraded_round_messages(
    round: &TurnRoundRecord,
    available_tokens: usize,
) -> (Vec<ConversationMessage>, bool) {
    let trimmable_count = round
        .assistant_blocks
        .iter()
        .filter(|block| matches!(block, ModelBlock::Text { .. }))
        .count();

    if trimmable_count == 0 {
        return (exact_round_messages(round), false);
    }

    let non_trimmable_estimated_tokens: usize = round
        .assistant_blocks
        .iter()
        .filter(|block| !matches!(block, ModelBlock::Text { .. }))
        .map(estimate_model_block_tokens)
        .sum::<usize>()
        .saturating_add(
            round
                .tool_results
                .iter()
                .map(estimate_tool_result_block_tokens)
                .sum::<usize>(),
        );
    let marker_overhead_tokens = estimate_text_tokens(DEGRADED_ROUND_PROVENANCE_MARKER)
        .saturating_add(trimmable_count.saturating_mul(20));
    let trimmable_available_tokens = available_tokens
        .saturating_sub(non_trimmable_estimated_tokens)
        .saturating_sub(marker_overhead_tokens)
        .saturating_sub(
            round
                .follow_up_user_texts
                .iter()
                .map(|text| estimate_text_tokens(text))
                .sum::<usize>(),
        )
        .saturating_sub(
            round
                .runtime_control_texts
                .iter()
                .map(|text| estimate_text_tokens(text))
                .sum::<usize>(),
        )
        .saturating_sub(
            round
                .inference_time
                .as_deref()
                .map(estimate_text_tokens)
                .unwrap_or_default(),
        );
    let per_item_token_limit =
        (trimmable_available_tokens / trimmable_count).max(DEGRADED_ROUND_MINIMUM_CONTENT_TOKENS);
    let per_item_max_units =
        holon_domain::token_estimate::tokens_to_max_units(per_item_token_limit);

    let mut trimmed = false;
    let mut messages = Vec::new();
    push_inference_time_message(&mut messages, round.inference_time.as_deref());

    let mut degraded_assistant = Vec::with_capacity(round.assistant_blocks.len());
    for block in &round.assistant_blocks {
        match block {
            ModelBlock::Text { text } => {
                let original_tokens = estimate_text_tokens(text);
                if original_tokens > per_item_token_limit {
                    let mut used_units = 0u64;
                    let mut end_byte = 0usize;
                    for (byte_idx, ch) in text.char_indices() {
                        let ch_units = holon_domain::token_estimate::char_token_units(ch);
                        let next_units = used_units.saturating_add(ch_units);
                        if next_units > per_item_max_units {
                            break;
                        }
                        used_units = next_units;
                        end_byte = byte_idx + ch.len_utf8();
                    }
                    let truncated = &text[..end_byte];
                    degraded_assistant.push(ModelBlock::Text {
                        text: format!(
                            "[runtime: assistant text trimmed from ~{original_tokens} tokens]\n{truncated}"
                        ),
                    });
                    trimmed = true;
                } else {
                    degraded_assistant.push(block.clone());
                }
            }
            other => degraded_assistant.push(other.clone()),
        }
    }
    messages.push(ConversationMessage::AssistantBlocks(degraded_assistant));

    let mut preserved_results = round.tool_results.clone();
    extend_incomplete_tool_results(round, &mut preserved_results);
    if !preserved_results.is_empty() {
        messages.push(ConversationMessage::UserToolResults(preserved_results));
    }

    if trimmed {
        messages.insert(
            0,
            ConversationMessage::UserText(DEGRADED_ROUND_PROVENANCE_MARKER.to_string()),
        );
    }

    messages.extend(
        round
            .runtime_control_texts
            .iter()
            .cloned()
            .map(ConversationMessage::UserText),
    );
    messages.extend(
        round
            .follow_up_user_texts
            .iter()
            .cloned()
            .map(ConversationMessage::UserText),
    );

    (messages, trimmed)
}

/// Check if two rounds contain identical tool calls (same name + input, ignoring id).
fn rounds_have_identical_tool_calls(a: &TurnRoundRecord, b: &TurnRoundRecord) -> bool {
    let extract = |round: &TurnRoundRecord| -> Vec<(String, serde_json::Value)> {
        round
            .assistant_blocks
            .iter()
            .filter_map(|block| match block {
                ModelBlock::ToolUse { name, input, .. } => Some((name.clone(), input.clone())),
                _ => None,
            })
            .collect()
    };
    let a_tools = extract(a);
    let b_tools = extract(b);
    !a_tools.is_empty() && a_tools == b_tools
}

/// Fold consecutive identical tool-call rounds, keeping only the last one
/// in each group and replacing earlier rounds with a summary marker.
/// Returns a projection outcome if folding brings the conversation under budget.
#[allow(clippy::too_many_arguments)]
fn fold_repeated_tool_call_rounds(
    prompt_frame: &ProviderPromptFrame,
    runtime_reminder: Option<&str>,
    current_time: Option<&str>,
    rounds: &[TurnRoundRecord],
    pre_compaction_estimated_tokens: usize,
    prompt_budget_estimated_tokens: usize,
    compaction_trigger_estimated_tokens: usize,
    target_budget_estimated_tokens: usize,
    keep_recent_estimated_tokens: usize,
    tool_output_budget_estimated_tokens: usize,
    active_tail_tool_output_trigger_estimated_tokens: Option<usize>,
    effective_budget_estimated_tokens: usize,
    tool_overhead_estimated_tokens: usize,
    trigger_budget_fallback_applied: bool,
) -> Option<TurnLocalProjectionOutcome> {
    let has_repeats = rounds
        .windows(2)
        .any(|w| rounds_have_identical_tool_calls(&w[0], &w[1]));
    if !has_repeats {
        return None;
    }

    let mut conversation = vec![ConversationMessage::UserBlocks(
        prompt_frame.context_blocks.clone(),
    )];
    push_runtime_reminder_message(&mut conversation, runtime_reminder);

    let mut folded_count = 0usize;
    let mut skip_count = 0usize;
    let mut folded_follow_ups = Vec::new();
    let mut tool_stats = ToolResultProjectionStats::default();
    for (i, round) in rounds.iter().enumerate() {
        if i + 1 < rounds.len() && rounds_have_identical_tool_calls(round, &rounds[i + 1]) {
            skip_count += 1;
            folded_count += 1;
            folded_follow_ups.extend(preserved_follow_up_messages(std::slice::from_ref(round)));
            continue;
        }
        if skip_count > 0 {
            conversation.push(ConversationMessage::UserText(format!(
                "[runtime: {skip_count} repeated identical tool call round(s) omitted]"
            )));
            conversation.append(&mut folded_follow_ups);
            skip_count = 0;
        }
        let (messages, round_stats) =
            compacted_round_messages(round, tool_output_budget_estimated_tokens)?;
        tool_stats.compacted_tool_results = tool_stats
            .compacted_tool_results
            .saturating_add(round_stats.compacted_tool_results);
        tool_stats.preserved_artifact_refs = tool_stats
            .preserved_artifact_refs
            .saturating_add(round_stats.preserved_artifact_refs);
        tool_stats.tool_output_tokens = tool_stats
            .tool_output_tokens
            .saturating_add(round_stats.tool_output_tokens);
        conversation.extend(messages);
    }
    if skip_count > 0 {
        conversation.push(ConversationMessage::UserText(format!(
            "[runtime: {skip_count} repeated identical tool call round(s) omitted]"
        )));
        conversation.append(&mut folded_follow_ups);
    }

    push_inference_time_message(&mut conversation, current_time);
    let projected_estimated_tokens = estimate_projection_tokens(prompt_frame, &conversation);
    if projected_estimated_tokens > effective_budget_estimated_tokens {
        return None;
    }

    Some(TurnLocalProjectionOutcome::Projection(
        TurnLocalProjection {
            conversation,
            compaction: Some(TurnLocalCompactionStats {
                trigger_reason: "estimated_tokens_exceeded_trigger",
                compaction_epoch: 0,
                cut_advanced: false,
                compacted_rounds: folded_count,
                exact_tail_rounds: rounds.len().saturating_sub(folded_count),
                degraded_rounds: 0,
                pre_compaction_estimated_tokens,
                projected_estimated_tokens,
                prompt_budget_estimated_tokens,
                compaction_trigger_estimated_tokens,
                target_budget_estimated_tokens,
                keep_recent_estimated_tokens,
                tool_output_budget_estimated_tokens,
                active_tail_tool_output_estimated_tokens: tool_stats.tool_output_tokens,
                active_tail_tool_output_trigger_estimated_tokens,
                effective_budget_estimated_tokens,
                tool_overhead_estimated_tokens,
                compacted_tool_results: tool_stats.compacted_tool_results,
                preserved_artifact_refs: tool_stats.preserved_artifact_refs,
                trigger_budget_fallback_applied,
                strict_fallback_applied: false,
                last_round_degraded: false,
            }),
            active_cut_round: 0,
            active_cut_epoch: 0,
            cut_advanced: false,
        },
    ))
}

fn preserved_follow_up_messages(rounds: &[TurnRoundRecord]) -> Vec<ConversationMessage> {
    rounds
        .iter()
        .flat_map(|round| &round.follow_up_user_texts)
        .cloned()
        .map(ConversationMessage::UserText)
        .collect()
}

#[cfg(test)]
fn select_exact_tail_start(rounds: &[TurnRoundRecord], keep_recent_budget: usize) -> usize {
    if rounds.len() <= MIN_EXACT_TAIL_ROUNDS {
        return 0;
    }

    let newest_round_tokens = estimate_round_tokens(rounds.last().unwrap());
    if newest_round_tokens > keep_recent_budget {
        return rounds.len().saturating_sub(MIN_EXACT_TAIL_ROUNDS);
    }

    let mut exact_tail_tokens = 0usize;
    let mut tail_start = rounds.len();
    for index in (0..rounds.len()).rev() {
        let rounds_from_tail = rounds.len().saturating_sub(index);
        let round_tokens = estimate_round_tokens(&rounds[index]);
        if rounds_from_tail <= MIN_EXACT_TAIL_ROUNDS
            || exact_tail_tokens.saturating_add(round_tokens) <= keep_recent_budget
        {
            exact_tail_tokens = exact_tail_tokens.saturating_add(round_tokens);
            tail_start = index;
            continue;
        }
        break;
    }
    tail_start
}

#[cfg(test)]
fn build_turn_local_projection(
    prompt_frame: &ProviderPromptFrame,
    rounds: &[TurnRoundRecord],
    available_tools: &[ToolSpec],
    request_prompt_budget: usize,
    keep_recent_budget: usize,
) -> TurnLocalProjectionOutcome {
    build_turn_local_projection_with_runtime_reminder(
        prompt_frame,
        rounds,
        available_tools,
        request_prompt_budget,
        request_prompt_budget,
        keep_recent_budget,
        usize::MAX,
        None,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn build_turn_local_projection_with_runtime_reminder(
    prompt_frame: &ProviderPromptFrame,
    rounds: &[TurnRoundRecord],
    available_tools: &[ToolSpec],
    request_prompt_budget: usize,
    compaction_trigger_budget: usize,
    keep_recent_budget: usize,
    tool_output_budget: usize,
    runtime_reminder: Option<&str>,
) -> TurnLocalProjectionOutcome {
    build_turn_local_projection_with_time(
        prompt_frame,
        rounds,
        available_tools,
        request_prompt_budget,
        compaction_trigger_budget,
        keep_recent_budget,
        tool_output_budget,
        runtime_reminder,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_turn_local_projection_with_time(
    prompt_frame: &ProviderPromptFrame,
    rounds: &[TurnRoundRecord],
    available_tools: &[ToolSpec],
    request_prompt_budget: usize,
    compaction_trigger_budget: usize,
    keep_recent_budget: usize,
    tool_output_budget: usize,
    runtime_reminder: Option<&str>,
    current_time: Option<&str>,
) -> TurnLocalProjectionOutcome {
    build_turn_local_projection_with_budget(
        prompt_frame,
        rounds,
        available_tools,
        request_prompt_budget,
        compaction_trigger_budget,
        keep_recent_budget,
        tool_output_budget,
        runtime_reminder,
        current_time,
        |estimate, _| estimate.original_tokens,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_turn_local_projection_with_budget(
    prompt_frame: &ProviderPromptFrame,
    rounds: &[TurnRoundRecord],
    available_tools: &[ToolSpec],
    request_prompt_budget: usize,
    compaction_trigger_budget: usize,
    keep_recent_budget: usize,
    tool_output_budget: usize,
    runtime_reminder: Option<&str>,
    current_time: Option<&str>,
    estimate_input: impl Fn(ProjectionInputEstimate, u64) -> usize,
) -> TurnLocalProjectionOutcome {
    build_turn_local_projection_with_constraints(
        prompt_frame,
        rounds,
        available_tools,
        request_prompt_budget,
        compaction_trigger_budget,
        keep_recent_budget,
        tool_output_budget,
        runtime_reminder,
        current_time,
        &TurnLocalCompactionConstraints::default(),
        estimate_input,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_turn_local_projection_with_constraints(
    prompt_frame: &ProviderPromptFrame,
    rounds: &[TurnRoundRecord],
    available_tools: &[ToolSpec],
    request_prompt_budget: usize,
    compaction_trigger_budget: usize,
    keep_recent_budget: usize,
    tool_output_budget: usize,
    runtime_reminder: Option<&str>,
    current_time: Option<&str>,
    constraints: &TurnLocalCompactionConstraints,
    estimate_input: impl Fn(ProjectionInputEstimate, u64) -> usize,
) -> TurnLocalProjectionOutcome {
    let mut active_cut = ActiveCompactionCut::default();
    build_turn_local_projection_with_hysteresis(
        prompt_frame,
        rounds,
        available_tools,
        TurnLocalProjectionOptions {
            request_prompt_budget,
            compaction_trigger_budget,
            keep_recent_budget,
            tool_output_budget,
            output_headroom_input_ceiling: None,
            calibrated_positive_delta_tokens: 0,
            active_tail_tool_output_trigger: Some(usize::MAX),
            remote_window_effective_tokens: None,
        },
        runtime_reminder,
        current_time,
        constraints,
        &mut active_cut,
        estimate_input,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn build_turn_local_projection_with_hysteresis(
    prompt_frame: &ProviderPromptFrame,
    rounds: &[TurnRoundRecord],
    available_tools: &[ToolSpec],
    options: TurnLocalProjectionOptions,
    runtime_reminder: Option<&str>,
    current_time: Option<&str>,
    constraints: &TurnLocalCompactionConstraints,
    active_cut: &mut ActiveCompactionCut,
    estimate_input: impl Fn(ProjectionInputEstimate, u64) -> usize,
) -> TurnLocalProjectionOutcome {
    let request_prompt_budget = options.request_prompt_budget;
    let compaction_trigger_budget = options.compaction_trigger_budget;
    let keep_recent_budget = options.keep_recent_budget;
    let tool_output_budget = options.tool_output_budget;

    let required_tail_start = constraints.required_tail_start(rounds.len());
    let current_cut = if rounds.len() < 2 {
        0
    } else {
        active_cut.cut_round.min(rounds.len().saturating_sub(1))
    };

    let tool_overhead_estimated_tokens = estimate_tool_specs_tokens(available_tools);
    let system_prompt_estimated_tokens = estimate_prompt_frame_tokens(prompt_frame);
    let context_attachment_estimated_tokens =
        estimate_prompt_blocks_tokens(&prompt_frame.context_blocks);
    let current_time_estimated_tokens = current_time.map(estimate_text_tokens).unwrap_or_default();
    let runtime_reminder_estimated_tokens = runtime_reminder
        .map(estimate_text_tokens)
        .unwrap_or_default();

    let raw_hard_prompt_budget = options
        .output_headroom_input_ceiling
        .map_or(request_prompt_budget, |ceiling| {
            request_prompt_budget.min(ceiling)
        });
    let fixed_request_deduction =
        tool_overhead_estimated_tokens.saturating_add(CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS);
    let uncalibrated_hard_effective_budget =
        raw_hard_prompt_budget.saturating_sub(fixed_request_deduction);
    let uncalibrated_trigger_effective_budget = compaction_trigger_budget
        .min(raw_hard_prompt_budget)
        .saturating_sub(fixed_request_deduction)
        .min(uncalibrated_hard_effective_budget);
    let trigger_budget_fallback_applied = uncalibrated_trigger_effective_budget == 0;

    let calibrated_positive_delta = options.calibrated_positive_delta_tokens;
    // Keep structural projection (`BaselineOverBudget` and `max_cut` structural
    // fallback) on `uncalibrated_hard_effective_budget` so pre-send Stage-2 tool
    // caps remain structurally composable with Stage-3 `recent_turns` trimming,
    // while deducting `calibrated_positive_delta` once from all watermarks,
    // fast-path reuse, and `active_target_ceiling` (`recap_budget`).
    let hard_effective_budget_estimated_tokens = uncalibrated_hard_effective_budget;
    let calibrated_hard_effective_budget =
        uncalibrated_hard_effective_budget.saturating_sub(calibrated_positive_delta);
    let trigger_effective_budget_estimated_tokens = uncalibrated_trigger_effective_budget
        .saturating_sub(calibrated_positive_delta)
        .min(calibrated_hard_effective_budget);
    let effective_budget_estimated_tokens = if trigger_budget_fallback_applied {
        calibrated_hard_effective_budget
    } else {
        trigger_effective_budget_estimated_tokens
    };

    let raw_target_total = if trigger_budget_fallback_applied {
        raw_hard_prompt_budget.saturating_mul(COMPACTION_TARGET_RATIO_PERCENT) / 100
    } else {
        (raw_hard_prompt_budget.saturating_mul(COMPACTION_TARGET_RATIO_PERCENT) / 100).min(
            compaction_trigger_budget
                .min(raw_hard_prompt_budget)
                .saturating_mul(65)
                / 100,
        )
    };
    let base_prompt_target = raw_target_total
        .saturating_sub(fixed_request_deduction)
        .saturating_sub(calibrated_positive_delta);

    let active_tail_tool_output_trigger =
        options.active_tail_tool_output_trigger.unwrap_or_else(|| {
            default_active_tail_tool_output_trigger(
                effective_budget_estimated_tokens,
                tool_output_budget,
            )
        });
    let active_tail_tool_output_target = if active_tail_tool_output_trigger < usize::MAX {
        active_tail_tool_output_trigger.saturating_mul(COMPACTION_TARGET_RATIO_PERCENT) / 100
    } else {
        usize::MAX
    };
    let active_tail_tool_trigger_stat =
        (active_tail_tool_output_trigger < usize::MAX).then_some(active_tail_tool_output_trigger);

    let estimated_baseline_tokens = system_prompt_estimated_tokens
        .saturating_add(context_attachment_estimated_tokens)
        .saturating_add(runtime_reminder_estimated_tokens)
        .saturating_add(current_time_estimated_tokens);

    let minimum_exact_round_estimated_tokens =
        rounds.last().map(estimate_round_tokens).unwrap_or_default();
    let minimum_tail_start = rounds.len().saturating_sub(1);
    let minimum_preserved_follow_ups = preserved_follow_up_messages(&rounds[..minimum_tail_start]);
    let minimum_preserved_follow_up_tokens = rounds[..minimum_tail_start]
        .iter()
        .flat_map(|round| &round.follow_up_user_texts)
        .map(|text| estimate_text_tokens(text))
        .sum::<usize>();
    let mut minimum_viable_conversation = vec![ConversationMessage::UserBlocks(
        prompt_frame.context_blocks.clone(),
    )];
    push_runtime_reminder_message(&mut minimum_viable_conversation, runtime_reminder);
    minimum_viable_conversation.extend(minimum_preserved_follow_ups.clone());
    if let Some(last_round) = rounds.last() {
        minimum_viable_conversation.extend(exact_round_messages(last_round));
    }
    push_inference_time_message(&mut minimum_viable_conversation, current_time);
    let minimum_projection_estimated_tokens =
        estimate_projection_tokens(prompt_frame, &minimum_viable_conversation);

    let target_is_inverted = base_prompt_target <= estimated_baseline_tokens;
    let soft_headroom_above_baseline =
        effective_budget_estimated_tokens.saturating_sub(estimated_baseline_tokens);
    let hard_margin_above_soft =
        calibrated_hard_effective_budget.saturating_sub(effective_budget_estimated_tokens);
    // Purely baseline-determined saturation (independent of `rounds` / `last_round`) so
    // `active_target_ceiling` and `recap_budget` stay strictly monotonic in `fixed_plus_tail`.
    let baseline_saturates_soft_line = target_is_inverted
        && (estimated_baseline_tokens >= effective_budget_estimated_tokens
            || (hard_margin_above_soft > 0
                && soft_headroom_above_baseline <= hard_margin_above_soft / 3));
    let soft_line_uncalibrated_saturated = baseline_saturates_soft_line
        || (target_is_inverted
            && rounds.len() >= 2
            && minimum_projection_estimated_tokens >= effective_budget_estimated_tokens);
    let prompt_target_effective_tokens = if baseline_saturates_soft_line {
        estimated_baseline_tokens.saturating_add(
            calibrated_hard_effective_budget
                .saturating_sub(estimated_baseline_tokens)
                .saturating_mul(COMPACTION_TARGET_RATIO_PERCENT)
                / 100,
        )
    } else if target_is_inverted
        || (rounds.len() >= 2
            && base_prompt_target <= minimum_projection_estimated_tokens
            && minimum_projection_estimated_tokens < effective_budget_estimated_tokens)
    {
        estimated_baseline_tokens.saturating_add(
            effective_budget_estimated_tokens
                .saturating_sub(estimated_baseline_tokens)
                .saturating_mul(COMPACTION_TARGET_RATIO_PERCENT)
                / 100,
        )
    } else {
        base_prompt_target.min(effective_budget_estimated_tokens)
    };

    // When the latest round is an explicit output-limit recovery continuation,
    // prefer keeping the last 2 rounds in the exact tail whenever that neither
    // violates an already-committed `active_cut` nor explicit constraints, and
    // degrades gracefully to 1 round whenever 2 rounds do not fit. Note that two
    // consecutive empty truncations leave two empty recovery rounds as the last 2
    // rounds and do not carry earlier tool output blocks.
    let preferred_two_round_output_recovery_cut = (rounds.len() >= 2
        && rounds
            .last()
            .is_some_and(|round| round.output_limit_recovery_continuation))
    .then(|| rounds.len() - 2)
    .filter(|&preferred_cut| current_cut <= preferred_cut && required_tail_start <= preferred_cut);

    let baseline_over_budget =
        |reason: &str,
         minimum_exact_round_estimated_tokens: usize,
         minimum_projection_estimated_tokens: usize| {
            TurnLocalProjectionOutcome::BaselineOverBudget(TurnLocalBaselineOverBudget {
                reason: reason.to_string(),
                estimated_baseline_tokens,
                minimum_exact_round_estimated_tokens,
                minimum_projection_estimated_tokens,
                effective_budget_estimated_tokens: hard_effective_budget_estimated_tokens,
                tool_overhead_estimated_tokens,
                system_prompt_estimated_tokens,
                context_attachment_estimated_tokens,
            })
        };

    let mut exact_conversation = vec![ConversationMessage::UserBlocks(
        prompt_frame.context_blocks.clone(),
    )];
    push_runtime_reminder_message(&mut exact_conversation, runtime_reminder);
    for round in rounds {
        exact_conversation.extend(exact_round_messages(round));
    }
    push_inference_time_message(&mut exact_conversation, current_time);
    let exact_estimated_tokens = estimate_projection_tokens(prompt_frame, &exact_conversation);

    let mut prompt_triggered = false;
    let mut tool_output_triggered = false;
    let mut single_round_tool_bounded: Option<(
        Vec<ConversationMessage>,
        ToolResultProjectionStats,
        usize,
    )> = None;

    // Fast path: try preserving `active_cut` byte-frozen without advancing `cut_round`.
    let mut frozen_at_max_cut_fit: Option<(
        Vec<ConversationMessage>,
        ToolResultProjectionStats,
        usize,
    )> = None;
    let mut frozen_at_preferred_cut_fit: Option<(
        Vec<ConversationMessage>,
        ToolResultProjectionStats,
        usize,
    )> = None;
    if required_tail_start <= current_cut {
        if let Some((mut tail_messages, tail_stats, last_round_tool_compacted)) =
            project_tail_rounds(&rounds[current_cut..], tool_output_budget, constraints)
        {
            let mut conversation = vec![ConversationMessage::UserBlocks(
                prompt_frame.context_blocks.clone(),
            )];
            push_runtime_reminder_message(&mut conversation, runtime_reminder);
            if current_cut > 0 {
                if !active_cut.frozen_recap.trim().is_empty() {
                    conversation.push(ConversationMessage::UserText(
                        active_cut.frozen_recap.clone(),
                    ));
                }
                conversation.extend(preserved_follow_up_messages(&rounds[..current_cut]));
            }
            conversation.append(&mut tail_messages);
            push_inference_time_message(&mut conversation, current_time);

            let projected_tokens = estimate_projection_tokens(prompt_frame, &conversation);
            let soft_input_estimate = estimate_input(
                ProjectionInputEstimate::new(prompt_frame, &conversation, available_tools),
                active_cut.epoch,
            )
            .saturating_sub(tool_overhead_estimated_tokens);

            let minimum_scaled_soft_tokens =
                if soft_input_estimate > projected_tokens && projected_tokens > 0 {
                    let numer = (minimum_projection_estimated_tokens as u128)
                        .saturating_mul(soft_input_estimate as u128);
                    usize::try_from(numer / (projected_tokens as u128)).unwrap_or(usize::MAX)
                } else {
                    minimum_projection_estimated_tokens
                };
            let fast_path_soft_line_saturated = soft_line_uncalibrated_saturated
                || (target_is_inverted
                    && options.remote_window_effective_tokens.is_none()
                    && minimum_scaled_soft_tokens >= uncalibrated_trigger_effective_budget);
            let fits_hard_bounds = projected_tokens <= calibrated_hard_effective_budget
                && (options.remote_window_effective_tokens.is_some()
                    || minimum_scaled_soft_tokens >= uncalibrated_hard_effective_budget
                    || soft_input_estimate <= uncalibrated_hard_effective_budget);

            prompt_triggered = !fits_hard_bounds
                || if let Some(remote_tokens) = options.remote_window_effective_tokens {
                    remote_tokens >= compaction_trigger_budget
                } else if fast_path_soft_line_saturated {
                    false
                } else {
                    soft_input_estimate > uncalibrated_trigger_effective_budget
                };
            tool_output_triggered = rounds.len() >= 2
                && active_tail_tool_output_trigger < usize::MAX
                && tail_stats.tool_output_tokens > active_tail_tool_output_trigger;

            if !prompt_triggered && !tool_output_triggered {
                let compaction = (current_cut == 0
                    && tail_stats.compacted_tool_results > 0
                    && (rounds.len() < 2 || last_round_tool_compacted))
                    .then_some(TurnLocalCompactionStats {
                        trigger_reason: "tool_output_budget_exceeded",
                        compaction_epoch: active_cut.epoch,
                        cut_advanced: false,
                        compacted_rounds: 0,
                        exact_tail_rounds: rounds.len(),
                        degraded_rounds: 0,
                        pre_compaction_estimated_tokens: exact_estimated_tokens,
                        projected_estimated_tokens: projected_tokens,
                        prompt_budget_estimated_tokens: request_prompt_budget,
                        compaction_trigger_estimated_tokens: compaction_trigger_budget,
                        target_budget_estimated_tokens: prompt_target_effective_tokens,
                        keep_recent_estimated_tokens: keep_recent_budget,
                        tool_output_budget_estimated_tokens: tool_output_budget,
                        active_tail_tool_output_estimated_tokens: tail_stats.tool_output_tokens,
                        active_tail_tool_output_trigger_estimated_tokens:
                            active_tail_tool_trigger_stat,
                        effective_budget_estimated_tokens:
                            trigger_effective_budget_estimated_tokens,
                        tool_overhead_estimated_tokens,
                        compacted_tool_results: tail_stats.compacted_tool_results,
                        preserved_artifact_refs: tail_stats.preserved_artifact_refs,
                        trigger_budget_fallback_applied: false,
                        strict_fallback_applied: false,
                        last_round_degraded: false,
                    });
                return TurnLocalProjectionOutcome::Projection(TurnLocalProjection {
                    conversation,
                    compaction,
                    active_cut_round: active_cut.cut_round,
                    active_cut_epoch: active_cut.epoch,
                    cut_advanced: false,
                });
            }

            if rounds.len() < 2 {
                single_round_tool_bounded = Some((conversation, tail_stats, projected_tokens));
            } else if current_cut >= rounds.len().saturating_sub(1)
                && projected_tokens <= hard_effective_budget_estimated_tokens
            {
                frozen_at_max_cut_fit = Some((conversation, tail_stats, projected_tokens));
            } else if preferred_two_round_output_recovery_cut == Some(current_cut)
                && fits_hard_bounds
                && !tool_output_triggered
            {
                frozen_at_preferred_cut_fit = Some((conversation, tail_stats, projected_tokens));
            }
        } else {
            prompt_triggered = true;
        }
    }

    // Try folding consecutive identical tool-call rounds only when uncompacted
    // and no recovery constraint pins earlier rounds into a recap.
    if current_cut == 0
        && required_tail_start == 0
        && constraints.round_tool_output_budgets.is_empty()
        && prompt_triggered
    {
        if let Some(outcome) = fold_repeated_tool_call_rounds(
            prompt_frame,
            runtime_reminder,
            current_time,
            rounds,
            exact_estimated_tokens,
            request_prompt_budget,
            compaction_trigger_budget,
            prompt_target_effective_tokens,
            keep_recent_budget,
            tool_output_budget,
            active_tail_tool_trigger_stat,
            effective_budget_estimated_tokens,
            tool_overhead_estimated_tokens,
            trigger_budget_fallback_applied,
        ) {
            return outcome;
        }
    }

    // A round recap cannot reduce a single-round history. When the tool-bounded
    // projection fits the hard request budget, return it so Tier-0 tool output
    // limits and per-round recovery constraints are enforced.
    if rounds.len() < 2 {
        if let Some((conversation, tail_stats, projected_tokens)) = single_round_tool_bounded {
            if projected_tokens <= hard_effective_budget_estimated_tokens {
                let compaction =
                    (tail_stats.compacted_tool_results > 0).then_some(TurnLocalCompactionStats {
                        trigger_reason: "tool_output_budget_exceeded",
                        compaction_epoch: active_cut.epoch,
                        cut_advanced: false,
                        compacted_rounds: 0,
                        exact_tail_rounds: rounds.len(),
                        degraded_rounds: 0,
                        pre_compaction_estimated_tokens: exact_estimated_tokens,
                        projected_estimated_tokens: projected_tokens,
                        prompt_budget_estimated_tokens: request_prompt_budget,
                        compaction_trigger_estimated_tokens: compaction_trigger_budget,
                        target_budget_estimated_tokens: prompt_target_effective_tokens,
                        keep_recent_estimated_tokens: keep_recent_budget,
                        tool_output_budget_estimated_tokens: tool_output_budget,
                        active_tail_tool_output_estimated_tokens: tail_stats.tool_output_tokens,
                        active_tail_tool_output_trigger_estimated_tokens:
                            active_tail_tool_trigger_stat,
                        effective_budget_estimated_tokens: hard_effective_budget_estimated_tokens,
                        tool_overhead_estimated_tokens,
                        compacted_tool_results: tail_stats.compacted_tool_results,
                        preserved_artifact_refs: tail_stats.preserved_artifact_refs,
                        trigger_budget_fallback_applied,
                        strict_fallback_applied: false,
                        last_round_degraded: false,
                    });
                return TurnLocalProjectionOutcome::Projection(TurnLocalProjection {
                    conversation,
                    compaction,
                    active_cut_round: active_cut.cut_round,
                    active_cut_epoch: active_cut.epoch,
                    cut_advanced: false,
                });
            }
        }
    }

    if minimum_projection_estimated_tokens > hard_effective_budget_estimated_tokens {
        // Prefer a recoverable structured tool projection before any text
        // degradation. Extreme degradation only trims AssistantBlock::Text and
        // never raw-truncates ToolResultBlock JSON.
        if let Some(last_round) = rounds.last() {
            let last_round_tool_budget = constraints
                .effective_tool_output_budget_for_round(last_round.round, tool_output_budget);
            if let Some((compacted_messages, tool_stats)) =
                compacted_round_messages(last_round, last_round_tool_budget)
            {
                let mut compacted_conversation = vec![ConversationMessage::UserBlocks(
                    prompt_frame.context_blocks.clone(),
                )];
                push_runtime_reminder_message(&mut compacted_conversation, runtime_reminder);
                compacted_conversation.extend(minimum_preserved_follow_ups.clone());
                compacted_conversation.extend(compacted_messages);
                push_inference_time_message(&mut compacted_conversation, current_time);
                let compacted_projection_estimated_tokens =
                    estimate_projection_tokens(prompt_frame, &compacted_conversation);
                if tool_stats.compacted_tool_results > 0
                    && compacted_projection_estimated_tokens
                        <= hard_effective_budget_estimated_tokens
                {
                    return TurnLocalProjectionOutcome::Projection(TurnLocalProjection {
                        conversation: compacted_conversation,
                        compaction: Some(TurnLocalCompactionStats {
                            trigger_reason: "estimated_tokens_exceeded_trigger",
                            compaction_epoch: active_cut.epoch,
                            cut_advanced: false,
                            compacted_rounds: rounds.len().saturating_sub(1),
                            exact_tail_rounds: 1,
                            degraded_rounds: 1,
                            pre_compaction_estimated_tokens: exact_estimated_tokens,
                            projected_estimated_tokens: compacted_projection_estimated_tokens,
                            prompt_budget_estimated_tokens: request_prompt_budget,
                            compaction_trigger_estimated_tokens: compaction_trigger_budget,
                            target_budget_estimated_tokens: prompt_target_effective_tokens,
                            keep_recent_estimated_tokens: keep_recent_budget,
                            tool_output_budget_estimated_tokens: last_round_tool_budget,
                            active_tail_tool_output_estimated_tokens: tool_stats.tool_output_tokens,
                            active_tail_tool_output_trigger_estimated_tokens:
                                active_tail_tool_trigger_stat,
                            effective_budget_estimated_tokens:
                                hard_effective_budget_estimated_tokens,
                            tool_overhead_estimated_tokens,
                            compacted_tool_results: tool_stats.compacted_tool_results,
                            preserved_artifact_refs: tool_stats.preserved_artifact_refs,
                            trigger_budget_fallback_applied,
                            strict_fallback_applied: true,
                            last_round_degraded: true,
                        }),
                        active_cut_round: active_cut.cut_round,
                        active_cut_epoch: active_cut.epoch,
                        cut_advanced: false,
                    });
                }
                if tool_stats.compacted_tool_results > 0 {
                    return baseline_over_budget(
                        "minimum_compact_tool_receipt_unfit",
                        minimum_exact_round_estimated_tokens,
                        compacted_projection_estimated_tokens,
                    );
                }
            } else if last_round
                .tool_results
                .iter()
                .any(|result| estimate_tool_result_block_tokens(result) > last_round_tool_budget)
            {
                return baseline_over_budget(
                    "minimum_compact_tool_receipt_unfit",
                    minimum_exact_round_estimated_tokens,
                    minimum_projection_estimated_tokens,
                );
            }

            let degraded_available_tokens = hard_effective_budget_estimated_tokens
                .saturating_sub(estimated_baseline_tokens)
                .saturating_sub(minimum_preserved_follow_up_tokens);
            let mut degraded_conversation = vec![ConversationMessage::UserBlocks(
                prompt_frame.context_blocks.clone(),
            )];
            push_runtime_reminder_message(&mut degraded_conversation, runtime_reminder);
            degraded_conversation.extend(minimum_preserved_follow_ups.clone());
            let (degraded_messages, _trimmed) =
                degraded_round_messages(last_round, degraded_available_tokens);
            degraded_conversation.extend(degraded_messages);
            push_inference_time_message(&mut degraded_conversation, current_time);
            let degraded_projection_estimated_tokens =
                estimate_projection_tokens(prompt_frame, &degraded_conversation);
            if degraded_projection_estimated_tokens <= hard_effective_budget_estimated_tokens {
                return TurnLocalProjectionOutcome::Projection(TurnLocalProjection {
                    conversation: degraded_conversation,
                    compaction: Some(TurnLocalCompactionStats {
                        trigger_reason: "estimated_tokens_exceeded_trigger",
                        compaction_epoch: active_cut.epoch,
                        cut_advanced: false,
                        compacted_rounds: rounds.len().saturating_sub(1),
                        exact_tail_rounds: 1,
                        degraded_rounds: 1,
                        pre_compaction_estimated_tokens: exact_estimated_tokens,
                        projected_estimated_tokens: degraded_projection_estimated_tokens,
                        prompt_budget_estimated_tokens: request_prompt_budget,
                        compaction_trigger_estimated_tokens: compaction_trigger_budget,
                        target_budget_estimated_tokens: prompt_target_effective_tokens,
                        keep_recent_estimated_tokens: keep_recent_budget,
                        tool_output_budget_estimated_tokens: tool_output_budget,
                        active_tail_tool_output_estimated_tokens: last_round
                            .tool_results
                            .iter()
                            .map(estimate_tool_result_block_tokens)
                            .sum(),
                        active_tail_tool_output_trigger_estimated_tokens:
                            active_tail_tool_trigger_stat,
                        effective_budget_estimated_tokens: hard_effective_budget_estimated_tokens,
                        tool_overhead_estimated_tokens,
                        compacted_tool_results: 0,
                        preserved_artifact_refs: 0,
                        trigger_budget_fallback_applied,
                        strict_fallback_applied: true,
                        last_round_degraded: true,
                    }),
                    active_cut_round: active_cut.cut_round,
                    active_cut_epoch: active_cut.epoch,
                    cut_advanced: false,
                });
            }
        }
        return baseline_over_budget(
            "minimum_exact_round_unfit",
            minimum_exact_round_estimated_tokens,
            minimum_projection_estimated_tokens,
        );
    }

    // Dual-watermark hysteresis cut advancement: select the smallest
    // `new_cut > old_cut` (respecting `constraints.required_tail_start`) that
    // returns both watermarks to `<= target` (`<= 55%`). If even keeping only
    // the last 1 exact round still exceeds target, take the maximum legal cut
    // (`rounds.len() - 1`) that fits `hard_effective_budget`.
    let constraint_driven =
        !prompt_triggered && !tool_output_triggered && required_tail_start > current_cut;
    let trigger_reason = if constraint_driven {
        "recovery_constraint_tail_cap"
    } else if tool_output_triggered && !prompt_triggered {
        "tool_output_budget_exceeded"
    } else {
        "estimated_tokens_exceeded_trigger"
    };
    let max_cut = minimum_tail_start;

    // If `current_cut` is already at `max_cut` (only 1 exact tail round left)
    // and the existing frozen cut still fits `hard_effective_budget`, preserve
    // `active_cut` verbatim without fabricating a no-op epoch advance.
    if current_cut >= max_cut {
        if let Some((conversation, _tail_stats, _projected_tokens)) = frozen_at_max_cut_fit {
            return TurnLocalProjectionOutcome::Projection(TurnLocalProjection {
                conversation,
                compaction: None,
                active_cut_round: active_cut.cut_round,
                active_cut_epoch: active_cut.epoch,
                cut_advanced: false,
            });
        }
    }
    if preferred_two_round_output_recovery_cut == Some(current_cut) {
        if let Some((conversation, _tail_stats, _projected_tokens)) = frozen_at_preferred_cut_fit {
            return TurnLocalProjectionOutcome::Projection(TurnLocalProjection {
                conversation,
                compaction: None,
                active_cut_round: active_cut.cut_round,
                active_cut_epoch: active_cut.epoch,
                cut_advanced: false,
            });
        }
    }

    let min_new_cut = required_tail_start.max(current_cut.saturating_add(1));
    let active_target_ceiling = if baseline_saturates_soft_line {
        estimated_baseline_tokens.saturating_add(
            calibrated_hard_effective_budget
                .saturating_sub(estimated_baseline_tokens)
                .saturating_mul(COMPACTION_TARGET_RATIO_PERCENT)
                / 100,
        )
    } else if prompt_triggered {
        prompt_target_effective_tokens
    } else {
        effective_budget_estimated_tokens
    }
    .min(calibrated_hard_effective_budget);

    struct CandidateCut {
        cut_round: usize,
        frozen_recap: String,
        conversation: Vec<ConversationMessage>,
        projected_tokens: usize,
        tool_stats: ToolResultProjectionStats,
    }

    let mut chosen: Option<CandidateCut> = None;
    let mut fallback_candidate: Option<CandidateCut> = None;

    if min_new_cut <= max_cut {
        let precomputed_recap_lines: Vec<String> =
            rounds.iter().map(build_round_recap_line).collect();
        let mut follow_up_tokens_prefix = Vec::with_capacity(rounds.len() + 1);
        follow_up_tokens_prefix.push(0usize);
        for round in rounds {
            let round_tokens: usize = round
                .follow_up_user_texts
                .iter()
                .map(|text| estimate_text_tokens(text))
                .sum();
            let next = follow_up_tokens_prefix
                .last()
                .copied()
                .unwrap_or(0)
                .saturating_add(round_tokens);
            follow_up_tokens_prefix.push(next);
        }

        let evaluate_cut = |candidate_cut: usize| -> Option<(CandidateCut, bool)> {
            let (projected_exact_tail, tool_stats, _) =
                project_tail_rounds(&rounds[candidate_cut..], tool_output_budget, constraints)?;
            let exact_tail_tokens: usize = projected_exact_tail
                .iter()
                .map(estimate_message_tokens)
                .sum();
            let preserved_follow_ups = preserved_follow_up_messages(&rounds[..candidate_cut]);
            let preserved_follow_up_tokens = follow_up_tokens_prefix[candidate_cut];
            let fixed_plus_tail = estimated_baseline_tokens
                .saturating_add(preserved_follow_up_tokens)
                .saturating_add(exact_tail_tokens);

            // Monotonically non-increasing recap budget under fixed calibration
            // (`<= 16,000` and bounded by `active_target_ceiling`), prioritizing
            // cuts that satisfy the active target ceiling without upward step
            // cliffs across `effective_budget_estimated_tokens`.
            let recap_budget = active_target_ceiling
                .saturating_sub(fixed_plus_tail)
                .min(MAX_FROZEN_RECAP_BUDGET_TOKENS);

            let frozen = build_frozen_compacted_recap(
                rounds,
                &precomputed_recap_lines,
                current_cut,
                candidate_cut,
                recap_budget,
            );

            let mut conversation = vec![ConversationMessage::UserBlocks(
                prompt_frame.context_blocks.clone(),
            )];
            push_runtime_reminder_message(&mut conversation, runtime_reminder);
            if !frozen.text.trim().is_empty() {
                conversation.push(ConversationMessage::UserText(frozen.text.clone()));
            }
            conversation.extend(preserved_follow_ups);
            conversation.extend(projected_exact_tail);
            push_inference_time_message(&mut conversation, current_time);

            let projected_tokens = estimate_projection_tokens(prompt_frame, &conversation);
            let fits_prompt_target = projected_tokens <= active_target_ceiling;
            let fits_tool_target = if tool_output_triggered {
                tool_stats.tool_output_tokens <= active_tail_tool_output_target
            } else {
                tool_stats.tool_output_tokens <= active_tail_tool_output_trigger
            };
            let has_useful_recap_headroom = candidate_cut == max_cut
                || recap_budget >= MIN_USEFUL_RECAP_BUDGET_TOKENS
                || !frozen.text.trim().is_empty();
            let meets_targets = fits_prompt_target
                && fits_tool_target
                && has_useful_recap_headroom
                && projected_tokens <= calibrated_hard_effective_budget;

            Some((
                CandidateCut {
                    cut_round: candidate_cut,
                    frozen_recap: frozen.text,
                    conversation,
                    projected_tokens,
                    tool_stats,
                },
                meets_targets,
            ))
        };

        if let Some(preferred_cut) = preferred_two_round_output_recovery_cut
            .filter(|&preferred_cut| min_new_cut <= preferred_cut && preferred_cut < max_cut)
        {
            for candidate_cut in min_new_cut..=preferred_cut {
                let Some((candidate, meets_targets)) = evaluate_cut(candidate_cut) else {
                    continue;
                };
                if meets_targets {
                    chosen = Some(candidate);
                    break;
                }
                let fits_tool_ceiling =
                    candidate.tool_stats.tool_output_tokens <= active_tail_tool_output_trigger;
                if candidate.projected_tokens <= calibrated_hard_effective_budget
                    && fits_tool_ceiling
                {
                    fallback_candidate = Some(candidate);
                }
            }
            if chosen.is_none() && fallback_candidate.is_none() {
                for candidate_cut in (preferred_cut + 1)..=max_cut {
                    let Some((candidate, meets_targets)) = evaluate_cut(candidate_cut) else {
                        continue;
                    };
                    if meets_targets {
                        chosen = Some(candidate);
                        break;
                    }
                    if candidate.projected_tokens <= hard_effective_budget_estimated_tokens {
                        fallback_candidate = Some(candidate);
                    }
                }
            }
        } else {
            for candidate_cut in min_new_cut..=max_cut {
                let Some((candidate, meets_targets)) = evaluate_cut(candidate_cut) else {
                    continue;
                };
                if meets_targets {
                    chosen = Some(candidate);
                    break;
                }
                if candidate.projected_tokens <= hard_effective_budget_estimated_tokens {
                    // Keep advancing toward `max_cut` so if target cannot be met, we
                    // take the maximum legal cut (`rounds.len() - 1`).
                    fallback_candidate = Some(candidate);
                }
            }
        }
    }

    if let Some(selected) = chosen.or(fallback_candidate) {
        debug_assert!(selected.cut_round > current_cut);
        active_cut.cut_round = selected.cut_round;
        active_cut.epoch = active_cut.epoch.saturating_add(1);
        active_cut.frozen_recap = selected.frozen_recap;
        let strict_fallback_applied = (selected.cut_round == max_cut
            || preferred_two_round_output_recovery_cut == Some(selected.cut_round))
            && ((prompt_triggered && selected.projected_tokens > active_target_ceiling)
                || (tool_output_triggered
                    && selected.tool_stats.tool_output_tokens > active_tail_tool_output_target));
        return TurnLocalProjectionOutcome::Projection(TurnLocalProjection {
            conversation: selected.conversation,
            compaction: Some(TurnLocalCompactionStats {
                trigger_reason,
                compaction_epoch: active_cut.epoch,
                cut_advanced: true,
                compacted_rounds: selected.cut_round,
                exact_tail_rounds: rounds.len().saturating_sub(selected.cut_round),
                degraded_rounds: 0,
                pre_compaction_estimated_tokens: exact_estimated_tokens,
                projected_estimated_tokens: selected.projected_tokens,
                prompt_budget_estimated_tokens: request_prompt_budget,
                compaction_trigger_estimated_tokens: compaction_trigger_budget,
                target_budget_estimated_tokens: prompt_target_effective_tokens,
                keep_recent_estimated_tokens: keep_recent_budget,
                tool_output_budget_estimated_tokens: tool_output_budget,
                active_tail_tool_output_estimated_tokens: selected.tool_stats.tool_output_tokens,
                active_tail_tool_output_trigger_estimated_tokens: active_tail_tool_trigger_stat,
                effective_budget_estimated_tokens,
                tool_overhead_estimated_tokens,
                compacted_tool_results: selected.tool_stats.compacted_tool_results,
                preserved_artifact_refs: selected.tool_stats.preserved_artifact_refs,
                trigger_budget_fallback_applied,
                strict_fallback_applied,
                last_round_degraded: false,
            }),
            active_cut_round: active_cut.cut_round,
            active_cut_epoch: active_cut.epoch,
            cut_advanced: true,
        });
    }

    if let Some(last_round) = rounds.last() {
        let last_round_tool_budget = constraints
            .effective_tool_output_budget_for_round(last_round.round, tool_output_budget);
        let oversized_tool_result = last_round
            .tool_results
            .iter()
            .any(|result| estimate_tool_result_block_tokens(result) > last_round_tool_budget);
        if oversized_tool_result
            && compacted_round_messages(last_round, last_round_tool_budget).is_none()
        {
            return baseline_over_budget(
                "minimum_compact_tool_receipt_unfit",
                minimum_exact_round_estimated_tokens,
                minimum_projection_estimated_tokens,
            );
        }
    }

    // Minimal viable fallback when no recap fit `hard_effective_budget`.
    // Keep `active_cut.frozen_recap` aligned with `minimum_viable_conversation`
    // (which omits the recap) so subsequent fast-path rounds do not oscillate
    // by re-injecting an over-budget recap.
    let cut_advanced = minimum_tail_start > current_cut;
    if cut_advanced {
        active_cut.cut_round = minimum_tail_start;
        active_cut.epoch = active_cut.epoch.saturating_add(1);
        active_cut.frozen_recap.clear();
    } else if !active_cut.frozen_recap.is_empty() {
        active_cut.frozen_recap.clear();
    }
    TurnLocalProjectionOutcome::Projection(TurnLocalProjection {
        conversation: minimum_viable_conversation,
        compaction: Some(TurnLocalCompactionStats {
            trigger_reason,
            compaction_epoch: active_cut.epoch,
            cut_advanced,
            compacted_rounds: minimum_tail_start,
            exact_tail_rounds: rounds.len().saturating_sub(minimum_tail_start),
            degraded_rounds: 0,
            pre_compaction_estimated_tokens: exact_estimated_tokens,
            projected_estimated_tokens: minimum_projection_estimated_tokens,
            prompt_budget_estimated_tokens: request_prompt_budget,
            compaction_trigger_estimated_tokens: compaction_trigger_budget,
            target_budget_estimated_tokens: prompt_target_effective_tokens,
            keep_recent_estimated_tokens: keep_recent_budget,
            tool_output_budget_estimated_tokens: tool_output_budget,
            active_tail_tool_output_estimated_tokens: rounds
                .last()
                .map(|r| {
                    r.tool_results
                        .iter()
                        .map(estimate_tool_result_block_tokens)
                        .sum()
                })
                .unwrap_or_default(),
            active_tail_tool_output_trigger_estimated_tokens: active_tail_tool_trigger_stat,
            effective_budget_estimated_tokens,
            tool_overhead_estimated_tokens,
            compacted_tool_results: 0,
            preserved_artifact_refs: 0,
            trigger_budget_fallback_applied,
            strict_fallback_applied: true,
            last_round_degraded: false,
        }),
        active_cut_round: active_cut.cut_round,
        active_cut_epoch: active_cut.epoch,
        cut_advanced,
    })
}

#[cfg(test)]
mod tests;
