//! Budgeting and projection of captured provider and tool rounds.

use holon_provider::{
    provider::{
        ConversationMessage, ModelBlock, PromptContentBlock, ProviderPromptFrame, ToolResultBlock,
    },
    token_estimate::estimate_image_tokens,
};
use holon_tools::{
    builtins::semantic_projection,
    names as tn,
    spec::{ToolResultEnvelope, ToolResultStatus},
    ToolCall, ToolSpec,
};
use serde_json::Value;
use std::collections::BTreeMap;
use tracing::debug;

use crate::{checkpoint_prompts::CHECKPOINT_RESUME_PROMPT, PromptStability};

mod checkpoint;
mod input_budget;
mod tool_summary;

use checkpoint::build_turn_local_checkpoint_request;
pub use checkpoint::{
    TurnLocalCheckpointAnchor, TurnLocalCheckpointMode, TurnLocalCheckpointSnapshot,
};
pub use input_budget::{ProjectionInputEstimate, TurnInputCalibration};
use tool_summary::build_compacted_round_recap;

const RECAP_TEXT_PREVIEW_LIMIT: usize = 160;
const MIN_EXACT_TAIL_ROUNDS: usize = 2;
pub const CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS: usize = 256;
const DEGRADED_ROUND_PROVENANCE_MARKER: &str = "[runtime: last turn content trimmed to fit prompt budget — truncated sections are marked inline]";
const DEGRADED_ROUND_MINIMUM_CONTENT_CHARS: usize = 200;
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

pub fn build_checkpoint_resume_round(
    round: usize,
    inference_time: String,
    assistant_blocks: Vec<ModelBlock>,
    text_blocks: Vec<String>,
) -> TurnRoundRecord {
    let continuation_text = CHECKPOINT_RESUME_PROMPT.to_string();
    TurnRoundRecord {
        inference_time: Some(inference_time),
        round,
        estimated_tokens: build_round_estimated_tokens_with_controls(
            &assistant_blocks,
            &[],
            &[],
            std::slice::from_ref(&continuation_text),
        ),
        assistant_blocks,
        text_blocks,
        tool_calls: Vec::new(),
        tool_results: Vec::new(),
        tool_result_envelopes: Vec::new(),
        follow_up_user_texts: Vec::new(),
        runtime_control_texts: vec![continuation_text],
    }
}
fn tool_result_invalidates_checkpoint_anchor(envelope: &ToolResultEnvelope) -> bool {
    envelope.status == ToolResultStatus::Success
        && matches!(
            envelope.tool_name.as_str(),
            tn::CREATE_WORK_ITEM
                | tn::PICK_WORK_ITEM
                | tn::UPDATE_WORK_ITEM
                | tn::COMPLETE_WORK_ITEM
                | tn::APPLY_PATCH
        )
}

pub fn round_invalidates_checkpoint_anchor(round: &TurnRoundRecord) -> bool {
    round
        .tool_result_envelopes
        .iter()
        .any(tool_result_invalidates_checkpoint_anchor)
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
    .join("
")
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
    pub compacted_rounds: usize,
    pub exact_tail_rounds: usize,
    pub degraded_rounds: usize,
    pub pre_compaction_estimated_tokens: usize,
    pub projected_estimated_tokens: usize,
    pub prompt_budget_estimated_tokens: usize,
    pub compaction_trigger_estimated_tokens: usize,
    pub keep_recent_estimated_tokens: usize,
    pub tool_output_budget_estimated_tokens: usize,
    pub effective_budget_estimated_tokens: usize,
    pub tool_overhead_estimated_tokens: usize,
    pub compacted_tool_results: usize,
    pub preserved_artifact_refs: usize,
    pub trigger_budget_fallback_applied: bool,
    pub strict_fallback_applied: bool,
    pub checkpoint_request_id: Option<String>,
    pub checkpoint_mode: Option<TurnLocalCheckpointMode>,
    pub checkpoint_anchor_generation: Option<u64>,
    pub checkpoint_base_round: Option<usize>,
    pub previous_checkpoint_round: Option<usize>,
    pub anchor_changed_since_checkpoint: bool,
    pub last_round_degraded: bool,
}

#[derive(Debug, Clone)]
pub struct TurnLocalProjection {
    pub conversation: Vec<ConversationMessage>,
    pub compaction: Option<TurnLocalCompactionStats>,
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

// Turn projection counts characters. Keep this budget distinct from the
// provider admission estimate, which counts UTF-8 bytes.
fn estimate_text_tokens(text: &str) -> usize {
    text.chars().count().saturating_add(3) / 4
}

fn estimate_json_tokens(value: &Value) -> usize {
    estimate_text_tokens(&serde_json::to_string(value).unwrap_or_default())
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

fn estimate_projection_tokens(
    prompt_frame: &ProviderPromptFrame,
    conversation: &[ConversationMessage],
) -> usize {
    let mut total = estimate_prompt_frame_tokens(prompt_frame);
    for message in conversation {
        total = total.saturating_add(match message {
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
        });
    }
    total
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
            if estimate_tool_result_block_tokens(result) <= tool_output_budget_estimated_tokens {
                projected_results.push(result.clone());
                continue;
            }
            let envelope = round.tool_result_envelopes.get(index)?;
            let (content, preserved_artifact_refs) =
                compact_tool_result_envelope(envelope, tool_output_budget_estimated_tokens)?;
            projected_results.push(ToolResultBlock {
                tool_use_id: result.tool_use_id.clone(),
                content,
                is_error: matches!(envelope.status, ToolResultStatus::Error),
                error: envelope.error.clone(),
            });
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

fn degraded_round_messages(
    round: &TurnRoundRecord,
    available_tokens: usize,
) -> (Vec<ConversationMessage>, bool) {
    let trimmable_count = round
        .assistant_blocks
        .iter()
        .filter(|block| matches!(block, ModelBlock::Text { .. }))
        .count()
        + round.tool_results.len();

    if trimmable_count == 0 {
        return (exact_round_messages(round), false);
    }

    // Estimate token cost of non-trimmable blocks (ToolUse, Thinking,
    // RedactedThinking) and subtract from the budget so they don't silently
    // consume the per-item char allocation reserved for trimmable content.
    // Without this deduction, I/O-heavy rounds with large tool calls would
    // exceed the intended degradation budget.
    let non_trimmable_estimated_tokens: usize = round
        .assistant_blocks
        .iter()
        .filter(|block| !matches!(block, ModelBlock::Text { .. }))
        .map(estimate_model_block_tokens)
        .sum();
    let trimmable_available_tokens = available_tokens
        .saturating_sub(non_trimmable_estimated_tokens)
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
    let available_chars = trimmable_available_tokens.saturating_mul(4);
    let per_item_char_limit =
        (available_chars / trimmable_count).max(DEGRADED_ROUND_MINIMUM_CONTENT_CHARS);

    let mut trimmed = false;
    let mut messages = Vec::new();
    push_inference_time_message(&mut messages, round.inference_time.as_deref());

    let mut degraded_assistant = Vec::with_capacity(round.assistant_blocks.len());
    for block in &round.assistant_blocks {
        match block {
            ModelBlock::Text { text } => {
                let char_count = text.chars().count();
                if char_count > per_item_char_limit {
                    let original_tokens = estimate_text_tokens(text);
                    let truncated: String = text.chars().take(per_item_char_limit).collect();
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

    let mut degraded_results = Vec::with_capacity(round.tool_results.len());
    if !round.tool_results.is_empty() {
        for result in &round.tool_results {
            let char_count = result.content.chars().count();
            if char_count > per_item_char_limit {
                let original_tokens = estimate_text_tokens(&result.content);
                let truncated: String = result.content.chars().take(per_item_char_limit).collect();
                degraded_results.push(ToolResultBlock {
                    tool_use_id: result.tool_use_id.clone(),
                    content: format!(
                        "[runtime: tool output trimmed from ~{original_tokens} tokens]\n{truncated}"
                    ),
                    is_error: result.is_error,
                    error: result.error.clone(),
                });
                trimmed = true;
            } else {
                degraded_results.push(result.clone());
            }
        }
    }
    extend_incomplete_tool_results(round, &mut degraded_results);
    if !degraded_results.is_empty() {
        messages.push(ConversationMessage::UserToolResults(degraded_results));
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
fn fold_repeated_tool_call_rounds(
    prompt_frame: &ProviderPromptFrame,
    runtime_reminder: Option<&str>,
    current_time: Option<&str>,
    rounds: &[TurnRoundRecord],
    pre_compaction_estimated_tokens: usize,
    prompt_budget_estimated_tokens: usize,
    compaction_trigger_estimated_tokens: usize,
    keep_recent_estimated_tokens: usize,
    tool_output_budget_estimated_tokens: usize,
    effective_budget_estimated_tokens: usize,
    tool_overhead_estimated_tokens: usize,
    trigger_budget_fallback_applied: bool,
) -> Option<TurnLocalProjectionOutcome> {
    // Detect if there are any consecutive identical rounds to fold.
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
        return None; // Folding wasn't enough; fall through to more aggressive compaction.
    }

    Some(TurnLocalProjectionOutcome::Projection(
        TurnLocalProjection {
            conversation,
            compaction: Some(TurnLocalCompactionStats {
                trigger_reason: "estimated_tokens_exceeded_trigger",
                compacted_rounds: folded_count,
                exact_tail_rounds: rounds.len().saturating_sub(folded_count),
                degraded_rounds: 0,
                pre_compaction_estimated_tokens,
                projected_estimated_tokens,
                prompt_budget_estimated_tokens,
                compaction_trigger_estimated_tokens,
                keep_recent_estimated_tokens,
                tool_output_budget_estimated_tokens,
                effective_budget_estimated_tokens,
                tool_overhead_estimated_tokens,
                compacted_tool_results: tool_stats.compacted_tool_results,
                preserved_artifact_refs: tool_stats.preserved_artifact_refs,
                trigger_budget_fallback_applied,
                strict_fallback_applied: false,
                checkpoint_request_id: None,
                checkpoint_mode: None,
                checkpoint_anchor_generation: None,
                checkpoint_base_round: None,
                previous_checkpoint_round: None,
                anchor_changed_since_checkpoint: false,
                last_round_degraded: false,
            }),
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

fn select_exact_tail_start(rounds: &[TurnRoundRecord], keep_recent_budget: usize) -> usize {
    if rounds.len() <= MIN_EXACT_TAIL_ROUNDS {
        return 0;
    }

    // Check if the newest round alone exceeds the budget
    let newest_round_tokens = estimate_round_tokens(rounds.last().unwrap());
    if newest_round_tokens > keep_recent_budget {
        // When the newest round is oversized, ensure we keep at least MIN_EXACT_TAIL_ROUNDS
        return rounds.len().saturating_sub(MIN_EXACT_TAIL_ROUNDS);
    }

    // Otherwise, respect the budget exactly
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
    checkpoint_state: &TurnLocalCheckpointAnchor<'_>,
    checkpoint_request_id: Option<String>,
    request_prompt_budget: usize,
    keep_recent_budget: usize,
) -> TurnLocalProjectionOutcome {
    build_turn_local_projection_with_runtime_reminder(
        prompt_frame,
        rounds,
        available_tools,
        checkpoint_state,
        checkpoint_request_id,
        request_prompt_budget,
        request_prompt_budget,
        keep_recent_budget,
        usize::MAX,
        None,
    )
}

#[cfg(test)]
fn build_turn_local_projection_with_runtime_reminder(
    prompt_frame: &ProviderPromptFrame,
    rounds: &[TurnRoundRecord],
    available_tools: &[ToolSpec],
    checkpoint_state: &TurnLocalCheckpointAnchor<'_>,
    checkpoint_request_id: Option<String>,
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
        checkpoint_state,
        checkpoint_request_id,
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
    checkpoint_state: &TurnLocalCheckpointAnchor<'_>,
    checkpoint_request_id: Option<String>,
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
        Some(checkpoint_state),
        checkpoint_request_id,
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
    checkpoint_state: Option<&TurnLocalCheckpointAnchor<'_>>,
    checkpoint_request_id: Option<String>,
    request_prompt_budget: usize,
    compaction_trigger_budget: usize,
    keep_recent_budget: usize,
    tool_output_budget: usize,
    runtime_reminder: Option<&str>,
    current_time: Option<&str>,
    estimate_input: impl Fn(ProjectionInputEstimate, bool) -> usize,
) -> TurnLocalProjectionOutcome {
    build_turn_local_projection_with_constraints(
        prompt_frame,
        rounds,
        available_tools,
        checkpoint_state,
        checkpoint_request_id,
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
    checkpoint_state: Option<&TurnLocalCheckpointAnchor<'_>>,
    checkpoint_request_id: Option<String>,
    request_prompt_budget: usize,
    compaction_trigger_budget: usize,
    keep_recent_budget: usize,
    tool_output_budget: usize,
    runtime_reminder: Option<&str>,
    current_time: Option<&str>,
    constraints: &TurnLocalCompactionConstraints,
    estimate_input: impl Fn(ProjectionInputEstimate, bool) -> usize,
) -> TurnLocalProjectionOutcome {
    let required_tail_start = constraints.required_tail_start(rounds.len());
    let tool_overhead_estimated_tokens = estimate_tool_specs_tokens(available_tools);
    let system_prompt_estimated_tokens = estimate_prompt_frame_tokens(prompt_frame);
    let context_attachment_estimated_tokens =
        estimate_prompt_blocks_tokens(&prompt_frame.context_blocks);
    let current_time_estimated_tokens = current_time.map(estimate_text_tokens).unwrap_or_default();
    let runtime_reminder_estimated_tokens = runtime_reminder
        .map(estimate_text_tokens)
        .unwrap_or_default();
    let hard_effective_budget_estimated_tokens = request_prompt_budget
        .saturating_sub(tool_overhead_estimated_tokens)
        .saturating_sub(CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS);
    let trigger_effective_budget_estimated_tokens = compaction_trigger_budget
        .saturating_sub(tool_overhead_estimated_tokens)
        .saturating_sub(CONTINUATION_BUDGET_SAFETY_MARGIN_TOKENS)
        .min(hard_effective_budget_estimated_tokens);
    let estimated_baseline_tokens = system_prompt_estimated_tokens
        .saturating_add(context_attachment_estimated_tokens)
        .saturating_add(runtime_reminder_estimated_tokens)
        .saturating_add(current_time_estimated_tokens);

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
    let mut tool_bounded_conversation = vec![ConversationMessage::UserBlocks(
        prompt_frame.context_blocks.clone(),
    )];
    push_runtime_reminder_message(&mut tool_bounded_conversation, runtime_reminder);
    let mut tool_bounded_stats = ToolResultProjectionStats::default();
    let mut tool_bounded_projection_available = true;
    for round in rounds {
        let round_tool_budget =
            constraints.effective_tool_output_budget_for_round(round.round, tool_output_budget);
        let Some((messages, round_stats)) = compacted_round_messages(round, round_tool_budget)
        else {
            tool_bounded_projection_available = false;
            break;
        };
        tool_bounded_stats.compacted_tool_results = tool_bounded_stats
            .compacted_tool_results
            .saturating_add(round_stats.compacted_tool_results);
        tool_bounded_stats.preserved_artifact_refs = tool_bounded_stats
            .preserved_artifact_refs
            .saturating_add(round_stats.preserved_artifact_refs);
        tool_bounded_conversation.extend(messages);
    }
    let mut tool_bounded_estimated_tokens = None;
    if tool_bounded_projection_available {
        push_inference_time_message(&mut tool_bounded_conversation, current_time);
        let bounded_tokens = estimate_projection_tokens(prompt_frame, &tool_bounded_conversation);
        tool_bounded_estimated_tokens = Some(bounded_tokens);
        let soft_input_estimate = estimate_input(
            ProjectionInputEstimate::new(prompt_frame, &tool_bounded_conversation, available_tools),
            tool_bounded_stats.compacted_tool_results > 0,
        )
        .saturating_sub(tool_overhead_estimated_tokens);
        if required_tail_start == 0
            && soft_input_estimate <= trigger_effective_budget_estimated_tokens
        {
            let compaction = (tool_bounded_stats.compacted_tool_results > 0).then_some(
                TurnLocalCompactionStats {
                    trigger_reason: "tool_output_budget_exceeded",
                    compacted_rounds: 0,
                    exact_tail_rounds: rounds.len(),
                    degraded_rounds: 0,
                    pre_compaction_estimated_tokens: exact_estimated_tokens,
                    projected_estimated_tokens: bounded_tokens,
                    prompt_budget_estimated_tokens: request_prompt_budget,
                    compaction_trigger_estimated_tokens: compaction_trigger_budget,
                    keep_recent_estimated_tokens: keep_recent_budget,
                    tool_output_budget_estimated_tokens: tool_output_budget,
                    effective_budget_estimated_tokens: trigger_effective_budget_estimated_tokens,
                    tool_overhead_estimated_tokens,
                    compacted_tool_results: tool_bounded_stats.compacted_tool_results,
                    preserved_artifact_refs: tool_bounded_stats.preserved_artifact_refs,
                    trigger_budget_fallback_applied: false,
                    strict_fallback_applied: false,
                    checkpoint_request_id: None,
                    checkpoint_mode: None,
                    checkpoint_anchor_generation: None,
                    checkpoint_base_round: None,
                    previous_checkpoint_round: None,
                    anchor_changed_since_checkpoint: false,
                    last_round_degraded: false,
                },
            );
            return TurnLocalProjectionOutcome::Projection(TurnLocalProjection {
                conversation: tool_bounded_conversation,
                compaction,
            });
        }
    }
    let trigger_budget_fallback_applied = trigger_effective_budget_estimated_tokens == 0;
    let effective_budget_estimated_tokens = if trigger_budget_fallback_applied {
        hard_effective_budget_estimated_tokens
    } else {
        trigger_effective_budget_estimated_tokens
    };

    // Try folding consecutive identical tool-call rounds only when no folded
    // history boundary constraint requires keeping earlier rounds in the recap.
    if required_tail_start == 0 && constraints.round_tool_output_budgets.is_empty() {
        let folded = fold_repeated_tool_call_rounds(
            prompt_frame,
            runtime_reminder,
            current_time,
            rounds,
            exact_estimated_tokens,
            request_prompt_budget,
            compaction_trigger_budget,
            keep_recent_budget,
            tool_output_budget,
            effective_budget_estimated_tokens,
            tool_overhead_estimated_tokens,
            trigger_budget_fallback_applied,
        );
        if let Some(outcome) = folded {
            return outcome;
        }
    }

    // A round recap cannot reduce a single-round history. When the tool-bounded
    // projection fits the hard request budget, return it so Tier-0 tool output
    // limits and per-round recovery constraints are enforced rather than
    // bypassing back to exact_conversation.
    if rounds.len() < 2 && tool_bounded_projection_available {
        let projected_estimated_tokens =
            tool_bounded_estimated_tokens.expect("tool-bounded projection tokens were computed");
        if projected_estimated_tokens <= hard_effective_budget_estimated_tokens {
            let compaction = (tool_bounded_stats.compacted_tool_results > 0).then_some(
                TurnLocalCompactionStats {
                    trigger_reason: "tool_output_budget_exceeded",
                    compacted_rounds: 0,
                    exact_tail_rounds: rounds.len(),
                    degraded_rounds: 0,
                    pre_compaction_estimated_tokens: exact_estimated_tokens,
                    projected_estimated_tokens,
                    prompt_budget_estimated_tokens: request_prompt_budget,
                    compaction_trigger_estimated_tokens: compaction_trigger_budget,
                    keep_recent_estimated_tokens: keep_recent_budget,
                    tool_output_budget_estimated_tokens: tool_output_budget,
                    effective_budget_estimated_tokens: hard_effective_budget_estimated_tokens,
                    tool_overhead_estimated_tokens,
                    compacted_tool_results: tool_bounded_stats.compacted_tool_results,
                    preserved_artifact_refs: tool_bounded_stats.preserved_artifact_refs,
                    trigger_budget_fallback_applied,
                    strict_fallback_applied: false,
                    checkpoint_request_id: None,
                    checkpoint_mode: None,
                    checkpoint_anchor_generation: None,
                    checkpoint_base_round: None,
                    previous_checkpoint_round: None,
                    anchor_changed_since_checkpoint: false,
                    last_round_degraded: false,
                },
            );
            return TurnLocalProjectionOutcome::Projection(TurnLocalProjection {
                conversation: tool_bounded_conversation,
                compaction,
            });
        }
    }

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
    if minimum_projection_estimated_tokens > hard_effective_budget_estimated_tokens {
        // Prefer a recoverable projection from the canonical envelope before any
        // text degradation. If the compact receipt itself cannot fit, fail closed.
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
                            compacted_rounds: rounds.len().saturating_sub(1),
                            exact_tail_rounds: 1,
                            degraded_rounds: 1,
                            pre_compaction_estimated_tokens: exact_estimated_tokens,
                            projected_estimated_tokens: compacted_projection_estimated_tokens,
                            prompt_budget_estimated_tokens: request_prompt_budget,
                            compaction_trigger_estimated_tokens: compaction_trigger_budget,
                            keep_recent_estimated_tokens: keep_recent_budget,
                            tool_output_budget_estimated_tokens: last_round_tool_budget,
                            effective_budget_estimated_tokens:
                                hard_effective_budget_estimated_tokens,
                            tool_overhead_estimated_tokens,
                            compacted_tool_results: tool_stats.compacted_tool_results,
                            preserved_artifact_refs: tool_stats.preserved_artifact_refs,
                            trigger_budget_fallback_applied,
                            strict_fallback_applied: true,
                            checkpoint_request_id: None,
                            checkpoint_mode: None,
                            checkpoint_anchor_generation: None,
                            checkpoint_base_round: None,
                            previous_checkpoint_round: None,
                            anchor_changed_since_checkpoint: false,
                            last_round_degraded: true,
                        }),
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

            // Assistant text remains degradable when tool results are already bounded.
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
                        compacted_rounds: rounds.len().saturating_sub(1),
                        exact_tail_rounds: 1,
                        degraded_rounds: 1,
                        pre_compaction_estimated_tokens: exact_estimated_tokens,
                        projected_estimated_tokens: degraded_projection_estimated_tokens,
                        prompt_budget_estimated_tokens: request_prompt_budget,
                        compaction_trigger_estimated_tokens: compaction_trigger_budget,
                        keep_recent_estimated_tokens: keep_recent_budget,
                        tool_output_budget_estimated_tokens: tool_output_budget,
                        effective_budget_estimated_tokens: hard_effective_budget_estimated_tokens,
                        tool_overhead_estimated_tokens,
                        compacted_tool_results: 0,
                        preserved_artifact_refs: 0,
                        trigger_budget_fallback_applied,
                        strict_fallback_applied: true,
                        checkpoint_request_id: None,
                        checkpoint_mode: None,
                        checkpoint_anchor_generation: None,
                        checkpoint_base_round: None,
                        previous_checkpoint_round: None,
                        anchor_changed_since_checkpoint: false,
                        last_round_degraded: true,
                    }),
                });
            }
        }
        return baseline_over_budget(
            "minimum_exact_round_unfit",
            minimum_exact_round_estimated_tokens,
            minimum_projection_estimated_tokens,
        );
    }

    let preferred_tail_start = select_exact_tail_start(rounds, keep_recent_budget)
        .max(1)
        .max(required_tail_start);
    let mut best_constrained_tail: Option<TurnLocalProjection> = None;

    'tail: for tail_start in preferred_tail_start..=minimum_tail_start {
        let mut conversation = vec![ConversationMessage::UserBlocks(
            prompt_frame.context_blocks.clone(),
        )];
        push_runtime_reminder_message(&mut conversation, runtime_reminder);
        let exact_tail = &rounds[tail_start..];
        let mut projected_exact_tail = Vec::new();
        let mut tool_stats = ToolResultProjectionStats::default();
        for round in exact_tail {
            let round_tool_budget =
                constraints.effective_tool_output_budget_for_round(round.round, tool_output_budget);
            let Some((messages, round_stats)) = compacted_round_messages(round, round_tool_budget)
            else {
                continue 'tail;
            };
            tool_stats.compacted_tool_results = tool_stats
                .compacted_tool_results
                .saturating_add(round_stats.compacted_tool_results);
            tool_stats.preserved_artifact_refs = tool_stats
                .preserved_artifact_refs
                .saturating_add(round_stats.preserved_artifact_refs);
            projected_exact_tail.extend(messages);
        }
        let exact_tail_tokens = projected_exact_tail
            .iter()
            .map(|message| match message {
                ConversationMessage::UserText(text) => estimate_text_tokens(text),
                ConversationMessage::UserBlocks(blocks) => estimate_prompt_blocks_tokens(blocks),
                ConversationMessage::AssistantBlocks(blocks) => {
                    blocks.iter().map(estimate_model_block_tokens).sum()
                }
                ConversationMessage::UserToolResults(results) => {
                    results.iter().map(estimate_tool_result_block_tokens).sum()
                }
                ConversationMessage::UserImage {
                    prompt,
                    data_base64,
                    ..
                } => {
                    estimate_text_tokens(prompt).saturating_add(estimate_image_tokens(data_base64))
                }
            })
            .sum::<usize>();
        let can_include_checkpoint = exact_tail.iter().all(|round| {
            round.follow_up_user_texts.is_empty() && round.runtime_control_texts.is_empty()
        });
        let checkpoint_request = checkpoint_state
            .filter(|_| can_include_checkpoint)
            .map(|state| build_turn_local_checkpoint_request(state, checkpoint_request_id.clone()));
        let checkpoint_estimated_tokens = if let Some(checkpoint) = checkpoint_request.as_ref() {
            estimate_text_tokens(&checkpoint.prompt)
        } else {
            0
        };
        let preserved_follow_ups = preserved_follow_up_messages(&rounds[..tail_start]);
        let preserved_follow_up_tokens = rounds[..tail_start]
            .iter()
            .flat_map(|round| &round.follow_up_user_texts)
            .map(|text| estimate_text_tokens(text))
            .sum::<usize>();
        let recap_budget = effective_budget_estimated_tokens.saturating_sub(
            system_prompt_estimated_tokens
                .saturating_add(context_attachment_estimated_tokens)
                .saturating_add(runtime_reminder_estimated_tokens)
                .saturating_add(current_time_estimated_tokens)
                .saturating_add(preserved_follow_up_tokens)
                .saturating_add(exact_tail_tokens)
                .saturating_add(checkpoint_estimated_tokens),
        );
        let recap = build_compacted_round_recap(&rounds[..tail_start], recap_budget);
        if !recap.trim().is_empty() {
            conversation.push(ConversationMessage::UserText(recap));
        }
        conversation.extend(preserved_follow_ups);
        conversation.extend(projected_exact_tail);
        if let Some(checkpoint) = checkpoint_request.as_ref() {
            conversation.push(ConversationMessage::UserText(checkpoint.prompt.clone()));
        }

        push_inference_time_message(&mut conversation, current_time);

        let projected_estimated_tokens = estimate_projection_tokens(prompt_frame, &conversation);
        let strict_fallback_applied = tail_start > preferred_tail_start;
        let projection = TurnLocalProjection {
            conversation,
            compaction: Some(TurnLocalCompactionStats {
                trigger_reason: "estimated_tokens_exceeded_trigger",
                compacted_rounds: tail_start,
                exact_tail_rounds: rounds.len().saturating_sub(tail_start),
                degraded_rounds: 0,
                pre_compaction_estimated_tokens: exact_estimated_tokens,
                projected_estimated_tokens,
                prompt_budget_estimated_tokens: request_prompt_budget,
                compaction_trigger_estimated_tokens: compaction_trigger_budget,
                keep_recent_estimated_tokens: keep_recent_budget,
                tool_output_budget_estimated_tokens: tool_output_budget,
                effective_budget_estimated_tokens,
                tool_overhead_estimated_tokens,
                compacted_tool_results: tool_stats.compacted_tool_results,
                preserved_artifact_refs: tool_stats.preserved_artifact_refs,
                trigger_budget_fallback_applied,
                strict_fallback_applied,
                checkpoint_request_id: checkpoint_request
                    .as_ref()
                    .and_then(|checkpoint| checkpoint.request_id.clone()),
                checkpoint_mode: checkpoint_request
                    .as_ref()
                    .map(|checkpoint| checkpoint.mode),
                checkpoint_anchor_generation: checkpoint_request
                    .as_ref()
                    .map(|checkpoint| checkpoint.anchor_generation),
                checkpoint_base_round: checkpoint_request
                    .as_ref()
                    .and_then(|checkpoint| checkpoint.base_round),
                previous_checkpoint_round: checkpoint_request
                    .as_ref()
                    .and_then(|checkpoint| checkpoint.previous_checkpoint_round),
                anchor_changed_since_checkpoint: checkpoint_request
                    .as_ref()
                    .is_some_and(|checkpoint| checkpoint.anchor_changed_since_checkpoint),
                last_round_degraded: false,
            }),
        };
        if projected_estimated_tokens <= effective_budget_estimated_tokens {
            return TurnLocalProjectionOutcome::Projection(projection);
        }
        if !constraints.is_empty()
            && projected_estimated_tokens <= hard_effective_budget_estimated_tokens
        {
            best_constrained_tail = Some(projection);
        }
    }

    if let Some(projection) = best_constrained_tail {
        return TurnLocalProjectionOutcome::Projection(projection);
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

    TurnLocalProjectionOutcome::Projection(TurnLocalProjection {
        conversation: minimum_viable_conversation,
        compaction: Some(TurnLocalCompactionStats {
            trigger_reason: "estimated_tokens_exceeded_trigger",
            compacted_rounds: minimum_tail_start,
            exact_tail_rounds: rounds.len().saturating_sub(minimum_tail_start),
            degraded_rounds: 0,
            pre_compaction_estimated_tokens: exact_estimated_tokens,
            projected_estimated_tokens: minimum_projection_estimated_tokens,
            prompt_budget_estimated_tokens: request_prompt_budget,
            compaction_trigger_estimated_tokens: compaction_trigger_budget,
            keep_recent_estimated_tokens: keep_recent_budget,
            tool_output_budget_estimated_tokens: tool_output_budget,
            effective_budget_estimated_tokens,
            tool_overhead_estimated_tokens,
            compacted_tool_results: 0,
            preserved_artifact_refs: 0,
            trigger_budget_fallback_applied,
            strict_fallback_applied: minimum_tail_start > preferred_tail_start,
            checkpoint_request_id: None,
            checkpoint_mode: None,
            checkpoint_anchor_generation: None,
            checkpoint_base_round: None,
            previous_checkpoint_round: None,
            anchor_changed_since_checkpoint: false,
            last_round_degraded: false,
        }),
    })
}

#[cfg(test)]
mod tests;
