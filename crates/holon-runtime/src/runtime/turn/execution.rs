//! Turn execution: the agent loop that drives provider rounds, tool calls,
//! checkpointing, context projection, and completion.

use super::input_budget::{
    effective_projection_budgets, fingerprint, observed_input, request_budget_diagnostics,
    template_fingerprint, InputBudgetSample, PreSendBudgetDecision, PreSendInputBudgetEvaluation,
};
use std::{
    collections::HashSet,
    sync::{atomic::AtomicUsize, Arc},
    time::Instant,
};

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::config::ModelRouteRef;
use crate::prompt::{time::RuntimeTime, EffectivePrompt};
use crate::provider::{
    provider_attempt_timeline, provider_error_is_context_length_exceeded,
    provider_error_is_http_context_length_exceeded, AgentProvider, ModelBlock,
    ProviderAttemptOutcome, ProviderAttemptTimeline, ProviderFallbackDisposition,
    ProviderQuotaIdentity, ProviderTransportDiagnostics, ProviderTurnRequest, ProviderTurnResponse,
    ToolResultBlock, PROVIDER_RECOVERY_BASE_BACKOFF_MS, PROVIDER_RECOVERY_MAX_BACKOFF_MS,
    PROVIDER_RECOVERY_MAX_FALLBACKS,
};
use crate::runtime::provider_turn::{
    build_continuation_request, build_initial_provider_turn_request, build_provider_prompt_frame,
};
use crate::runtime_db::queue_source::{PendingSourceRead, PreparedQueueClaimSource};
use crate::runtime_event::RuntimeEventKind;
use crate::storage::to_json_value;
use crate::tool::{ToolCall, ToolError, ToolSpec};
use crate::types::{
    AdmissionContext, AssistantRoundPurpose, AuditEvent, AuthorityClass, Citation, MessageBody,
    MessageDeliverySurface, MessageEnvelope, MessageKind, MessageOrigin, Priority,
    ProviderDispatchReason, ProviderRequestFinishedEvent, ProviderRequestOutcome,
    ProviderRequestStartedEvent, ProviderSwitchEvent, ProviderSwitchReason, QueueEntryRecord,
    QueueEntryStatus, TokenUsage, ToolExecutionAuditEvent, ToolExecutionRecord,
    ToolExecutionStatus, TranscriptEntry, TranscriptEntryKind, TurnNoBriefReason, TurnTerminalKind,
    TurnTerminalRecord, WorkItemExecutionBinding, PUBLIC_PROVIDER_FAILURE_KINDS,
};
#[cfg(test)]
use crate::types::{BriefKind, BriefRecord};
use holon_domain::conversation::{ModelRequestEvidence, ModelRequestStatus, ModelSwitchEvidence};

use super::completion::{
    command_batch_preview_field, command_cost_field, command_display_field, command_preview_field,
    completion_report_texts_by_tool_id, envelope_completes_work_item,
    exec_command_disposition_field, exec_command_exit_status_field, exec_command_task_handle_field,
    rejects_truncated_mutation_tool_call, result_work_item_id, truncated_mutation_recovery_hint,
};
use super::context_management::{context_management_diagnostic, projection_diagnostic};
use super::provider_attempt::{normalize_provider_attempt_timing, provider_attempt_model_state};
use super::truncate_preview;
use super::{
    render_operator_interjection_text, AgentLoopOutcome, LoopControlOptions,
    ProviderRecoveryDirective, TurnModelSelection, TurnRoundRecord, MAX_OUTPUT_RECOVERY_ATTEMPTS,
    ROUND_TEXT_PREVIEW_LIMIT,
};
use crate::runtime::{
    combine_text_history, is_max_output_stop_reason, message_dispatch::message_text, scheduler,
    CurrentRunAborted, RuntimeHandle, WaitForWakeKind,
};
use holon_context::turn_local_projection::{
    append_follow_up_user_texts, append_inference_time, build_round_estimated_tokens,
    build_round_estimated_tokens_with_controls, build_turn_budget_warning,
    build_turn_local_projection_with_hysteresis, estimate_round_post_response_tokens,
    estimate_round_tokens, estimate_tool_specs_tokens, recovery_tool_output_budget_ladder,
    ActiveCompactionCut, ProjectionInputEstimate, TurnLocalCompactionConstraints,
    TurnLocalCompactionStats, TurnLocalProjectionOptions, TurnLocalProjectionOutcome,
};

fn visible_assistant_text_blocks(text_blocks: &[String]) -> Vec<String> {
    text_blocks
        .iter()
        .filter(|text| !text.is_empty())
        .cloned()
        .collect()
}

fn is_empty_length_truncation(
    round_purpose: AssistantRoundPurpose,
    stop_reason: Option<&str>,
    has_visible_text: bool,
    has_tool_calls: bool,
) -> bool {
    round_purpose == AssistantRoundPurpose::AgentResponse
        && stop_reason == Some("length")
        && !has_visible_text
        && !has_tool_calls
}

fn aggregate_continuation_segment(
    truncated_text_history: &[String],
    truncated_citation_history: &[Citation],
    visible_text_blocks: &[String],
    citation_blocks: &[Citation],
) -> (String, Vec<Citation>) {
    let visible_text_history = visible_assistant_text_blocks(truncated_text_history);
    let text = combine_text_history(&visible_text_history, visible_text_blocks)
        .into_iter()
        .map(|segment| segment.trim().to_string())
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut citations = truncated_citation_history.to_vec();
    extend_unique_citations(&mut citations, citation_blocks.iter().cloned());
    (text, citations)
}

fn clear_report_continuation_history(
    truncated_text_history: &mut Vec<String>,
    truncated_citation_history: &mut Vec<Citation>,
) {
    truncated_text_history.clear();
    truncated_citation_history.clear();
}

fn live_input_budget(
    prompt: &EffectivePrompt,
    rounds: &[TurnRoundRecord],
    tools: &[ToolSpec],
    context_config: &crate::context::ContextConfig,
    tool_output_budget: usize,
    constraints: &TurnLocalCompactionConstraints,
    active_cut: &ActiveCompactionCut,
) -> crate::runtime::input_consumption::projection::InputBudget {
    // Base remaining live-input headroom on the latest projected request rather
    // than summing uncompacted completed_rounds, so compacted long turns still
    // admit P2 live inputs into the real remaining window.
    let frame = build_provider_prompt_frame(prompt);
    let tool_overhead = estimate_tool_specs_tokens(tools);
    let mut probe_cut = active_cut.clone();
    let projected_baseline = match build_turn_local_projection_with_hysteresis(
        &frame,
        rounds,
        tools,
        TurnLocalProjectionOptions {
            request_prompt_budget: context_config.prompt_budget_estimated_tokens,
            compaction_trigger_budget: context_config.compaction_trigger_estimated_tokens,
            keep_recent_budget: context_config.compaction_keep_recent_estimated_tokens,
            tool_output_budget,
            output_headroom_input_ceiling: None,
            calibrated_positive_delta_tokens: 0,
            active_tail_tool_output_trigger: None,
            remote_window_effective_tokens: None,
        },
        None,
        None,
        constraints,
        &mut probe_cut,
        |estimate, _| estimate.original_tokens,
    ) {
        TurnLocalProjectionOutcome::Projection(projection) => {
            ProjectionInputEstimate::new(&frame, &projection.conversation, tools).original_tokens
        }
        TurnLocalProjectionOutcome::BaselineOverBudget(diagnostics) => diagnostics
            .minimum_projection_estimated_tokens
            .saturating_add(tool_overhead),
    };
    let baseline = projected_baseline.saturating_add(1024);
    crate::runtime::input_consumption::projection::InputBudget {
        tokens: context_config
            .prompt_budget_estimated_tokens
            .saturating_sub(baseline),
        bytes: crate::runtime::input_consumption::INPUT_BATCH_BYTES,
    }
}

fn compaction_stats_to_json(compaction: &TurnLocalCompactionStats) -> serde_json::Value {
    serde_json::json!({
        "trigger_reason": compaction.trigger_reason,
        "compaction_epoch": compaction.compaction_epoch,
        "cut_advanced": compaction.cut_advanced,
        "prompt_budget_estimated_tokens": compaction.prompt_budget_estimated_tokens,
        "compaction_trigger_estimated_tokens": compaction.compaction_trigger_estimated_tokens,
        "target_budget_estimated_tokens": compaction.target_budget_estimated_tokens,
        "compaction_keep_recent_estimated_tokens": compaction.keep_recent_estimated_tokens,
        "tool_output_truncation_estimated_tokens": compaction.tool_output_budget_estimated_tokens,
        "active_tail_tool_output_estimated_tokens": compaction.active_tail_tool_output_estimated_tokens,
        "active_tail_tool_output_trigger_estimated_tokens": compaction.active_tail_tool_output_trigger_estimated_tokens,
        "pre_compaction_estimated_tokens": compaction.pre_compaction_estimated_tokens,
        "compacted_rounds": compaction.compacted_rounds,
        "exact_tail_rounds": compaction.exact_tail_rounds,
        "degraded_rounds": compaction.degraded_rounds,
        "projected_estimated_tokens": compaction.projected_estimated_tokens,
        "effective_budget_estimated_tokens": compaction.effective_budget_estimated_tokens,
        "tool_overhead_estimated_tokens": compaction.tool_overhead_estimated_tokens,
        "compacted_tool_results": compaction.compacted_tool_results,
        "preserved_artifact_refs": compaction.preserved_artifact_refs,
        "trigger_budget_fallback_applied": compaction.trigger_budget_fallback_applied,
        "strict_fallback_applied": compaction.strict_fallback_applied,
        "last_round_degraded": compaction.last_round_degraded,
    })
}

fn remote_compaction_failed_in_response(response: &ProviderTurnResponse) -> bool {
    response
        .request_diagnostics
        .as_ref()
        .and_then(|diagnostics| diagnostics.openai_remote_compaction.as_ref())
        .is_some_and(|compaction| compaction.status != "compacted")
}

fn post_response_remote_compaction_effective_tokens(
    response: &ProviderTurnResponse,
) -> Option<usize> {
    let diagnostics = response.request_diagnostics.as_ref()?;
    let compaction = diagnostics.openai_remote_compaction.as_ref()?;
    if compaction.status != "compacted" {
        return None;
    }
    // Pre-send compaction sets `request_lowering_mode = "provider_window_compacted"`
    // and updates `window.latest_input_tokens` from the actual `/responses` reply.
    // Post-response compaction runs after `/responses`, leaving `latest_input_tokens == 0`
    // and reporting the compacted provider window size in `remote_window_effective_tokens`.
    if diagnostics.request_lowering_mode == "provider_window_compacted" {
        return None;
    }
    compaction
        .remote_window_effective_tokens
        .and_then(|tokens| usize::try_from(tokens).ok())
}

fn remote_window_effective_tokens_for_next_round(
    remote_state: holon_provider::provider::RemoteCompactionWindowState,
    completed_rounds: &[TurnRoundRecord],
    post_response_remote_compaction_tokens: Option<usize>,
) -> Option<usize> {
    if let Some(post_compact_tokens) = post_response_remote_compaction_tokens {
        let delta = completed_rounds
            .last()
            .map(estimate_round_post_response_tokens)
            .unwrap_or_default();
        return Some(post_compact_tokens.saturating_add(delta));
    }
    let base = remote_state
        .effective_input_tokens
        .and_then(|tokens| usize::try_from(tokens).ok())?;
    let delta = completed_rounds
        .last()
        .map(estimate_round_tokens)
        .unwrap_or_default();
    Some(base.saturating_add(delta))
}

enum OperatorInterjectionPlan {
    Admit,
    RetainSource,
}

#[derive(Clone)]
struct PendingCompletionReport {
    request_id: String,
    work_item_id: String,
    expected_work_revision: u64,
    execution_binding: WorkItemExecutionBinding,
    effective_work_item_id: Option<String>,
    request_turn_index: u64,
    request_round: usize,
    request_assistant_round_id: String,
    request_tool_call_id: String,
    tool_execution: ToolExecutionRecord,
    warnings: Vec<Value>,
    corrective_retry_attempted: bool,
}

struct PendingWaitReport {
    input: Value,
    request_tool_call_id: String,
    tool_execution: ToolExecutionRecord,
    corrective_retry_attempted: bool,
}

type ProviderRoundSuccess = (
    ProviderTurnResponse,
    Option<ProviderAttemptTimeline>,
    Map<String, Value>,
    u64,
    DateTime<Utc>,
    DateTime<Utc>,
    u64,
    Option<Value>,
);

enum ProviderRoundResult {
    Completed(ProviderRoundSuccess),
    Terminal(AgentLoopOutcome),
}

enum ProviderRoundDispatch {
    Completed(Result<(ProviderTurnResponse, Option<ProviderAttemptTimeline>)>),
    Reselect(ModelRouteRef, Option<ProviderAttemptTimeline>),
    Interjected(Option<ProviderAttemptTimeline>),
}

enum ProviderRequestBuild<T> {
    Ready(T),
    Terminal(AgentLoopOutcome),
}

// Keep request-build owners alive through dispatch/recovery. Field order
// matches the original reverse local-declaration drop order.
struct ProviderContinuationRequestResources {
    projection_compaction: Option<TurnLocalCompactionStats>,
    candidate_cut: ActiveCompactionCut,
    request_compaction_epoch: u64,
    last_round_degraded: bool,
    tools: Vec<ToolSpec>,
    runtime_reminder: Option<String>,
    _turn_budget: Option<crate::types::TurnBudget>,
    context_config: crate::context::ContextConfig,
    effective_compaction_trigger: usize,
    remote_compaction_active: bool,
}

#[inline(never)]
fn boxed_provider_round<F: std::future::Future>(
    build: impl FnOnce() -> F,
) -> std::pin::Pin<Box<F>> {
    // Construct the large round outside the turn's poll frame.
    Box::pin(build())
}

struct CoolingInputBoundary<'a> {
    agent_id: &'a str,
    round: usize,
    prompt: &'a EffectivePrompt,
    rounds: &'a mut [TurnRoundRecord],
    tools: &'a [ToolSpec],
    tool_output_budget: usize,
}

/// Last typed failure kind in a provider attempt timeline. Used only for the
/// whitelisted `failure_kind`/`reason_category` fields; never for matching or
/// recovery decisions.
fn provider_timeline_failure_kind(timeline: &ProviderAttemptTimeline) -> Option<&str> {
    timeline
        .attempts
        .iter()
        .rev()
        .find(|attempt| attempt.outcome != ProviderAttemptOutcome::Succeeded)
        .and_then(|attempt| attempt.failure_kind.as_deref())
}

/// Provider part of a `provider@endpoint/model` route. Falls back to the raw
/// route when the value is not a parseable route.
fn provider_name_of_model_ref(model_ref: &str) -> String {
    let route = model_ref
        .split_once('/')
        .map(|(route, _)| route)
        .unwrap_or(model_ref);
    route
        .split_once('@')
        .map(|(provider, _)| provider)
        .unwrap_or(route)
        .to_string()
}

/// Derives the model switch a completed dispatch actually performed: the
/// winning/active route differs from the route the runtime dispatched to.
fn provider_switch_from_fallback(
    dispatched_model_ref: &str,
    timeline: &ProviderAttemptTimeline,
) -> Option<(String, String, ProviderSwitchReason)> {
    // A switch fact means the runtime moved off the dispatched route after it
    // failed. A provider may report a model ref that differs from the
    // configured effective route without any fallback; that is not a switch.
    let fell_back = timeline
        .attempts
        .iter()
        .any(|attempt| attempt.advanced_to_fallback);
    if !fell_back {
        return None;
    }
    let to_model_ref = timeline
        .winning_model_ref
        .as_deref()
        .or(timeline.active_model_ref.as_deref())?;
    if to_model_ref == dispatched_model_ref {
        return None;
    }
    let to_provider = timeline
        .attempts
        .iter()
        .find(|attempt| attempt.model_ref == to_model_ref)
        .map(|attempt| attempt.provider.clone())
        .unwrap_or_else(|| provider_name_of_model_ref(to_model_ref));
    let reason = ProviderSwitchReason::from_failure_kind(
        timeline
            .attempts
            .iter()
            .find(|attempt| attempt.advanced_to_fallback)
            .and_then(|attempt| attempt.failure_kind.as_deref()),
    );
    Some((to_provider, to_model_ref.to_string(), reason))
}

/// `provider_switch` fact derived from one dispatch result. Only a completed
/// dispatch can carry an implicit fallback; a reselection publishes its own
/// switch fact and an interjection abandoned the dispatch.
fn fallback_switch(
    dispatch: &ProviderRoundDispatch,
    dispatched_model_ref: &str,
    timeline: Option<&ProviderAttemptTimeline>,
) -> Option<(String, String, ProviderSwitchReason)> {
    match dispatch {
        ProviderRoundDispatch::Completed(_) => timeline
            .and_then(|timeline| provider_switch_from_fallback(dispatched_model_ref, timeline)),
        ProviderRoundDispatch::Reselect(..) | ProviderRoundDispatch::Interjected(_) => None,
    }
}

fn tool_capability_projection_fingerprint(tools: &[ToolSpec]) -> String {
    let encoded = serde_json::to_vec(tools).unwrap_or_default();
    format!("sha256:{:x}", Sha256::digest(encoded))
}

/// A continuation round may replan an unsent cooling candidate onto an
/// independent one. A first-round rejection keeps the durable park/resume
/// contract, which already preserves the source, deadline and budget.
fn continuation_supports_candidate_reselection(rounds: &[TurnRoundRecord]) -> bool {
    !rounds.is_empty()
        && rounds.iter().all(|round| {
            round.assistant_blocks.iter().all(|block| {
                matches!(
                    block,
                    ModelBlock::Text { .. }
                        | ModelBlock::Citations { .. }
                        | ModelBlock::ToolUse {
                            kind: crate::provider::ModelToolCallKind::Function,
                            provider_data: None,
                            ..
                        }
                )
            })
        })
}

fn report_tool_allowed(name: &str) -> bool {
    // Keep the pending terminal intent unique, not a separate capability mode.
    // All other tools retain the execution's ordinary exposure and permissions.
    !matches!(
        name,
        crate::tool::names::COMPLETE_WORK_ITEM
            | crate::tool::names::WAIT_FOR
            | crate::tool::names::PICK_WORK_ITEM
            | crate::tool::names::SLEEP
    )
}

fn merge_reselected_provider_attempts(
    previous: Option<&ProviderAttemptTimeline>,
    result: Result<(ProviderTurnResponse, Option<ProviderAttemptTimeline>)>,
) -> Result<(ProviderTurnResponse, Option<ProviderAttemptTimeline>)> {
    let Some(previous) = previous else {
        return result;
    };
    let merge = |timeline: Option<ProviderAttemptTimeline>| {
        let Some(mut timeline) = timeline else {
            return previous.clone();
        };
        let mut attempts = previous.attempts.clone();
        attempts.append(&mut timeline.attempts);
        timeline.attempts = attempts;
        timeline.requested_model_ref = previous.requested_model_ref.clone();
        timeline.aggregated_token_usage =
            crate::provider::aggregate_attempt_token_usage(&timeline.attempts);
        timeline
    };
    match result {
        Ok((response, timeline)) => Ok((response, Some(merge(timeline)))),
        Err(error) if error.downcast_ref::<CurrentRunAborted>().is_some() => Err(error),
        Err(error) => {
            let timeline = merge(provider_attempt_timeline(&error).cloned());
            Err(crate::provider::provider_turn_error(
                error.to_string(),
                timeline,
                error,
            ))
        }
    }
}

/// Attach carried attempts to an error that ends the loop before the merge
/// point, so the attempt ledger still records earlier-round attempts.
fn attach_carried_provider_attempts(
    previous: Option<&ProviderAttemptTimeline>,
    error: anyhow::Error,
) -> anyhow::Error {
    match merge_reselected_provider_attempts(
        previous,
        Err::<(ProviderTurnResponse, Option<ProviderAttemptTimeline>), _>(error),
    ) {
        Err(error) => error,
        Ok(_) => unreachable!("an error input cannot merge into a successful result"),
    }
}

fn corrective_replay_blocks(blocks: &[ModelBlock]) -> Vec<ModelBlock> {
    blocks
        .iter()
        .filter(|block| !matches!(block, ModelBlock::ToolUse { .. }))
        .cloned()
        .collect()
}

impl TurnModelSelection {
    pub(crate) fn message_has_provider_recovery_provenance(message: &MessageEnvelope) -> bool {
        holon_domain::message_has_provider_recovery_provenance(message)
    }

    pub(crate) fn message_has_valid_provider_recovery(message: &MessageEnvelope) -> bool {
        Self::from_message(message).is_ok_and(|selection| selection.recovery.is_some())
    }

    pub(crate) fn from_message(message: &MessageEnvelope) -> Result<Self> {
        let trusted_recovery = Self::message_has_provider_recovery_provenance(message);
        if !trusted_recovery {
            return Ok(Self::default());
        }
        let directive = message
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get("provider_recovery"))
            .ok_or_else(|| {
                anyhow::anyhow!("model lineage recovery message is missing its directive")
            })
            .and_then(|value| {
                serde_json::from_value::<ProviderRecoveryDirective>(value.clone())
                    .map_err(anyhow::Error::from)
            })?;
        Ok(Self {
            recovery: Some(directive),
            admitted_model: None,
        })
    }
}

fn provider_error_is_safe_for_context_recovery(error: &anyhow::Error) -> bool {
    let Some(timeline) = provider_attempt_timeline(error) else {
        return false;
    };
    // Count dispatched attempts, not fallback candidates merely marked pending.
    // An earlier attempt may already have produced side effects.
    timeline.attempts.len() == 1
        && timeline.attempts.iter().all(|attempt| {
            let response_stream_not_started = match (
                attempt
                    .transport_diagnostics
                    .as_ref()
                    .and_then(|diagnostics| diagnostics.response_stream_started),
                attempt
                    .transport_timeline
                    .as_ref()
                    .map(|timeline| timeline.streaming),
            ) {
                (Some(true), _) | (_, Some(true)) => false,
                (Some(false), _) | (None, Some(false)) => true,
                (None, None) => false,
            };
            attempt.provider_message_id.is_none()
                && attempt.outcome == crate::provider::ProviderAttemptOutcome::FailFastAborted
                && attempt
                    .token_usage
                    .as_ref()
                    .is_none_or(|usage| usage.output_tokens == 0)
                && attempt.normalized_token_usage.as_ref().is_none_or(|usage| {
                    usage.output_tokens == 0 && usage.reasoning_tokens.unwrap_or(0) == 0
                })
                && response_stream_not_started
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContextLengthRecoveryState {
    Unused,
    InFlight,
    SucceededEarlierRound { recovered_round: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ContextLengthExceededPhase {
    NotRetried,
    RecoveryRetryFailed,
    PostRecoveryOverflow,
}

impl ContextLengthExceededPhase {
    fn as_str(self) -> &'static str {
        match self {
            Self::NotRetried => "not_retried",
            Self::RecoveryRetryFailed => "recovery_retry_failed",
            Self::PostRecoveryOverflow => "post_recovery_overflow",
        }
    }
}

fn context_length_exceeded_disposition(
    error: &anyhow::Error,
    is_recovery_retry_dispatch: bool,
    recovery_state: ContextLengthRecoveryState,
) -> (ContextLengthExceededPhase, &'static str) {
    if is_recovery_retry_dispatch || matches!(recovery_state, ContextLengthRecoveryState::InFlight)
    {
        return (
            ContextLengthExceededPhase::RecoveryRetryFailed,
            "the single recovery request was also rejected",
        );
    }
    if matches!(
        recovery_state,
        ContextLengthRecoveryState::SucceededEarlierRound { .. }
    ) {
        return (
            ContextLengthExceededPhase::PostRecoveryOverflow,
            "context overflow recurred after the turn's single recovery had already succeeded",
        );
    }
    let stream_started = holon_provider::provider::provider_transport_diagnostics(error)
        .and_then(|diagnostics| diagnostics.response_stream_started)
        == Some(true);
    let reason = if stream_started {
        "the response stream had already started and cannot be safely replayed"
    } else if !provider_error_is_http_context_length_exceeded(error)
        || !provider_error_is_safe_for_context_recovery(error)
    {
        "the failed request could not be verified to have produced no output or side effects"
    } else {
        "no smaller request could be prepared"
    };
    (ContextLengthExceededPhase::NotRetried, reason)
}

struct PendingContextRetry {
    request: ProviderTurnRequest,
    preview: holon_provider::provider::ContextRetryPreview,
    projection_compaction: Option<TurnLocalCompactionStats>,
    committed_constraints: TurnLocalCompactionConstraints,
    committed_cut: ActiveCompactionCut,
    rejection: anyhow::Error,
    path: ContextRetryPath,
}

enum ContextRetryPath {
    TurnLocal {
        compacted_rounds: usize,
        tool_output_budget_cap: Option<usize>,
    },
    RecentTurns {
        previous: usize,
        next: usize,
    },
}

impl ContextRetryPath {
    fn as_str(&self) -> &'static str {
        match self {
            Self::TurnLocal { .. } => "turn_local",
            Self::RecentTurns { .. } => "recent_turns",
        }
    }
}

fn recent_turns_recovery_budget_schedule(initial_budget: usize) -> Vec<usize> {
    if initial_budget == 0 {
        return Vec::new();
    }
    let first = initial_budget
        .saturating_sub((initial_budget / 4).max(CONTEXT_LENGTH_RECOVERY_MIN_REDUCTION_TOKENS));
    let mut targets = Vec::with_capacity(4);
    for candidate in [first, initial_budget / 2, initial_budget / 4, 0] {
        if candidate < initial_budget && !targets.contains(&candidate) {
            targets.push(candidate);
        }
    }
    targets
}

fn verify_context_retry_preview(
    provider: &dyn crate::provider::AgentProvider,
    previous_request: &ProviderTurnRequest,
    previous_wire_input_tokens: Option<usize>,
    candidate: &ProviderTurnRequest,
) -> Option<holon_provider::provider::ContextRetryPreview> {
    let preview = provider.preview_context_retry(previous_request, candidate);
    let accepted = preview.filter(|preview| {
        previous_wire_input_tokens == Some(preview.previous_input_tokens)
            && preview.fits
            && preview.smaller
    });
    if accepted.is_none() {
        tracing::debug!(
            rejected_wire_input_tokens = previous_wire_input_tokens,
            preview_previous_input_tokens = preview.map(|value| value.previous_input_tokens),
            preview_candidate_input_tokens = preview.map(|value| value.candidate_input_tokens),
            preview_fits = preview.map(|value| value.fits),
            preview_smaller = preview.map(|value| value.smaller),
            "context recovery candidate did not verify a smaller fitting request"
        );
    }
    accepted
}

#[allow(clippy::too_many_arguments)]
fn prepare_initial_context_recovery_candidate(
    provider: &dyn crate::provider::AgentProvider,
    effective_prompt: &EffectivePrompt,
    available_tools: &[ToolSpec],
    native_web_search: Option<&holon_provider::provider::ProviderNativeWebSearchRequest>,
    provider_session_id: &crate::provider::ProviderSessionId,
    inference_time: &str,
    previous_request: &ProviderTurnRequest,
    previous_wire_input_tokens: Option<usize>,
    rejection: anyhow::Error,
) -> std::result::Result<(EffectivePrompt, PendingContextRetry), (anyhow::Error, &'static str)> {
    let Some(initial_budget) = effective_prompt.recent_turns_initial_budget() else {
        return Err((rejection, "no smaller request could be prepared"));
    };
    let mut saw_candidate = false;
    for next_budget in recent_turns_recovery_budget_schedule(initial_budget) {
        let Some(reprojected) =
            effective_prompt.reproject_recent_turns(next_budget, available_tools)
        else {
            continue;
        };
        saw_candidate = true;
        let Ok(mut candidate_request) = build_initial_provider_turn_request(
            provider,
            &reprojected,
            available_tools.to_vec(),
            native_web_search.cloned(),
            Some(provider_session_id.clone()),
        ) else {
            break;
        };
        append_inference_time(&mut candidate_request.conversation, inference_time);
        if let Some(preview) = verify_context_retry_preview(
            provider,
            previous_request,
            previous_wire_input_tokens,
            &candidate_request,
        ) {
            return Ok((
                reprojected,
                PendingContextRetry {
                    request: candidate_request,
                    preview,
                    projection_compaction: None,
                    committed_constraints: TurnLocalCompactionConstraints::default(),
                    committed_cut: ActiveCompactionCut::default(),
                    rejection,
                    path: ContextRetryPath::RecentTurns {
                        previous: initial_budget,
                        next: next_budget,
                    },
                },
            ));
        }
    }
    let reason = if saw_candidate {
        "no smaller request could be verified to fit"
    } else {
        "no smaller request could be prepared"
    };
    Err((rejection, reason))
}

#[allow(clippy::too_many_arguments)]
fn prepare_continuation_context_recovery_candidate(
    agent_id: &str,
    provider: &dyn crate::provider::AgentProvider,
    effective_prompt: &EffectivePrompt,
    completed_rounds: &[TurnRoundRecord],
    request_tools: &[ToolSpec],
    native_web_search: Option<&holon_provider::provider::ProviderNativeWebSearchRequest>,
    provider_session_id: &crate::provider::ProviderSessionId,
    runtime_reminder: Option<&str>,
    inference_time: &str,
    context_config: &crate::context::ContextConfig,
    default_tool_output_budget: usize,
    current_constraints: &TurnLocalCompactionConstraints,
    current_cut: &ActiveCompactionCut,
    previous_request: &ProviderTurnRequest,
    previous_input_tokens: usize,
    previous_wire_input_tokens: Option<usize>,
    rejection: anyhow::Error,
) -> std::result::Result<(EffectivePrompt, PendingContextRetry), (anyhow::Error, &'static str)> {
    struct ProjectedContinuationRecoveryCandidate {
        request: ProviderTurnRequest,
        projection_compaction: Option<TurnLocalCompactionStats>,
        committed_constraints: TurnLocalCompactionConstraints,
        committed_cut: ActiveCompactionCut,
    }

    let project_candidate = |prompt: &EffectivePrompt,
                             candidate_constraints: &TurnLocalCompactionConstraints,
                             trigger_budget: usize,
                             keep_recent_budget: usize|
     -> Option<ProjectedContinuationRecoveryCandidate> {
        let prompt_frame = build_provider_prompt_frame(prompt);
        let mut candidate_cut = current_cut.clone();
        let outcome = build_turn_local_projection_with_hysteresis(
            &prompt_frame,
            completed_rounds,
            request_tools,
            TurnLocalProjectionOptions {
                request_prompt_budget: context_config.prompt_budget_estimated_tokens,
                compaction_trigger_budget: trigger_budget
                    .min(context_config.prompt_budget_estimated_tokens),
                keep_recent_budget,
                tool_output_budget: default_tool_output_budget,
                output_headroom_input_ceiling: None,
                calibrated_positive_delta_tokens: 0,
                active_tail_tool_output_trigger: Some(usize::MAX),
                remote_window_effective_tokens: None,
            },
            runtime_reminder,
            Some(inference_time),
            candidate_constraints,
            &mut candidate_cut,
            |estimate, _| estimate.original_tokens,
        );
        let TurnLocalProjectionOutcome::Projection(projection) = outcome else {
            return None;
        };
        let candidate_request = build_continuation_request(
            crate::provider::ContinuationScopeId::new(agent_id),
            Some(provider_session_id.clone()),
            prompt_frame,
            projection.conversation,
            request_tools.to_vec(),
            native_web_search.cloned(),
        );
        let mut committed = candidate_constraints.clone();
        if let Some(stats) = projection.compaction.as_ref() {
            if stats.compacted_rounds > 0 {
                committed.min_compacted_rounds =
                    committed.min_compacted_rounds.max(stats.compacted_rounds);
                let tail_cap = stats.exact_tail_rounds.max(1);
                committed.max_exact_tail_rounds = Some(
                    committed
                        .max_exact_tail_rounds
                        .map_or(tail_cap, |existing| existing.min(tail_cap)),
                );
            }
        }
        Some(ProjectedContinuationRecoveryCandidate {
            request: candidate_request,
            projection_compaction: projection.compaction,
            committed_constraints: committed,
            committed_cut: candidate_cut,
        })
    };

    let verify_candidate = |projected: ProjectedContinuationRecoveryCandidate| -> Option<(
        ProviderTurnRequest,
        holon_provider::provider::ContextRetryPreview,
        Option<TurnLocalCompactionStats>,
        TurnLocalCompactionConstraints,
        ActiveCompactionCut,
    )> {
        let preview = verify_context_retry_preview(
            provider,
            previous_request,
            previous_wire_input_tokens,
            &projected.request,
        )?;
        Some((
            projected.request,
            preview,
            projected.projection_compaction,
            projected.committed_constraints,
            projected.committed_cut,
        ))
    };

    let mut stage1_best: Option<(
        ProviderTurnRequest,
        holon_provider::provider::ContextRetryPreview,
        Option<TurnLocalCompactionStats>,
        TurnLocalCompactionConstraints,
        ActiveCompactionCut,
    )> = None;
    let mut saw_any_projection_attempt = false;

    // Stage 1: Multi-round recap compaction (fold older rounds, preserve tail).
    if completed_rounds.len() >= 2 {
        let retry_trigger = (previous_input_tokens.saturating_mul(3) / 4)
            .min(context_config.compaction_trigger_estimated_tokens);
        let retry_keep_recent =
            (retry_trigger / 2).min(context_config.compaction_keep_recent_estimated_tokens);
        let mut preferred_constraints = current_constraints.clone();
        preferred_constraints.min_compacted_rounds =
            preferred_constraints.min_compacted_rounds.max(1);
        let mut strict_constraints = current_constraints.clone();
        strict_constraints.min_compacted_rounds = strict_constraints
            .min_compacted_rounds
            .max(completed_rounds.len().saturating_sub(1));
        strict_constraints.max_exact_tail_rounds = Some(1);

        for (constraints, trigger, keep_recent) in [
            (preferred_constraints, retry_trigger, retry_keep_recent),
            (
                strict_constraints,
                context_config.compaction_trigger_estimated_tokens,
                context_config.compaction_keep_recent_estimated_tokens,
            ),
        ] {
            saw_any_projection_attempt = true;
            if let Some(candidate) =
                project_candidate(effective_prompt, &constraints, trigger, keep_recent)
                    .and_then(&verify_candidate)
            {
                let reduction_tokens = candidate
                    .1
                    .previous_input_tokens
                    .saturating_sub(candidate.1.candidate_input_tokens);
                let meaningful_reduction =
                    reduction_tokens.saturating_mul(100) >= candidate.1.previous_input_tokens * 15;
                if meaningful_reduction {
                    let compacted_rounds = candidate
                        .2
                        .as_ref()
                        .map_or(candidate.3.min_compacted_rounds, |s| s.compacted_rounds);
                    return Ok((
                        effective_prompt.clone(),
                        PendingContextRetry {
                            request: candidate.0,
                            preview: candidate.1,
                            projection_compaction: candidate.2,
                            committed_constraints: candidate.3,
                            committed_cut: candidate.4,
                            rejection,
                            path: ContextRetryPath::TurnLocal {
                                compacted_rounds,
                                tool_output_budget_cap: None,
                            },
                        },
                    ));
                }
                if stage1_best.as_ref().is_none_or(|best| {
                    candidate.1.candidate_input_tokens < best.1.candidate_input_tokens
                }) {
                    stage1_best = Some(candidate);
                }
            }
        }
    }

    // Stage 2: Bounded structured tool-result compaction on the tail round(s),
    // covering single-round overflow (rounds.len() == 1) and multi-round turns
    // with an oversized tail tool output without raw JSON truncation.
    let tail_start = if completed_rounds.len() >= 2 {
        completed_rounds.len().saturating_sub(1)
    } else {
        0
    };
    let tool_budget_ladder = recovery_tool_output_budget_ladder(
        completed_rounds,
        tail_start,
        default_tool_output_budget,
        current_constraints,
    );
    let mut baseline_stage2_constraints = current_constraints.clone();
    if tail_start > 0 {
        baseline_stage2_constraints.min_compacted_rounds = baseline_stage2_constraints
            .min_compacted_rounds
            .max(tail_start);
        baseline_stage2_constraints.max_exact_tail_rounds = Some(1);
    }
    let mut best_tool_constraints = baseline_stage2_constraints.clone();
    for tool_budget in tool_budget_ladder {
        saw_any_projection_attempt = true;
        let mut candidate_constraints = baseline_stage2_constraints.clone();
        for round in &completed_rounds[tail_start..] {
            candidate_constraints
                .round_tool_output_budgets
                .insert(round.round, tool_budget);
        }
        let Some(projected) = project_candidate(
            effective_prompt,
            &candidate_constraints,
            context_config.compaction_trigger_estimated_tokens,
            context_config.compaction_keep_recent_estimated_tokens,
        ) else {
            continue;
        };
        // Record the tightest structurally projectable step for Stage 3, even when preview alone does not fit.
        best_tool_constraints = candidate_constraints;
        if let Some(candidate) = verify_candidate(projected) {
            let compacted_rounds = candidate
                .2
                .as_ref()
                .map_or(candidate.3.min_compacted_rounds, |s| s.compacted_rounds);
            return Ok((
                effective_prompt.clone(),
                PendingContextRetry {
                    request: candidate.0,
                    preview: candidate.1,
                    projection_compaction: candidate.2,
                    committed_constraints: candidate.3,
                    committed_cut: candidate.4,
                    rejection,
                    path: ContextRetryPath::TurnLocal {
                        compacted_rounds,
                        tool_output_budget_cap: Some(tool_budget),
                    },
                },
            ));
        }
    }

    // If Stage 1 produced a valid smaller fitting candidate and Stage 2 could not
    // improve on it (e.g. tail has no compactable envelopes), accept Stage 1.
    if let Some(candidate) = stage1_best {
        let compacted_rounds = candidate
            .2
            .as_ref()
            .map_or(candidate.3.min_compacted_rounds, |s| s.compacted_rounds);
        return Ok((
            effective_prompt.clone(),
            PendingContextRetry {
                request: candidate.0,
                preview: candidate.1,
                projection_compaction: candidate.2,
                committed_constraints: candidate.3,
                committed_cut: candidate.4,
                rejection,
                path: ContextRetryPath::TurnLocal {
                    compacted_rounds,
                    tool_output_budget_cap: None,
                },
            },
        ));
    }

    // Stage 3: Bounded recent_turns history reprojection combined with the best
    // turn-local constraints.
    if let Some(initial_budget) = effective_prompt.recent_turns_initial_budget() {
        for next_budget in recent_turns_recovery_budget_schedule(initial_budget) {
            let Some(reprojected) =
                effective_prompt.reproject_recent_turns(next_budget, request_tools)
            else {
                continue;
            };
            saw_any_projection_attempt = true;
            if let Some(candidate) = project_candidate(
                &reprojected,
                &best_tool_constraints,
                context_config.compaction_trigger_estimated_tokens,
                context_config.compaction_keep_recent_estimated_tokens,
            )
            .and_then(&verify_candidate)
            {
                return Ok((
                    reprojected,
                    PendingContextRetry {
                        request: candidate.0,
                        preview: candidate.1,
                        projection_compaction: candidate.2,
                        committed_constraints: candidate.3,
                        committed_cut: candidate.4,
                        rejection,
                        path: ContextRetryPath::RecentTurns {
                            previous: initial_budget,
                            next: next_budget,
                        },
                    },
                ));
            }
        }
    }

    let reason = if saw_any_projection_attempt {
        "no smaller request could be verified to fit"
    } else {
        "no smaller request could be prepared"
    };
    Err((rejection, reason))
}

struct PreSendContinuationCompaction {
    effective_prompt: EffectivePrompt,
    request: ProviderTurnRequest,
    projection_compaction: Option<TurnLocalCompactionStats>,
    candidate_cut: ActiveCompactionCut,
    request_compaction_epoch: u64,
    last_round_degraded: bool,
    cut_advanced: bool,
    committed_constraints: TurnLocalCompactionConstraints,
    recent_turns_reprojected: Option<(usize, usize)>,
}

#[allow(clippy::too_many_arguments)]
fn prepare_pre_send_initial_reprojection(
    provider: &dyn crate::provider::AgentProvider,
    effective_prompt: &EffectivePrompt,
    available_tools: &[ToolSpec],
    native_web_search: Option<&holon_provider::provider::ProviderNativeWebSearchRequest>,
    provider_session_id: &crate::provider::ProviderSessionId,
    inference_time: &str,
    initial_projection: ProjectionInputEstimate,
    initial_evaluation: &PreSendInputBudgetEvaluation,
) -> Option<(EffectivePrompt, ProviderTurnRequest, usize, usize)> {
    let initial_budget = effective_prompt.recent_turns_initial_budget()?;
    if initial_budget == 0 {
        return None;
    }
    let anchor = holon_context::turn_local_projection::TurnInputCalibration::new(
        initial_projection,
        initial_evaluation.effective_input_tokens,
    );
    let mut budgets = Vec::with_capacity(5);
    let deficit_target = initial_budget.saturating_sub(
        initial_evaluation
            .output_headroom_deficit_tokens
            .saturating_add(RECENT_TURNS_RETRY_SAFETY_MARGIN_TOKENS),
    );
    if deficit_target < initial_budget {
        budgets.push(deficit_target);
    }
    for candidate in recent_turns_recovery_budget_schedule(initial_budget) {
        if !budgets.contains(&candidate) {
            budgets.push(candidate);
        }
    }

    let mut smallest_fallback: Option<(usize, EffectivePrompt, ProviderTurnRequest, usize)> = None;
    for next_budget in budgets {
        let Some(reprojected) =
            effective_prompt.reproject_recent_turns(next_budget, available_tools)
        else {
            continue;
        };
        let Ok(mut candidate_request) = build_initial_provider_turn_request(
            provider,
            &reprojected,
            available_tools.to_vec(),
            native_web_search.cloned(),
            Some(provider_session_id.clone()),
        ) else {
            continue;
        };
        append_inference_time(&mut candidate_request.conversation, inference_time);
        let candidate_projection = ProjectionInputEstimate::new(
            &candidate_request.prompt_frame,
            &candidate_request.conversation,
            &candidate_request.tools,
        );
        if candidate_projection.original_tokens >= initial_projection.original_tokens {
            continue;
        }
        let estimated = candidate_projection.estimate(Some(anchor)).0;
        let fits_ceiling = initial_evaluation
            .output_headroom_input_ceiling
            .is_none_or(|ceiling| estimated <= ceiling);
        if fits_ceiling {
            return Some((reprojected, candidate_request, initial_budget, next_budget));
        }
        if smallest_fallback
            .as_ref()
            .is_none_or(|(best, ..)| candidate_projection.original_tokens < *best)
        {
            smallest_fallback = Some((
                candidate_projection.original_tokens,
                reprojected,
                candidate_request,
                next_budget,
            ));
        }
    }

    smallest_fallback
        .map(|(_, prompt, request, next_budget)| (prompt, request, initial_budget, next_budget))
}

#[allow(clippy::too_many_arguments)]
fn prepare_pre_send_continuation_compaction(
    agent_id: &str,
    effective_prompt: &EffectivePrompt,
    completed_rounds: &[TurnRoundRecord],
    request_tools: &[ToolSpec],
    native_web_search: Option<&holon_provider::provider::ProviderNativeWebSearchRequest>,
    provider_session_id: &crate::provider::ProviderSessionId,
    runtime_reminder: Option<&str>,
    inference_time: &str,
    effective_prompt_budget: usize,
    effective_trigger_budget: usize,
    keep_recent_budget: usize,
    default_tool_output_budget: usize,
    current_constraints: &TurnLocalCompactionConstraints,
    current_cut: &ActiveCompactionCut,
    initial_projection: ProjectionInputEstimate,
    initial_evaluation: &PreSendInputBudgetEvaluation,
) -> Option<PreSendContinuationCompaction> {
    let calibrated_positive_delta_tokens = initial_evaluation.reliable_positive_delta_tokens();
    let calibrated_anchor = initial_evaluation.has_measured_calibration().then(|| {
        holon_context::turn_local_projection::TurnInputCalibration::new(
            initial_projection,
            initial_evaluation.effective_input_tokens,
        )
    });
    let evaluate_candidate = |prompt: &EffectivePrompt,
                              candidate_constraints: &TurnLocalCompactionConstraints,
                              trigger_budget: usize,
                              recent_turns_reprojected: Option<(usize, usize)>|
     -> Option<(usize, bool, PreSendContinuationCompaction)> {
        let prompt_frame = build_provider_prompt_frame(prompt);
        let mut candidate_cut = current_cut.clone();
        let outcome = build_turn_local_projection_with_hysteresis(
            &prompt_frame,
            completed_rounds,
            request_tools,
            TurnLocalProjectionOptions {
                request_prompt_budget: effective_prompt_budget,
                compaction_trigger_budget: trigger_budget.min(effective_prompt_budget),
                keep_recent_budget,
                tool_output_budget: default_tool_output_budget,
                output_headroom_input_ceiling: initial_evaluation.output_headroom_input_ceiling,
                calibrated_positive_delta_tokens,
                active_tail_tool_output_trigger: Some(usize::MAX),
                remote_window_effective_tokens: None,
            },
            runtime_reminder,
            Some(inference_time),
            candidate_constraints,
            &mut candidate_cut,
            |estimate, _| estimate.estimate(calibrated_anchor).0,
        );
        let TurnLocalProjectionOutcome::Projection(projection) = outcome else {
            return None;
        };
        let candidate_request = build_continuation_request(
            crate::provider::ContinuationScopeId::new(agent_id),
            Some(provider_session_id.clone()),
            prompt_frame,
            projection.conversation,
            request_tools.to_vec(),
            native_web_search.cloned(),
        );
        let candidate_projection = ProjectionInputEstimate::new(
            &candidate_request.prompt_frame,
            &candidate_request.conversation,
            &candidate_request.tools,
        );
        if candidate_projection.original_tokens >= initial_projection.original_tokens {
            return None;
        }
        let estimated = candidate_projection.estimate(calibrated_anchor).0;
        let fits_ceiling = initial_evaluation
            .output_headroom_input_ceiling
            .is_none_or(|ceiling| estimated <= ceiling);
        // Pre-send compaction (including Stage 2's temporary `strict_constraints`)
        // may cap the tail for this dispatch, but committed turn-scoped constraints
        // inherit `current_constraints.max_exact_tail_rounds` so pre-send compaction
        // neither latches `Some(1)` across future rounds nor clears an existing
        // reactive overflow tail cap.
        let committed = TurnLocalCompactionConstraints {
            min_compacted_rounds: current_constraints
                .min_compacted_rounds
                .max(projection.active_cut_round),
            max_exact_tail_rounds: current_constraints.max_exact_tail_rounds,
            round_tool_output_budgets: candidate_constraints.round_tool_output_budgets.clone(),
        };
        let request_compaction_epoch = projection.active_cut_epoch;
        let last_round_degraded = projection
            .compaction
            .as_ref()
            .is_some_and(|stats| stats.last_round_degraded);
        Some((
            candidate_projection.original_tokens,
            fits_ceiling,
            PreSendContinuationCompaction {
                effective_prompt: prompt.clone(),
                request: candidate_request,
                projection_compaction: projection.compaction,
                candidate_cut,
                request_compaction_epoch,
                last_round_degraded,
                cut_advanced: projection.cut_advanced,
                committed_constraints: committed,
                recent_turns_reprojected,
            },
        ))
    };

    let mut smallest_fallback: Option<(usize, PreSendContinuationCompaction)> = None;
    let mut record_fallback = |tokens: usize, candidate: PreSendContinuationCompaction| {
        if smallest_fallback
            .as_ref()
            .is_none_or(|(best, _)| tokens < *best)
        {
            smallest_fallback = Some((tokens, candidate));
        }
    };

    // Stage 1: Hysteresis round compaction anchored to the authoritative count.
    if let Some((tokens, fits, candidate)) = evaluate_candidate(
        effective_prompt,
        current_constraints,
        effective_trigger_budget,
        None,
    ) {
        if fits || !initial_evaluation.output_headroom_insufficient {
            return Some(candidate);
        }
        record_fallback(tokens, candidate);
    }
    if !initial_evaluation.output_headroom_insufficient {
        return None;
    }

    // Stage 2: Strict tail cap + bounded structured tool-result compaction.
    let tail_start = if completed_rounds.len() >= 2 {
        completed_rounds.len().saturating_sub(1)
    } else {
        0
    };
    let mut strict_constraints = current_constraints.clone();
    if tail_start > 0 {
        strict_constraints.min_compacted_rounds =
            strict_constraints.min_compacted_rounds.max(tail_start);
        strict_constraints.max_exact_tail_rounds = Some(1);
        if let Some((tokens, fits, candidate)) = evaluate_candidate(
            effective_prompt,
            &strict_constraints,
            effective_trigger_budget,
            None,
        ) {
            if fits {
                return Some(candidate);
            }
            record_fallback(tokens, candidate);
        }
    }

    let tool_budget_ladder = recovery_tool_output_budget_ladder(
        completed_rounds,
        tail_start,
        default_tool_output_budget,
        current_constraints,
    );
    let mut best_tool_constraints = strict_constraints.clone();
    for tool_budget in tool_budget_ladder {
        let mut candidate_constraints = strict_constraints.clone();
        for round in &completed_rounds[tail_start..] {
            candidate_constraints
                .round_tool_output_budgets
                .insert(round.round, tool_budget);
        }
        if let Some((tokens, fits, candidate)) = evaluate_candidate(
            effective_prompt,
            &candidate_constraints,
            effective_trigger_budget,
            None,
        ) {
            best_tool_constraints = candidate_constraints;
            if fits {
                return Some(candidate);
            }
            record_fallback(tokens, candidate);
        }
    }

    // Stage 3: Bounded recent_turns history reprojection combined with tightened
    // turn-local constraints.
    if let Some(initial_budget) = effective_prompt.recent_turns_initial_budget() {
        for next_budget in recent_turns_recovery_budget_schedule(initial_budget) {
            let Some(reprojected) =
                effective_prompt.reproject_recent_turns(next_budget, request_tools)
            else {
                continue;
            };
            if let Some((tokens, fits, candidate)) = evaluate_candidate(
                &reprojected,
                &best_tool_constraints,
                effective_trigger_budget,
                Some((initial_budget, next_budget)),
            ) {
                if fits {
                    return Some(candidate);
                }
                record_fallback(tokens, candidate);
            }
        }
    }

    smallest_fallback.map(|(_, candidate)| candidate)
}

impl RuntimeHandle {
    #[allow(clippy::too_many_arguments)]
    async fn persist_pre_send_budget_blocked_outcome(
        &self,
        agent_id: &str,
        round: usize,
        request_id: &str,
        evaluation: &PreSendInputBudgetEvaluation,
        initial_effective_input_tokens: Option<usize>,
        compaction_applied: bool,
        compaction_trigger_reason: Option<&str>,
        wire_budget: Option<holon_provider::provider::ContextRetryPreview>,
        duration_ms: u64,
        persist_terminal: bool,
    ) -> Result<AgentLoopOutcome> {
        let budget_diagnostics = request_budget_diagnostics(
            request_id,
            round,
            evaluation,
            PreSendBudgetDecision::BlockedInsufficientOutputHeadroom,
            initial_effective_input_tokens,
            compaction_applied,
            compaction_trigger_reason,
            None,
            wire_budget,
        );
        self.append_original_audit_event(AuditEvent::legacy(
            "turn_local_pre_send_budget_blocked",
            serde_json::json!({
                "agent_id": agent_id,
                "round": round,
                "request_id": request_id,
                "reason": "insufficient_output_headroom",
                "request_input_budget": budget_diagnostics,
            }),
        ))
        .await?;
        let final_text = format!(
            "Turn stopped before sending to the provider because remaining output headroom was insufficient even after compaction (effective_input_tokens={}, source={}, requested_output_tokens={}, context_window_tokens={}, available_output_tokens={}, deficit_tokens={}).",
            evaluation.effective_input_tokens,
            evaluation.effective_input_source,
            evaluation.requested_output_tokens,
            evaluation.context_window_tokens.unwrap_or_default(),
            evaluation.available_output_tokens.unwrap_or_default(),
            evaluation.output_headroom_deficit_tokens,
        );
        let terminal = self
            .persist_turn_terminal_record(
                TurnTerminalKind::BaselineOverBudget,
                Some(final_text.clone()),
                None,
                duration_ms,
                None,
                persist_terminal,
            )
            .await?;
        Ok(AgentLoopOutcome {
            final_text,
            final_citations: Vec::new(),
            final_text_source_assistant_round_id: None,
            turn_index: terminal.turn_index,
            terminal,
            should_sleep: false,
            sleep_duration_ms: None,
            allow_sleep_runnable_work_override: false,
            terminal_kind: TurnTerminalKind::BaselineOverBudget,
            prepared_work_item_completion: None,
            prepared_wait_for: None,
            provider_recovery_message: None,
            terminal_tool_executions: Vec::new(),
        })
    }

    async fn record_context_retry(
        &self,
        agent_id: &str,
        round: usize,
        recovery: &PendingContextRetry,
    ) -> Result<()> {
        let mut data = serde_json::json!({
                "agent_id": agent_id,
                "round": round,
                "attempt": 1,
                "path": recovery.path.as_str(),
                "previous_wire_input_tokens": recovery.preview.previous_input_tokens,
                "candidate_wire_input_tokens": recovery.preview.candidate_input_tokens,
                "provider_attempt_timeline": provider_attempt_timeline(&recovery.rejection),
        });
        match recovery.path {
            ContextRetryPath::TurnLocal {
                compacted_rounds,
                tool_output_budget_cap,
            } => {
                data["compacted_rounds"] = compacted_rounds.into();
                if let Some(cap) = tool_output_budget_cap {
                    data["tool_output_budget_cap"] = cap.into();
                }
            }
            ContextRetryPath::RecentTurns { previous, next } => {
                data["previous_recent_turns_budget"] = previous.into();
                data["next_recent_turns_budget"] = next.into();
            }
        }
        self.append_original_audit_event(AuditEvent::legacy("turn_context_length_recovery", data))
            .await
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub(super) fn maybe_handle_context_length_exceeded<'a>(
        &'a self,
        agent_id: &'a str,
        round: usize,
        error: &'a anyhow::Error,
        duration_ms: u64,
        persist_terminal: bool,
        completed_rounds: &'a [TurnRoundRecord],
        phase: ContextLengthExceededPhase,
        reason: &'a str,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<Option<AgentLoopOutcome>>> + Send + 'a>,
    > {
        Box::pin(async move {
            if !provider_error_is_context_length_exceeded(error) {
                return Ok(None);
            }

            self.append_original_audit_event(AuditEvent::legacy(
                "turn_context_length_exceeded",
                serde_json::json!({
                    "agent_id": agent_id,
                    "round": round,
                    "recovery_phase": phase.as_str(),
                    "reason": reason,
                    "token_usage": provider_attempt_timeline(error)
                        .and_then(|timeline| timeline.aggregated_token_usage.clone()),
                    "provider_attempt_timeline": provider_attempt_timeline(error),
                }),
            ))
            .await?;
            let completed_tool_results: usize = completed_rounds
                .iter()
                .map(|round| round.tool_result_envelopes.len())
                .sum();
            let visible_results = completed_rounds
                .iter()
                .rev()
                .filter(|round| !round.tool_result_envelopes.is_empty())
                .take(3)
                .map(|round| format!("round {}", round.round))
                .collect::<Vec<_>>()
                .join(", ");
            let result_reference = if visible_results.is_empty() {
                String::new()
            } else {
                format!(" Result references in this turn’s history: {visible_results}.")
            };
            let final_text = format!(
                "Turn stopped because the provider rejected the request with context_length_exceeded ({reason}). \
                Completed before stopping: {} model round(s) and {completed_tool_results} recorded tool result(s). \
                Completed tools were not rerun.{result_reference} \
                The requested work is unfinished. Review those results before resuming the remaining work with a smaller context.",
                completed_rounds.len(),
            );
            let terminal = self
                .persist_turn_terminal_record(
                    TurnTerminalKind::Aborted,
                    Some(final_text.clone()),
                    None,
                    duration_ms,
                    None,
                    persist_terminal,
                )
                .await?;
            Ok(Some(AgentLoopOutcome {
                final_text,
                final_citations: Vec::new(),
                final_text_source_assistant_round_id: None,
                turn_index: terminal.turn_index,
                terminal,
                should_sleep: false,
                sleep_duration_ms: None,
                allow_sleep_runnable_work_override: false,
                terminal_kind: TurnTerminalKind::Aborted,
                prepared_work_item_completion: None,
                prepared_wait_for: None,
                provider_recovery_message: None,
                terminal_tool_executions: Vec::new(),
            }))
        })
    }

    pub(super) fn persist_turn_terminal_record<'a>(
        &'a self,
        kind: TurnTerminalKind,
        last_assistant_message: Option<String>,
        no_brief_reason: Option<TurnNoBriefReason>,
        duration_ms: u64,
        _checkpoint_state: Option<()>,
        persist: bool,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<TurnTerminalRecord>> + Send + 'a>>
    {
        self.persist_turn_terminal_record_with_tool_executions(
            kind,
            last_assistant_message,
            no_brief_reason,
            duration_ms,
            None,
            persist,
            Vec::new(),
        )
    }

    #[inline(never)]
    pub(super) fn persist_turn_terminal_record_with_tool_executions<'a>(
        &'a self,
        kind: TurnTerminalKind,
        last_assistant_message: Option<String>,
        no_brief_reason: Option<TurnNoBriefReason>,
        duration_ms: u64,
        _checkpoint_state: Option<()>,
        persist: bool,
        terminal_tool_executions: Vec<ToolExecutionRecord>,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<TurnTerminalRecord>> + Send + 'a>>
    {
        // Terminal/error branches retain a pointer, not the full commit future.
        Box::pin(self.persist_turn_terminal_record_inner(
            kind,
            last_assistant_message,
            no_brief_reason,
            duration_ms,
            persist,
            terminal_tool_executions,
        ))
    }

    async fn persist_turn_terminal_record_inner(
        &self,
        kind: TurnTerminalKind,
        last_assistant_message: Option<String>,
        no_brief_reason: Option<TurnNoBriefReason>,
        duration_ms: u64,
        persist: bool,
        terminal_tool_executions: Vec<ToolExecutionRecord>,
    ) -> Result<TurnTerminalRecord> {
        let record = {
            let guard = self.inner.agent.lock().await;
            let turn_id = guard
                .state
                .current_turn_id
                .clone()
                .filter(|turn_id| !turn_id.trim().is_empty())
                .unwrap_or_else(crate::ids::turn_id);
            TurnTerminalRecord {
                turn_id,
                turn_index: guard.state.turn_index,
                kind,
                reason: None,
                last_assistant_message,
                no_brief_reason,
                checkpoint: None,
                completed_at: self.now(),
                duration_ms,
            }
        };
        if persist {
            let transition = super::TurnTerminalTransition {
                turn_record: self.build_turn_record(&record).await?,
                terminal: record.clone(),
                prepared_work_item_completion: None,
                prepared_wait_for: None,
                provider_recovery_message: None,
                terminal_tool_executions,
            };
            self.persist_terminal_transition(&transition).await?;
        }
        Ok(record)
    }

    async fn interrupt_completion_report_protocol(
        &self,
        pending: &mut PendingCompletionReport,
        reason: &str,
        summary: &str,
        last_assistant_message: Option<String>,
        final_citations: Vec<Citation>,
        final_text_source_assistant_round_id: Option<String>,
        duration_ms: u64,
        persist_terminal: bool,
    ) -> Result<AgentLoopOutcome> {
        let completed_at = Utc::now();
        pending.tool_execution.status = ToolExecutionStatus::Interrupted;
        pending.tool_execution.completed_at = Some(completed_at);
        pending.tool_execution.duration_ms = completed_at
            .signed_duration_since(pending.tool_execution.created_at)
            .num_milliseconds()
            .max(0) as u64;
        pending.tool_execution.summary = summary.into();
        pending.tool_execution.output = serde_json::json!({
            "disposition": "interrupted",
            "reason": reason,
            "completion_request_id": pending.request_id,
        });
        let terminal = self
            .persist_turn_terminal_record_with_tool_executions(
                TurnTerminalKind::Aborted,
                last_assistant_message.clone(),
                Some(TurnNoBriefReason::Aborted),
                duration_ms,
                None,
                persist_terminal,
                vec![pending.tool_execution.clone()],
            )
            .await?;
        Ok(AgentLoopOutcome {
            final_text: last_assistant_message.unwrap_or_default(),
            final_citations,
            final_text_source_assistant_round_id,
            turn_index: terminal.turn_index,
            terminal,
            should_sleep: false,
            sleep_duration_ms: None,
            allow_sleep_runnable_work_override: false,
            terminal_kind: TurnTerminalKind::Aborted,
            prepared_work_item_completion: None,
            prepared_wait_for: None,
            provider_recovery_message: None,
            terminal_tool_executions: vec![pending.tool_execution.clone()],
        })
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    pub(in crate::runtime) fn maybe_defer_provider_lineage_failure<'a>(
        &'a self,
        agent_id: &'a str,
        round: usize,
        error: &'a anyhow::Error,
        recovery: Option<&'a ProviderRecoveryDirective>,
        last_assistant_message: Option<String>,
        duration_ms: u64,
        side_effect_boundary_crossed: bool,
        persist_terminal: bool,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<Option<AgentLoopOutcome>>> + Send + 'a>,
    > {
        Box::pin(self.maybe_defer_provider_lineage_failure_inner(
            agent_id,
            round,
            error,
            recovery,
            last_assistant_message,
            duration_ms,
            side_effect_boundary_crossed,
            persist_terminal,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn maybe_defer_provider_lineage_failure_inner(
        &self,
        agent_id: &str,
        round: usize,
        error: &anyhow::Error,
        recovery: Option<&ProviderRecoveryDirective>,
        last_assistant_message: Option<String>,
        duration_ms: u64,
        side_effect_boundary_crossed: bool,
        persist_terminal: bool,
    ) -> Result<Option<AgentLoopOutcome>> {
        if crate::provider::is_dispatch_guard_rejected(error) {
            return Ok(None);
        }
        let Some(timeline) = provider_attempt_timeline(error).cloned() else {
            return Ok(None);
        };
        let admission = self.active_provider_admission()?;
        let resume_model = admission
            .as_ref()
            .filter(|_| {
                timeline.attempts.last().is_some_and(|attempt| {
                    matches!(
                        attempt.failure_kind.as_deref(),
                        Some(
                            "timeout"
                                | "connection"
                                | "server_error"
                                | "rate_limited"
                                | "payment_required"
                                | "auth_error"
                                | "contract_error"
                        )
                    )
                })
            })
            .map(|admission| admission.model().as_string());
        // Exhausted chains retain a canonical recovery source for the pre-turn
        // gate. They do not create empty turns while the episode is parked.
        let fallback_ref = timeline
            .pending_fallback_model_ref
            .as_deref()
            .or(resume_model.as_deref());
        let fallback_attempt = recovery
            .map(|directive| directive.fallback_attempt)
            .unwrap_or(0);
        if let Some(fallback_ref) = fallback_ref {
            if admission.is_none() && fallback_attempt >= PROVIDER_RECOVERY_MAX_FALLBACKS {
                self.append_original_audit_event(AuditEvent::legacy(
                    "provider_recovery_budget_exhausted",
                    serde_json::json!({
                        "agent_id": agent_id,
                        "round": round,
                        "fallback_attempt": fallback_attempt,
                        "max_lineage_fallbacks": PROVIDER_RECOVERY_MAX_FALLBACKS,
                        "pending_fallback_model_ref": fallback_ref,
                        "provider_attempt_timeline": timeline,
                    }),
                ))
                .await?;
                let error_text = error.to_string();
                let failure_text = error_text
                    .strip_prefix("current provider failed for this turn: ")
                    .unwrap_or(&error_text);
                let final_text = format!(
                "Provider recovery budget exhausted for this turn; no further fallback will be attempted: {}.",
                provider_lineage_failure_text(failure_text)
            );
                let terminal = self
                    .persist_turn_terminal_record(
                        TurnTerminalKind::Aborted,
                        Some(final_text.clone()),
                        None,
                        duration_ms,
                        None,
                        persist_terminal,
                    )
                    .await?;
                return Ok(Some(AgentLoopOutcome {
                    final_text,
                    final_citations: Vec::new(),
                    final_text_source_assistant_round_id: None,
                    turn_index: terminal.turn_index,
                    terminal,
                    should_sleep: false,
                    sleep_duration_ms: None,
                    allow_sleep_runnable_work_override: false,
                    terminal_kind: TurnTerminalKind::Aborted,
                    prepared_work_item_completion: None,
                    prepared_wait_for: None,
                    provider_recovery_message: None,
                    terminal_tool_executions: Vec::new(),
                }));
            }
        }
        let terminal_kind = if side_effect_boundary_crossed {
            TurnTerminalKind::ProviderFailedNeedsRecovery
        } else {
            TurnTerminalKind::DeferredToFallback
        };
        let error_text = error.to_string();
        let recovery_seed = recovery
            .and_then(ProviderRecoveryDirective::budget_root)
            .unwrap_or(agent_id);
        let recovery_route_ref = fallback_ref
            .or_else(|| {
                timeline
                    .attempts
                    .last()
                    .map(|attempt| attempt.model_ref.as_str())
            })
            .unwrap_or("provider");
        let recovery_delay_ms = (admission.is_none()
            && matches!(
                timeline.pending_fallback_disposition,
                Some(ProviderFallbackDisposition::Deferred)
            ))
        .then(|| {
            provider_recovery_delay_ms(
                fallback_attempt,
                &format!("{recovery_seed}:{recovery_route_ref}"),
            )
        });
        let provider_failure_text = provider_lineage_failure_text(&error_text);
        let latest_rate_limit = timeline
            .attempts
            .iter()
            .rev()
            .find(|attempt| attempt.outcome != ProviderAttemptOutcome::Succeeded)
            .and_then(|attempt| {
                (attempt.failure_kind.as_deref() == Some("rate_limited")).then_some(attempt)
            });
        let quota_incident =
            if let Some(attempt) = latest_rate_limit.filter(|_| admission.is_none()) {
                let identity = attempt
                    .transport_diagnostics
                    .as_ref()
                    .and_then(|diagnostics| diagnostics.quota_identity.clone())
                    .unwrap_or_else(|| {
                        ProviderQuotaIdentity::coarse(
                            "agent-provider-route",
                            &format!("{agent_id}:{}", attempt.model_ref),
                        )
                    });
                let identity_key = quota_incident_key(&identity, &attempt.model_ref);
                let failed_at = self.now().to_rfc3339();
                let retry_at = recovery_delay_ms.map(|delay| {
                    (self.now()
                        + chrono::Duration::milliseconds(i64::try_from(delay).unwrap_or(i64::MAX)))
                    .to_rfc3339()
                });
                let incident_id = format!(
                    "provider-quota:{}:{}",
                    identity_key,
                    uuid::Uuid::new_v4().simple()
                );
                let incident = self.inner.runtime_db.record_provider_quota_failure(
                    &identity_key,
                    &incident_id,
                    &failed_at,
                    retry_at.as_deref(),
                    "rate_limited",
                    &attempt.model_ref,
                )?;
                Some((identity_key, incident))
            } else {
                None
            };
        if let Some((identity_key, incident)) = quota_incident.as_ref() {
            if incident.consecutive_failures >= 3 {
                let parking_delay_ms = provider_recovery_delay_ms(
                    usize::try_from(incident.consecutive_failures.saturating_sub(3))
                        .unwrap_or(usize::MAX),
                    &format!("{recovery_seed}:{recovery_route_ref}"),
                );
                let parking_retry_at = (self.now()
                    + chrono::Duration::milliseconds(
                        i64::try_from(parking_delay_ms).unwrap_or(i64::MAX),
                    ))
                .to_rfc3339();
                self.inner
                    .runtime_db
                    .update_provider_quota_retry_at(identity_key, &parking_retry_at)?;
                let operator_message = fallback_ref
                    .map(|fallback_ref| {
                        provider_lineage_operator_message(
                            fallback_ref,
                            side_effect_boundary_crossed,
                            &provider_failure_text,
                        )
                    })
                    .unwrap_or_else(|| {
                        format!(
                            "Provider quota is temporarily unavailable; the current turn stopped before provider output was accepted: {}.",
                            provider_failure_text
                        )
                    });
                let terminal = self
                    .persist_turn_terminal_record(
                        terminal_kind,
                        Some(operator_message.clone()),
                        None,
                        duration_ms,
                        None,
                        persist_terminal,
                    )
                    .await?;
                let work_item_id = {
                    let guard = self.inner.agent.lock().await;
                    guard
                        .state
                        .current_execution_binding
                        .as_ref()
                        .and_then(|binding| binding.work_item_id.clone())
                };
                let wait = self
                    .register_wait_for(
                        agent_id,
                        work_item_id,
                        WaitForWakeKind::System,
                        Some((*identity_key).clone()),
                        format!(
                            "provider quota incident {} is parked until {}",
                            incident.incident_id, parking_retry_at
                        ),
                        Some(parking_delay_ms),
                    )
                    .await?;
                self.append_original_audit_event(AuditEvent::legacy(
                    "provider_quota_exhausted",
                    serde_json::json!({
                        "agent_id": agent_id,
                        "round": round,
                        "incident_id": incident.incident_id,
                        "identity_key": incident.identity_key,
                        "consecutive_failures": incident.consecutive_failures,
                        "next_retry_at": incident.next_retry_at,
                        "wait_condition_id": wait.condition.id,
                        "parked": true,
                    }),
                ))
                .await?;
                return Ok(Some(AgentLoopOutcome {
                    final_text: format!(
                        "Provider quota is temporarily unavailable; the current WorkItem is parked until the next probe. {}",
                        provider_failure_text
                    ),
                    final_citations: Vec::new(),
                    final_text_source_assistant_round_id: None,
                    turn_index: terminal.turn_index,
                    terminal,
                    should_sleep: false,
                    sleep_duration_ms: None,
                    allow_sleep_runnable_work_override: false,
                    terminal_kind,
                    prepared_work_item_completion: None,
                    prepared_wait_for: None,
                    provider_recovery_message: None,
                    terminal_tool_executions: Vec::new(),
                }));
            }
        }
        let Some(fallback_ref) = fallback_ref else {
            return Ok(None);
        };
        let Ok(fallback_model) = ModelRouteRef::parse_compatible(fallback_ref) else {
            return Ok(None);
        };
        let operator_message = provider_lineage_operator_message(
            fallback_ref,
            side_effect_boundary_crossed,
            &provider_failure_text,
        );
        self.append_original_audit_event(AuditEvent::legacy(
            "lineage_retry_exhausted",
            serde_json::json!({
                "agent_id": agent_id,
                "round": round,
                "error": error_text.clone(),
                "operator_message": operator_message.clone(),
                "requested_model_ref": timeline.requested_model_ref,
                "active_model_ref": timeline.active_model_ref,
                "pending_fallback_model_ref": fallback_ref,
                "fallback_attempt": fallback_attempt,
                "recovery_delay_ms": recovery_delay_ms,
                "side_effect_boundary_crossed": side_effect_boundary_crossed,
                "provider_attempt_timeline": timeline.with_bounded_transport_diagnostics(),
            }),
        ))
        .await?;
        let final_text = operator_message.clone();
        let terminal = self
            .persist_turn_terminal_record(
                terminal_kind,
                last_assistant_message
                    .clone()
                    .or_else(|| Some(final_text.clone())),
                None,
                duration_ms,
                None,
                persist_terminal,
            )
            .await?;
        let event_kind = if side_effect_boundary_crossed {
            "provider_failed_needs_recovery"
        } else {
            "deferred_to_fallback"
        };
        self.append_original_audit_event(AuditEvent::legacy(
            event_kind,
            serde_json::json!({
                "agent_id": agent_id,
                "round": round,
                "error": error_text,
                "operator_message": operator_message,
                "fallback_model_ref": fallback_ref,
                "fallback_attempt": fallback_attempt,
                "recovery_delay_ms": recovery_delay_ms,
                "side_effect_boundary_crossed": side_effect_boundary_crossed,
                "last_assistant_preview": last_assistant_message
                    .as_deref()
                    .map(|text| truncate_preview(text, ROUND_TEXT_PREVIEW_LIMIT)),
            }),
        ))
        .await?;

        let mut message = MessageEnvelope::new(
            agent_id.to_string(),
            MessageKind::InternalFollowup,
            MessageOrigin::System {
                subsystem: "model_lineage_recovery".into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Next,
            MessageBody::Text {
                text: "Runtime recovery: the previous turn stopped after the active provider failed. Continue the validated source task from persisted evidence and workspace state. Current focus is not the authority for choosing the recovery task. Do not assume hidden provider continuation state is still available. Do not repeat completed tool work unless current evidence shows it is necessary.".into(),
            },
        )
        .with_admission(
            MessageDeliverySurface::RuntimeSystem,
            AdmissionContext::RuntimeOwned,
        );
        message.work_item_id = {
            let guard = self.inner.agent.lock().await;
            guard
                .state
                .current_execution_binding
                .as_ref()
                .and_then(|binding| binding.work_item_id.clone())
        };
        let source_message_id = {
            let guard = self.inner.agent.lock().await;
            guard
                .state
                .current_execution_binding
                .as_ref()
                .map(|binding| binding.source_message_id.clone())
                .unwrap_or_else(|| terminal.turn_id.clone())
        };
        let root_message_id = recovery
            .and_then(ProviderRecoveryDirective::budget_root)
            .unwrap_or(&source_message_id)
            .to_string();
        message.causation_id = Some(source_message_id.clone());
        message
            .source_refs
            .insert("source_turn_id".into(), terminal.turn_id.clone());
        message
            .source_refs
            .insert("source_message_id".into(), source_message_id.clone());
        message.metadata = Some(serde_json::json!({
            "provider_recovery": ProviderRecoveryDirective {
                fallback_model_ref: fallback_model,
                fallback_attempt: fallback_attempt.saturating_add(1),
                root_message_id,
                source_turn_id: terminal.turn_id.clone(),
                source_message_id,
                source_terminal_kind: terminal_kind,
                source_round: round,
            },
            "side_effect_boundary_crossed": side_effect_boundary_crossed,
            "recovery_delay_ms": recovery_delay_ms,
        }));
        Ok(Some(AgentLoopOutcome {
            final_text,
            final_citations: Vec::new(),
            final_text_source_assistant_round_id: None,
            turn_index: terminal.turn_index,
            terminal,
            should_sleep: recovery_delay_ms.is_some(),
            sleep_duration_ms: recovery_delay_ms,
            provider_recovery_message: Some(message),
            allow_sleep_runnable_work_override: false,
            terminal_kind,
            prepared_work_item_completion: None,
            prepared_wait_for: None,
            terminal_tool_executions: Vec::new(),
        }))
    }
    #[inline(never)]
    fn append_provider_attempt_failure_events<'a>(
        &'a self,
        agent_id: &'a str,
        round: usize,
        timeline: &'a ProviderAttemptTimeline,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let (turn_id, turn_index) = {
                let guard = self.inner.agent.lock().await;
                (guard.state.current_turn_id.clone(), guard.state.turn_index)
            };
            for attempt in &timeline.attempts {
                if attempt.outcome == ProviderAttemptOutcome::Succeeded {
                    continue;
                }
                self.append_original_audit_event(AuditEvent::legacy(
                    "provider_attempt_failed",
                    serde_json::json!({
                        "agent_id": agent_id,
                        "turn_id": turn_id,
                        "turn_index": turn_index,
                        "round": round,
                        "provider": attempt.provider,
                        "model_ref": attempt.model_ref,
                        "attempt": attempt.attempt,
                        "max_attempts": attempt.max_attempts,
                        "started_at": attempt.started_at,
                        "completed_at": attempt.completed_at,
                        "duration_ms": attempt.duration_ms,
                        "failure_kind": attempt.failure_kind,
                        "disposition": attempt.disposition,
                        "outcome": attempt.outcome,
                        "advanced_to_fallback": attempt.advanced_to_fallback,
                        "backoff_ms": attempt.backoff_ms,
                        "backoff_source": attempt.backoff_source,
                        "pending_fallback_model_ref": timeline.pending_fallback_model_ref,
                        "pending_fallback_disposition": timeline.pending_fallback_disposition,
                        "provider_http_trace_id": attempt.provider_http_trace_id,
                        "transport_diagnostics": attempt
                            .transport_diagnostics
                            .as_ref()
                            .map(ProviderTransportDiagnostics::bounded),
                    }),
                ))
                .await?;
            }
            Ok(())
        })
    }

    /// Write the attempt-level usage ledger rows for one provider round.
    ///
    /// The ledger is runtime state (`state/runtime.sqlite`), not trace data: it
    /// must survive diagnostics sampling and the much shorter trace retention
    /// window, so it is written here instead of through the trace pipeline.
    #[inline(never)]
    pub(super) fn record_provider_attempt_usage<'a>(
        &'a self,
        agent_id: &'a str,
        round: usize,
        timeline: Option<&'a ProviderAttemptTimeline>,
        trace: Option<&'a crate::observability::TraceContext>,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let Some(timeline) = timeline.filter(|timeline| !timeline.attempts.is_empty()) else {
                return Ok(());
            };
            let (turn_id, work_item_id) = {
                let guard = self.inner.agent.lock().await;
                (
                    guard.state.current_turn_id.clone(),
                    guard.state.current_turn_work_item_id.clone(),
                )
            };
            let records = usage_attempt_records(
                agent_id,
                turn_id.as_deref(),
                work_item_id.as_deref(),
                round,
                trace.map(|trace| trace.trace_id.as_str()),
                timeline,
            );
            self.runtime_db().enqueue_usage_attempts(records)
        })
    }

    /// Publishes the whitelisted `provider_switch` fact: the runtime moved the
    /// turn to a different model route. It reports the switch only; it makes
    /// no claim about success, degradation confirmation, or cross-turn state.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn append_provider_switch_event<'a>(
        &'a self,
        agent_id: &'a str,
        turn_id: &'a str,
        turn_index: u64,
        round: usize,
        switch_ordinal: u64,
        from_provider: &'a str,
        from_model_ref: &'a str,
        to_provider: &'a str,
        to_model_ref: &'a str,
        reason: ProviderSwitchReason,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let occurred_at = self.now();
            let event = AuditEvent::typed(
                RuntimeEventKind::ProviderSwitch,
                &ProviderSwitchEvent {
                    turn_id: turn_id.to_string(),
                    turn_index,
                    round,
                    switch_ordinal,
                    from_provider: from_provider.to_string(),
                    from_model_ref: from_model_ref.to_string(),
                    to_provider: to_provider.to_string(),
                    to_model_ref: to_model_ref.to_string(),
                    reason_category: reason,
                    occurred_at,
                },
            )?;
            let evidence = ModelSwitchEvidence {
                switch_id: format!("model_switch:{turn_id}:{switch_ordinal}"),
                turn_id: turn_id.to_string(),
                from_provider: from_provider.to_string(),
                from_model_ref: from_model_ref.to_string(),
                to_provider: to_provider.to_string(),
                to_model_ref: to_model_ref.to_string(),
                reason_category: reason.as_str().to_string(),
                occurred_at,
            };
            self.append_observation_audit_event(event).await?;
            self.runtime_db()
                .record_model_switch_evidence(agent_id, &evidence)
        })
    }

    /// Publishes `provider_request_started` before the dispatch call so the
    /// event order matches the causal order.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn append_provider_request_started_event<'a>(
        &'a self,
        agent_id: &'a str,
        request_id: &'a str,
        turn_id: &'a str,
        turn_index: u64,
        round: usize,
        provider: &'a str,
        model_ref: &'a str,
        started_at: DateTime<Utc>,
        dispatch_reason: ProviderDispatchReason,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let evidence = ModelRequestEvidence {
                request_id: request_id.to_string(),
                turn_id: turn_id.to_string(),
                provider: provider.to_string(),
                model_ref: model_ref.to_string(),
                dispatch_reason: dispatch_reason.as_str().to_string(),
                status: ModelRequestStatus::InFlight,
                started_at,
                duration_ms: None,
                failure_kind: None,
            };
            let event = AuditEvent::typed(
                RuntimeEventKind::ProviderRequestStarted,
                &ProviderRequestStartedEvent {
                    request_id: request_id.to_string(),
                    turn_id: turn_id.to_string(),
                    turn_index,
                    round,
                    provider: provider.to_string(),
                    model_ref: model_ref.to_string(),
                    started_at,
                    dispatch_reason,
                },
            )?;
            self.append_observation_audit_event(event).await?;
            self.runtime_db()
                .record_model_request_evidence(agent_id, &evidence)
        })
    }

    /// Publishes `provider_request_finished` for the dispatch identified by
    /// `request_id`. A started request without a finished counterpart stays
    /// unpaired on purpose; this helper never fabricates a success.
    #[allow(clippy::too_many_arguments)]
    #[inline(never)]
    fn append_provider_request_finished_event<'a>(
        &'a self,
        agent_id: &'a str,
        request_id: &'a str,
        turn_id: &'a str,
        started_at: DateTime<Utc>,
        dispatch_reason: ProviderDispatchReason,
        started_provider: &'a str,
        started_model_ref: &'a str,
        outcome: ProviderRequestOutcome,
        timeline: Option<&'a ProviderAttemptTimeline>,
        completed_at: DateTime<Utc>,
        duration_ms: u64,
        request_input_budget: serde_json::Value,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<()>> + Send + 'a>> {
        Box::pin(async move {
            let actual_model_ref = timeline.and_then(|timeline| {
                timeline
                    .winning_model_ref
                    .as_deref()
                    .or(timeline.active_model_ref.as_deref())
            });
            let route_known = actual_model_ref.is_some();
            let model_ref = actual_model_ref.unwrap_or(started_model_ref);
            let provider = timeline
                .and_then(|timeline| {
                    timeline
                        .attempts
                        .iter()
                        .rev()
                        .find(|attempt| attempt.model_ref == model_ref)
                })
                .map(|attempt| attempt.provider.clone())
                .unwrap_or_else(|| started_provider.to_string());
            let failure_kind = if outcome == ProviderRequestOutcome::Succeeded {
                None
            } else {
                timeline
                    .and_then(provider_timeline_failure_kind)
                    .filter(|kind| PUBLIC_PROVIDER_FAILURE_KINDS.contains(kind))
                    .map(str::to_string)
            };
            let status = match outcome {
                ProviderRequestOutcome::Succeeded => ModelRequestStatus::Succeeded,
                ProviderRequestOutcome::Failed => ModelRequestStatus::Failed,
                ProviderRequestOutcome::Aborted => ModelRequestStatus::Aborted,
            };
            let evidence = ModelRequestEvidence {
                request_id: request_id.to_string(),
                turn_id: turn_id.to_string(),
                provider: provider.clone(),
                model_ref: model_ref.to_string(),
                dispatch_reason: dispatch_reason.as_str().to_string(),
                status,
                started_at,
                duration_ms: Some(duration_ms),
                failure_kind: failure_kind.clone(),
            };
            let event = AuditEvent::typed(
                RuntimeEventKind::ProviderRequestFinished,
                &ProviderRequestFinishedEvent {
                    request_id: request_id.to_string(),
                    outcome,
                    provider,
                    model_ref: model_ref.to_string(),
                    completed_at,
                    duration_ms,
                    failure_kind,
                    route_known,
                    request_input_budget: Some(request_input_budget),
                },
            )?;
            self.append_observation_audit_event(event).await?;
            self.runtime_db()
                .record_model_request_evidence(agent_id, &evidence)
        })
    }

    async fn complete_turn_with_abort(
        &self,
        provider: std::sync::Arc<dyn AgentProvider>,
        mut request: ProviderTurnRequest,
        deletion_fence: Option<
            &crate::runtime_db::cached_scoped_evidence_reader::PreviewDeletionFence,
        >,
    ) -> Result<(ProviderTurnResponse, Option<ProviderAttemptTimeline>)> {
        let admission = self.active_provider_admission()?;
        let inner_guard = admission
            .map(|admission| admission as Arc<dyn crate::provider::ProviderDispatchGuard>)
            .or_else(|| request.dispatch_guard.take());
        request.dispatch_guard = match deletion_fence {
            Some(deletion_fence) => Some(Arc::new(PromptDeletionDispatchGuard {
                runtime_db: self.inner.runtime_db.clone(),
                deletion_fence: deletion_fence.clone(),
                inner: inner_guard,
            })),
            None => inner_guard,
        };
        if let Some(snapshot) = self.current_run_abort_token().await {
            let result = tokio::select! {
                result = provider.complete_turn_with_diagnostics(request) => result,
                _ = snapshot.token.cancelled() => Err(CurrentRunAborted {
                    run_id: snapshot.run_id.clone(),
                    reason: snapshot.reason(),
                }.into()),
            };
            // A provider can cancel the run and return Ready in the same poll.
            if snapshot.token.is_cancelled() {
                Err(CurrentRunAborted {
                    run_id: snapshot.run_id.clone(),
                    reason: snapshot.reason(),
                }
                .into())
            } else {
                result
            }
        } else {
            provider.complete_turn_with_diagnostics(request).await
        }
    }

    fn complete_turn_with_cooling_recovery<'a>(
        &'a self,
        provider: Arc<dyn AgentProvider>,
        request: ProviderTurnRequest,
        side_effect_boundary: bool,
        may_reselect: bool,
        excluded: &'a mut std::collections::BTreeSet<String>,
        prior_attempts: Option<&'a ProviderAttemptTimeline>,
        input: CoolingInputBoundary<'a>,
    ) -> std::pin::Pin<
        Box<
            impl std::future::Future<
                    Output = (ProviderRoundDispatch, DateTime<Utc>, DateTime<Utc>, u64),
                > + Send
                + 'a,
        >,
    > {
        // Unwind construction before polling the round's provider callbacks.
        Box::pin(self.complete_turn_with_cooling_recovery_inner(
            provider,
            request,
            side_effect_boundary,
            may_reselect,
            excluded,
            prior_attempts,
            input,
        ))
    }

    async fn complete_turn_with_cooling_recovery_inner(
        &self,
        provider: Arc<dyn AgentProvider>,
        request: ProviderTurnRequest,
        side_effect_boundary: bool,
        may_reselect: bool,
        excluded: &mut std::collections::BTreeSet<String>,
        prior_attempts: Option<&ProviderAttemptTimeline>,
        input: CoolingInputBoundary<'_>,
    ) -> (ProviderRoundDispatch, DateTime<Utc>, DateTime<Utc>, u64) {
        let started_at = Utc::now();
        let started = Instant::now();
        let mut retained_attempts = prior_attempts.cloned();
        let mut observed_interjections = std::collections::BTreeSet::new();
        let mut interject = false;
        let dispatch = loop {
            let input_revision = self
                .inner
                .operator_interjection_revision
                .load(std::sync::atomic::Ordering::Acquire);
            let pending_input = if interject {
                true
            } else {
                match self
                    .has_unseen_cooling_interjection(input.round, &mut observed_interjections)
                    .await
                {
                    Ok(pending) => pending,
                    Err(error) => {
                        let error =
                            attach_carried_provider_attempts(retained_attempts.as_ref(), error);
                        break ProviderRoundDispatch::Completed(Err(error));
                    }
                }
            };
            interject = false;
            if pending_input {
                let budget = self
                    .operator_interjection_budget(
                        input.prompt,
                        input.rounds,
                        input.tools,
                        input.tool_output_budget,
                        &[],
                        &[],
                        &[],
                    )
                    .await;
                match self
                    .append_operator_interjections_to_last_round(
                        input.agent_id,
                        input.round,
                        scheduler::InterjectionBoundary::BeforeProviderContinuation,
                        input.rounds,
                        budget,
                    )
                    .await
                {
                    Ok(true) => break ProviderRoundDispatch::Interjected(retained_attempts),
                    Ok(false) => {}
                    Err(error) => {
                        let error =
                            attach_carried_provider_attempts(retained_attempts.as_ref(), error);
                        break ProviderRoundDispatch::Completed(Err(error));
                    }
                }
            }
            if input.round > 1 {
                let fence = self.active_provider_admission().and_then(|admission| {
                    admission.map_or(Ok(()), |admission| {
                        admission.fence_operator_interjections(
                            self.inner.operator_interjection_revision.clone(),
                            input_revision,
                        )
                    })
                });
                if let Err(error) = fence {
                    let error = attach_carried_provider_attempts(retained_attempts.as_ref(), error);
                    break ProviderRoundDispatch::Completed(Err(error));
                }
            }
            #[cfg(test)]
            self.inner
                .runtime_db
                .await_provider_before_send_checkpoint_for_tests()
                .await;
            let deletion_fence = input.prompt.deletion_fence.as_ref();
            if let Some(deletion_fence) = deletion_fence {
                if let Err(error) = verify_prompt_deletion_fence_for_dispatch(
                    &self.inner.runtime_db,
                    deletion_fence,
                ) {
                    let error = attach_carried_provider_attempts(retained_attempts.as_ref(), error);
                    break ProviderRoundDispatch::Completed(Err(error));
                }
            }
            let result = self
                .complete_turn_with_timing(
                    provider.clone(),
                    request.clone(),
                    side_effect_boundary,
                    deletion_fence,
                )
                .await;
            let result = merge_reselected_provider_attempts(retained_attempts.as_ref(), result);
            let error = match result {
                Err(error) if crate::provider::is_dispatch_guard_rejected(&error) => error,
                result => break ProviderRoundDispatch::Completed(result),
            };
            let timeline = provider_attempt_timeline(&error).cloned();
            if super::super::provider_admission::is_continuation_input_changed(&error) {
                retained_attempts = timeline;
                interject = true;
                continue;
            }
            match self
                .continue_cooling_provider(
                    error,
                    excluded,
                    may_reselect,
                    input.round,
                    &mut observed_interjections,
                )
                .await
            {
                Ok(super::super::provider_admission::CoolingContinuation::Reselect(model)) => {
                    break ProviderRoundDispatch::Reselect(model, timeline);
                }
                Ok(super::super::provider_admission::CoolingContinuation::RetrySame) => {
                    // Keep the exact request, including native blocks and tool
                    // results. Reprojection/compaction must not run again.
                    retained_attempts = timeline;
                }
                Ok(super::super::provider_admission::CoolingContinuation::Interject) => {
                    retained_attempts = timeline;
                    interject = true;
                }
                Err(error) => break ProviderRoundDispatch::Completed(Err(error)),
            }
        };
        (
            dispatch,
            started_at,
            Utc::now(),
            started.elapsed().as_millis() as u64,
        )
    }

    async fn complete_turn_with_timing(
        &self,
        provider: std::sync::Arc<dyn AgentProvider>,
        request: ProviderTurnRequest,
        side_effect_boundary: bool,
        deletion_fence: Option<
            &crate::runtime_db::cached_scoped_evidence_reader::PreviewDeletionFence,
        >,
    ) -> Result<(ProviderTurnResponse, Option<ProviderAttemptTimeline>)> {
        let started_at = Utc::now();
        let started = Instant::now();
        let boundary = self.active_provider_admission().and_then(|admission| {
            admission.map_or(Ok(()), |admission| {
                admission.mark_side_effect_boundary(side_effect_boundary)
            })
        });
        let result = match boundary {
            Ok(()) => {
                self.complete_turn_with_abort(provider, request, deletion_fence)
                    .await
            }
            Err(error) => Err(error),
        };
        let result = match result {
            Ok(response) => Ok(response),
            Err(error) => Err(self.local_provider_dispatch_error(error).await),
        };
        let completed_at = Utc::now();
        let duration_ms = started.elapsed().as_millis() as u64;
        result.map(|(response, timeline)| {
            (
                response,
                normalize_provider_attempt_timing(timeline, started_at, completed_at, duration_ms),
            )
        })
    }

    pub(super) async fn ensure_not_aborted(&self) -> Result<()> {
        if let Some(snapshot) = self.current_run_abort_token().await {
            if snapshot.token.is_cancelled() {
                return Err(CurrentRunAborted {
                    run_id: snapshot.run_id.clone(),
                    reason: snapshot.reason(),
                }
                .into());
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(in crate::runtime) async fn drain_operator_interjections(
        &self,
        agent_id: &str,
        round: usize,
        boundary: scheduler::InterjectionBoundary,
    ) -> Result<Vec<String>> {
        self.drain_operator_interjections_with_budget(
            agent_id,
            round,
            boundary,
            crate::runtime::input_consumption::projection::InputBudget {
                tokens: usize::MAX,
                bytes: usize::MAX,
            },
        )
        .await
    }

    pub(in crate::runtime) async fn has_unseen_cooling_interjection(
        &self,
        round: usize,
        observed: &mut std::collections::BTreeSet<String>,
    ) -> Result<bool> {
        if round <= 1 {
            return Ok(false);
        }
        let guard = self.begin_mutation().await?;
        if !guard
            .queue
            .selections()
            .any(|item| item.may_interject() && !observed.contains(&item.id))
        {
            return Ok(false);
        }
        let mut roots = guard.context_input_evidence_policy()?.0;
        if let Some(turn_id) = guard.state.current_turn_id.as_deref() {
            roots.insert(
                crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                    crate::runtime::resident_input_evidence::InputEvidenceFamily::Turn,
                    turn_id,
                ),
            );
        }
        if let Some(binding) = guard.state.current_execution_binding.as_ref() {
            roots.insert(
                crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                    crate::runtime::resident_input_evidence::InputEvidenceFamily::Message,
                    &binding.source_message_id,
                ),
            );
            roots.insert(
                crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                    crate::runtime::resident_input_evidence::InputEvidenceFamily::Turn,
                    &binding.turn_id,
                ),
            );
            if let Some(attempt_id) = binding.activation_id.as_deref() {
                roots.insert(
                    crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                        crate::runtime::resident_input_evidence::InputEvidenceFamily::Attempt,
                        attempt_id,
                    ),
                );
            }
        }
        let inputs = guard.capture_scoped_input_roots_read(
            "turn.cooling_interjection_inputs",
            roots,
            Default::default(),
            true,
            None,
            None,
        )?;
        while let Some(item) = guard
            .queue
            .selections()
            .find(|item| item.may_interject() && !observed.contains(&item.id))
        {
            observed.insert(item.id.clone());
            let Some(source) = self.prepare_operator_interjection(&guard, &item.id)? else {
                continue;
            };
            if matches!(
                self.operator_interjection_plan(
                    &guard.state.id,
                    &inputs,
                    &guard.state,
                    &source.message,
                    round,
                    scheduler::InterjectionBoundary::BeforeProviderContinuation.as_str(),
                )?,
                OperatorInterjectionPlan::Admit
            ) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn prepare_operator_interjection(
        &self,
        guard: &crate::runtime::state_mutation::RuntimeMutation,
        message_id: &str,
    ) -> Result<Option<PreparedQueueClaimSource>> {
        match self
            .inner
            .runtime_db
            .selected_pending_source(&guard.input_evidence_scope(), message_id)?
        {
            PendingSourceRead::Verified(source)
                if source.selection.plain_delivery_reason.is_none()
                    && source.selection.prior_plain_delivery.is_none()
                    && scheduler::is_operator_interjection_message(&source.message) =>
            {
                Ok(Some(source))
            }
            // A rejected or degraded source belongs to the scheduler's
            // single-message disposition path, not to the running Turn.
            PendingSourceRead::Verified(_) | PendingSourceRead::Rejected(..) => Ok(None),
            PendingSourceRead::NotPending => {
                anyhow::bail!("interjection settlement made no durable progress")
            }
        }
    }

    async fn operator_interjection_budget(
        &self,
        prompt: &EffectivePrompt,
        rounds: &[TurnRoundRecord],
        tools: &[ToolSpec],
        tool_output_budget: usize,
        assistant: &[ModelBlock],
        results: &[ToolResultBlock],
        followups: &[String],
    ) -> crate::runtime::input_consumption::projection::InputBudget {
        let context_config = self.current_context_config().await;
        let mut budget = live_input_budget(
            prompt,
            rounds,
            tools,
            &context_config,
            tool_output_budget,
            &TurnLocalCompactionConstraints::default(),
            &ActiveCompactionCut::default(),
        );
        budget.tokens = budget
            .tokens
            .saturating_sub(build_round_estimated_tokens(assistant, results, followups));
        budget
    }

    pub(in crate::runtime) fn drain_operator_interjections_with_budget<'a>(
        &'a self,
        agent_id: &'a str,
        round: usize,
        boundary: scheduler::InterjectionBoundary,
        budget: crate::runtime::input_consumption::projection::InputBudget,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<Vec<String>>> + Send + 'a>>
    {
        // Unwind admission's construction frame before polling nested provider callbacks.
        Box::pin(
            self.drain_operator_interjections_with_budget_inner(agent_id, round, boundary, budget),
        )
    }

    async fn drain_operator_interjections_with_budget_inner(
        &self,
        agent_id: &str,
        round: usize,
        boundary: scheduler::InterjectionBoundary,
        mut budget: crate::runtime::input_consumption::projection::InputBudget,
    ) -> Result<Vec<String>> {
        let boundary_str = boundary.as_str();
        let mut follow_up_texts = Vec::new();
        let mut retained_sources = std::collections::BTreeSet::new();
        'outer: loop {
            let committed = {
                let mut attempt = 0;
                loop {
                    if attempt >= crate::runtime::ENQUEUE_AGENT_STATE_MAX_ATTEMPTS {
                        return Err(anyhow::anyhow!(
                            "interjection OCC retry exhausted for agent {}",
                            agent_id
                        ));
                    }
                    let mut guard = self.begin_mutation().await?;
                    let Some(item) = guard
                        .queue
                        .selections()
                        .find(|item| item.may_interject() && !retained_sources.contains(&item.id))
                    else {
                        break 'outer;
                    };
                    let Some(source) = self.prepare_operator_interjection(&guard, &item.id)? else {
                        retained_sources.insert(item.id.clone());
                        continue 'outer;
                    };
                    let message = source.message.as_ref();
                    let expected_state = guard.state.clone();
                    let mut roots = guard.context_input_evidence_policy()?.0;
                    roots.insert(
                        crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                            crate::runtime::resident_input_evidence::InputEvidenceFamily::Message,
                            &message.id,
                        ),
                    );
                    if let Some(turn_id) = expected_state.current_turn_id.as_deref() {
                        roots.insert(
                            crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                                crate::runtime::resident_input_evidence::InputEvidenceFamily::Turn,
                                turn_id,
                            ),
                        );
                    }
                    if let Some(binding) = expected_state.current_execution_binding.as_ref() {
                        roots.insert(
                            crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                                crate::runtime::resident_input_evidence::InputEvidenceFamily::Message,
                                &binding.source_message_id,
                            ),
                        );
                        roots.insert(
                            crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                                crate::runtime::resident_input_evidence::InputEvidenceFamily::Turn,
                                &binding.turn_id,
                            ),
                        );
                        if let Some(attempt_id) = binding.activation_id.as_deref() {
                            roots.insert(
                                crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                                    crate::runtime::resident_input_evidence::InputEvidenceFamily::Attempt,
                                    attempt_id,
                                ),
                            );
                        }
                    }
                    let inputs = guard.capture_scoped_input_roots_read(
                        "turn.operator_interjection_inputs",
                        roots,
                        Default::default(),
                        true,
                        None,
                        None,
                    )?;
                    match self.operator_interjection_plan(
                        agent_id,
                        &inputs,
                        &expected_state,
                        message,
                        round,
                        boundary_str,
                    )? {
                        OperatorInterjectionPlan::Admit => {}
                        OperatorInterjectionPlan::RetainSource => {
                            retained_sources.insert(message.id.clone());
                            continue 'outer;
                        }
                    }
                    let text = render_operator_interjection_text(message);
                    if text.len() > budget.bytes
                        || crate::context::estimate_text_tokens(&text) > budget.tokens
                    {
                        guard.append_observation_audit_event(AuditEvent::legacy(
                            "input_context_admission_rejected",
                            serde_json::json!({
                                "agent_id": message.agent_id,
                                "message_id": message.id,
                                "boundary": boundary_str,
                                "reason": "complete_operator_interjection_over_budget",
                                "action": "leave queued; split input or explicitly adjust context budget",
                            }),
                        )).await?;
                        break 'outer;
                    }
                    let turn_id = expected_state
                        .current_turn_id
                        .as_deref()
                        .ok_or_else(|| anyhow::anyhow!("interjection has no current turn"))?;
                    use crate::runtime::resident_input_evidence::{
                        InputEvidenceFamily as Family, InputEvidenceKey as Key,
                        PreparedInputEvidence,
                    };
                    let turn = inputs
                        .lookup(&Key::new(Family::Turn, turn_id))?
                        .ok_or_else(|| anyhow::anyhow!("interjection turn is not persisted"))?;
                    let PreparedInputEvidence::Turn(turn) = &turn.record else {
                        anyhow::bail!("interjection current Turn has another evidence family");
                    };
                    let mut turn_record = turn.clone();
                    anyhow::ensure!(
                        turn_record.terminal.is_none(),
                        "interjection turn is already terminal"
                    );
                    if !turn_record.input_message_ids.contains(&message.id) {
                        turn_record.input_message_ids.push(message.id.clone());
                    }
                    let mut committed_state = expected_state.clone();
                    committed_state.pending = guard.queue.len().saturating_sub(1);
                    let transcript = TranscriptEntry::new(
                        message.agent_id.clone(),
                        TranscriptEntryKind::IncomingMessage,
                        Some(round),
                        Some(message.id.clone()),
                        serde_json::json!({
                            "turn_id": turn_id,
                            "boundary": boundary_str,
                            "authority_class": message.authority_class,
                            "delivery_surface": message.delivery_surface,
                            "admission_context": message.admission_context,
                            "trigger_kind": message.trigger_kind,
                            "work_item_id": message.work_item_id.clone(),
                            "task_id": message.task_id.clone(),
                            "source_refs": message.source_refs.clone(),
                            "correlation_id": message.correlation_id.clone(),
                            "causation_id": message.causation_id.clone(),
                        }),
                    );
                    let queue_record = QueueEntryRecord {
                        message_id: message.id.clone(),
                        agent_id: message.agent_id.clone(),
                        priority: message.priority.clone(),
                        status: QueueEntryStatus::Interjected,
                        created_at: message.created_at,
                        updated_at: chrono::Utc::now(),
                    };
                    let audit_event = AuditEvent::legacy(
                        "operator_interjection_admitted",
                        serde_json::json!({
                            "agent_id": agent_id,
                            "turn_id": turn_id,
                            "round": round,
                            "boundary": boundary_str,
                            "message_id": message.id,
                            "origin": message.origin,
                            "authority_class": message.authority_class,
                            "priority": message.priority,
                            "delivery_surface": message.delivery_surface,
                            "admission_context": message.admission_context,
                            "text_preview": truncate_preview(
                                &message_text(&message.body),
                                ROUND_TEXT_PREVIEW_LIMIT
                            ),
                        }),
                    );
                    let operation_id = audit_event.id.clone();
                    let command = crate::runtime_db::transitions::QueueTransitionCommand {
                        agent_id: message.agent_id.clone(),
                        operation: crate::runtime_db::transitions::QueueOperation::Interject,
                        mutation: crate::runtime_db::transitions::QueueMutation::Consume(
                            queue_record,
                        ),
                        scheduler_claim_work_item: None,
                        agent_state: Some(crate::runtime_db::transitions::AgentStateMutation {
                            expected: Some(Box::new(expected_state)),
                            record: Box::new(committed_state.clone()),
                        }),
                        message_evidence: Vec::new(),
                        transcript_entries: vec![transcript],
                        turn_record: Some(turn_record),
                        audit_events: vec![audit_event],
                        notify_scheduler: false,
                        fault: self.take_transition_fault(),
                        brief_evidence: Vec::new(),
                    };
                    let mut prepared =
                        crate::runtime_db::transitions::PreparedQueueTransition::new(command);
                    prepared.claim_source = Some(Box::new(source));
                    let commit_result = guard.commit_prepared_queue(operation_id, prepared).await;
                    let commit = match commit_result {
                        Ok(commit) => commit,
                        Err(error) => {
                            let can_retry = attempt + 1
                                < crate::runtime::ENQUEUE_AGENT_STATE_MAX_ATTEMPTS
                                && crate::runtime::retryable_enqueue_conflict(&error, agent_id);
                            if !can_retry {
                                return Err(error);
                            }
                            drop(guard);
                            if !self.refresh_enqueue_agent_state_baseline(agent_id).await? {
                                return Err(error);
                            }
                            attempt += 1;
                            continue;
                        }
                    };
                    if !commit.applied {
                        return Err(anyhow::anyhow!(
                            "interjection settlement made no durable progress"
                        ));
                    }
                    break (text, commit);
                }
            };
            self.apply_transition_commit(committed.1).await;
            budget.tokens = budget
                .tokens
                .saturating_sub(crate::context::estimate_text_tokens(&committed.0));
            budget.bytes = budget.bytes.saturating_sub(committed.0.len());
            follow_up_texts.push(committed.0);
        }
        Ok(follow_up_texts)
    }

    fn operator_interjection_plan(
        &self,
        agent_id: &str,
        inputs: &crate::runtime::resident_input_evidence::CapturedInputEvidence,
        expected_state: &crate::types::AgentState,
        message: &MessageEnvelope,
        round: usize,
        boundary: &str,
    ) -> Result<OperatorInterjectionPlan> {
        use crate::types::ExecutionAdmissionProvenance;

        if self
            .inner
            .runtime_db
            .source_revision_repair_retains_source(agent_id, &message.id)?
        {
            return Ok(OperatorInterjectionPlan::RetainSource);
        }
        // Parked sources remain in memory for canonical claim/reentry. Interjecting
        // them into another turn would bypass their recovery deadline and owner.
        if self
            .inner
            .runtime_db
            .queue_entries()
            .latest(&message.id)?
            .is_some_and(|record| {
                record.agent_id == agent_id && record.status == QueueEntryStatus::Interrupted
            })
        {
            return Ok(OperatorInterjectionPlan::RetainSource);
        }

        let execution_binding = expected_state
            .current_execution_binding
            .as_ref()
            .ok_or_else(|| {
                anyhow::anyhow!("operator interjection requires a current execution binding")
            })?;
        if execution_binding.source_message_id.is_empty()
            || execution_binding.turn_id.is_empty()
            || expected_state.current_turn_id.as_deref() != Some(execution_binding.turn_id.as_str())
        {
            return Err(anyhow::anyhow!(
                "operator interjection execution binding disagrees with the current turn"
            ));
        }
        let activation_id = match (
            execution_binding.activation_id.as_deref(),
            execution_binding.admission_provenance.as_ref(),
        ) {
            (
                Some(activation_id),
                Some(ExecutionAdmissionProvenance::Canonical {
                    activation_id: provenance_activation_id,
                    ..
                }),
            ) if activation_id == provenance_activation_id => activation_id,
            (None, Some(ExecutionAdmissionProvenance::Canonical { .. })) => {
                return Err(anyhow::anyhow!(
                    "canonical operator interjection admission is missing its activation"
                ));
            }
            (_, None) => {
                return Err(anyhow::anyhow!(
                    "operator interjection requires typed execution admission provenance"
                ));
            }
            _ => {
                return Err(anyhow::anyhow!(
                    "operator interjection execution admission provenance disagrees with activation"
                ));
            }
        };
        anyhow::ensure!(
            inputs.scope.agent_id == agent_id && expected_state.id == agent_id,
            "operator interjection resident scope disagrees with its State"
        );
        let execution = inputs.execution_state_if_initialized()?.ok_or_else(|| {
            anyhow::anyhow!("operator interjection requires unified execution authority")
        })?;
        let attempt = execution.attempts.get(activation_id).ok_or_else(|| {
            anyhow::anyhow!("operator interjection references an unknown execution attempt")
        })?;
        if attempt.state != crate::domain::execution_protocol::ExecutionAttemptState::Open {
            return Err(anyhow::anyhow!(
                "operator interjection requires an open execution attempt"
            ));
        }
        if attempt.source_message_id.as_deref()
            != Some(execution_binding.source_message_id.as_str())
        {
            return Err(anyhow::anyhow!(
                "operator interjection source message does not match the current execution"
            ));
        }
        let current_owner = execution_binding.owner.clone().unwrap_or_else(|| {
            execution_binding.work_item_id.as_ref().map_or_else(
                || crate::types::TurnOwner::AgentLifecycle {
                    agent_id: agent_id.to_string(),
                },
                |work_item_id| crate::types::TurnOwner::WorkItem {
                    work_item_id: work_item_id.clone(),
                },
            )
        });
        if attempt.agent_id != agent_id
            || !attempt.binding.matches_agent_partition(agent_id)
            || current_owner != attempt.turn_owner()
        {
            return Err(anyhow::anyhow!(
                "operator interjection execution binding disagrees with attempt owner"
            ));
        }

        let _ = (message, round, boundary);
        Ok(OperatorInterjectionPlan::Admit)
    }

    pub(super) async fn append_operator_interjections_to_last_round(
        &self,
        agent_id: &str,
        round: usize,
        boundary: scheduler::InterjectionBoundary,
        completed_rounds: &mut [TurnRoundRecord],
        budget: crate::runtime::input_consumption::projection::InputBudget,
    ) -> Result<bool> {
        let interjections = self
            .drain_operator_interjections_with_budget(agent_id, round, boundary, budget)
            .await?;
        let admitted = !interjections.is_empty();
        if let Some(last_round) = completed_rounds.last_mut() {
            append_follow_up_user_texts(last_round, interjections);
        }
        Ok(admitted)
    }

    #[cfg(test)]
    pub(crate) async fn run_agent_loop(
        &self,
        agent_id: &str,
        authority_class: AuthorityClass,
        effective_prompt: EffectivePrompt,
        loop_control: LoopControlOptions,
    ) -> Result<AgentLoopOutcome> {
        // Provider-only fixtures use the real admission and Start writers while
        // retaining their explicitly supplied prompt and loop controls.
        let scheduled = if self.agent_state().await?.current_turn_id.is_none() {
            let mut source = MessageEnvelope::new(
                agent_id,
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "provider loop fixture".into(),
                },
            );
            source.work_item_id = self.agent_state().await?.current_work_item_id;
            let source = self.enqueue(source).await?;
            let crate::runtime::scheduler_executor::RunLoopPoll::Message(scheduled) =
                crate::runtime::scheduler_executor::SchedulerDecisionExecutor::new(self)
                    .poll()
                    .await?
            else {
                anyhow::bail!("provider fixture source was not claimed");
            };
            anyhow::ensure!(
                scheduled.message.id == source.id,
                "unexpected provider fixture claim"
            );
            self.begin_dispatch_turn(
                &scheduled.message,
                None,
                None,
                scheduled
                    .dispatch_plan
                    .execution_admission_provenance
                    .clone(),
                &scheduled.dispatch_plan.prior_closure,
            )
            .await?;
            Some(scheduled)
        } else {
            None
        };
        self.run_agent_loop_with_fixture_dispatch(
            agent_id,
            authority_class,
            effective_prompt,
            loop_control,
            scheduled,
        )
        .await
    }

    #[cfg(test)]
    #[inline(never)]
    pub(in crate::runtime) fn run_agent_loop_with_fixture_dispatch<'a>(
        &'a self,
        agent_id: &'a str,
        authority_class: AuthorityClass,
        effective_prompt: EffectivePrompt,
        loop_control: LoopControlOptions,
        scheduled: Option<crate::runtime::scheduler_executor::ScheduledMessage>,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<AgentLoopOutcome>> + Send + 'a>>
    {
        Box::pin(async move {
            self.reconfigure_provider_for_turn(None).await?;
            let result = TurnExecution {
                runtime: self,
                agent_id,
                authority_class,
                effective_prompt,
                model_selection: TurnModelSelection::default(),
                loop_control,
                persist_terminal: false,
                trace_context: None,
            }
            .run()
            .await;
            let mut outcome = match result {
                Ok(outcome) => outcome,
                Err(error) => {
                    let terminal = if let Some(aborted) = error.downcast_ref::<CurrentRunAborted>()
                    {
                        self.persist_turn_aborted_record(
                            &aborted.run_id,
                            &aborted.reason,
                            None,
                            0,
                            false,
                        )
                        .await?
                    } else {
                        self.persist_turn_terminal_record(
                            TurnTerminalKind::Aborted,
                            None,
                            Some(TurnNoBriefReason::Aborted),
                            0,
                            None,
                            false,
                        )
                        .await?
                    };
                    let transition = super::TurnTerminalTransition {
                        turn_record: self.build_turn_record(&terminal).await?,
                        terminal,
                        prepared_work_item_completion: None,
                        prepared_wait_for: None,
                        provider_recovery_message: None,
                        terminal_tool_executions: Vec::new(),
                    };
                    self.persist_provider_fixture_terminal(
                        scheduled.as_ref(),
                        &transition,
                        QueueEntryStatus::Aborted,
                    )
                    .await?;
                    return Err(error);
                }
            };

            if outcome.prepared_work_item_completion.is_none()
                && (outcome.terminal_kind.is_failure() || !outcome.final_text.trim().is_empty())
            {
                let kind = if outcome.terminal_kind.is_failure() {
                    BriefKind::Failure
                } else {
                    BriefKind::Result
                };
                let mut brief =
                    BriefRecord::new(agent_id, kind, outcome.final_text.clone(), None, None);
                brief.turn_id = Some(outcome.terminal.turn_id.clone());
                brief.turn_index = Some(outcome.turn_index);
                brief.citations =
                    (!outcome.final_citations.is_empty()).then(|| outcome.final_citations.clone());
                brief.finalizes_assistant_round_id =
                    outcome.final_text_source_assistant_round_id.clone();
                self.persist_brief(&brief).await?;
                outcome.terminal.no_brief_reason = None;
            }

            let mut turn_record = self.build_turn_record(&outcome.terminal).await?;
            if let Some(prepared) = outcome.prepared_work_item_completion.as_ref() {
                turn_record.include_brief(&prepared.brief.id)?;
                turn_record.include_completed_work_item(&prepared.record.id)?;
                if let Some(tool_execution) = prepared.tool_execution.as_ref() {
                    turn_record.include_tool_execution(&tool_execution.id)?;
                }
            }
            self.persist_provider_fixture_terminal(
                scheduled.as_ref(),
                &super::TurnTerminalTransition {
                    terminal: outcome.terminal.clone(),
                    turn_record,
                    prepared_work_item_completion: outcome.prepared_work_item_completion.clone(),
                    prepared_wait_for: outcome.prepared_wait_for.clone(),
                    provider_recovery_message: outcome.provider_recovery_message.clone(),
                    terminal_tool_executions: outcome.terminal_tool_executions.clone(),
                },
                QueueEntryStatus::Processed,
            )
            .await?;
            Ok(outcome)
        })
    }

    #[cfg(test)]
    async fn persist_provider_fixture_terminal(
        &self,
        scheduled: Option<&crate::runtime::scheduler_executor::ScheduledMessage>,
        transition: &super::TurnTerminalTransition,
        status: QueueEntryStatus,
    ) -> Result<()> {
        if let Some(scheduled) = scheduled {
            self.commit_queue_terminal_settlement(
                QueueEntryRecord {
                    message_id: scheduled.message.id.clone(),
                    agent_id: scheduled.message.agent_id.clone(),
                    priority: scheduled.message.priority.clone(),
                    status,
                    created_at: scheduled.message.created_at,
                    updated_at: self.now(),
                },
                Vec::new(),
                true,
                Some(transition),
            )
            .await?;
            Ok(())
        } else {
            self.persist_terminal_transition(transition).await
        }
    }

    pub(crate) fn run_agent_loop_deferred<'a>(
        &'a self,
        agent_id: &'a str,
        authority_class: AuthorityClass,
        effective_prompt: EffectivePrompt,
        model_selection: TurnModelSelection,
        loop_control: LoopControlOptions,
        trace_context: Option<crate::observability::TraceContext>,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<AgentLoopOutcome>> + Send + 'a>>
    {
        // Unwind the large construction frame before polling provider callbacks.
        Box::pin(
            TurnExecution {
                runtime: self,
                agent_id,
                authority_class,
                effective_prompt,
                model_selection,
                loop_control,
                persist_terminal: false,
                trace_context,
            }
            .run(),
        )
    }
}

/// Endpoint segment of a resolved route ref (`provider@endpoint/model`).
///
/// The endpoint carries the surviving billing identity when several endpoints
/// fold onto one provider id (`opencode-go` vs `opencode-go-messages`), so
/// traces record it next to `provider`. An unparsable ref yields `None`
/// instead of a guess.
fn provider_endpoint_of(model_ref: &str) -> Option<String> {
    ModelRouteRef::parse(model_ref)
        .ok()
        .map(|route| route.endpoint.as_str().to_string())
}

fn usage_attempt_outcome(
    outcome: ProviderAttemptOutcome,
) -> crate::runtime_db::usage::UsageAttemptOutcome {
    use crate::runtime_db::usage::UsageAttemptOutcome as LedgerOutcome;
    match outcome {
        ProviderAttemptOutcome::Succeeded => LedgerOutcome::Success,
        ProviderAttemptOutcome::Retrying => LedgerOutcome::FailedRetryable,
        // Retries are exhausted for this route; a later model fallback is a
        // new attempt with its own row.
        ProviderAttemptOutcome::RetriesExhausted => LedgerOutcome::FailedTerminal,
        ProviderAttemptOutcome::FailFastAborted => LedgerOutcome::Cancelled,
    }
}

/// One ledger row per attempt that actually reached a transport.
///
/// Rounds and turns never add a second row: the winning response is the last
/// attempt of the same timeline, so summing the ledger cannot double count a
/// fallback round the way summing round and attempt token totals would.
fn usage_attempt_records(
    agent_id: &str,
    turn_id: Option<&str>,
    work_item_id: Option<&str>,
    round: usize,
    trace_id: Option<&str>,
    timeline: &ProviderAttemptTimeline,
) -> Vec<crate::runtime_db::usage::UsageAttemptRecord> {
    timeline
        .attempts
        .iter()
        .map(|attempt| {
            let (provider, endpoint, model_id) = match ModelRouteRef::parse(&attempt.model_ref) {
                Ok(route) => (
                    route.provider.as_str().to_string(),
                    route.endpoint.as_str().to_string(),
                    route.model.clone(),
                ),
                // Route refs are runtime-produced; keep the row instead of
                // dropping an attempt when one cannot be re-parsed.
                Err(_) => (
                    attempt.provider.clone(),
                    "default".to_string(),
                    attempt.model_ref.clone(),
                ),
            };
            let started_at = attempt.started_at.unwrap_or_else(chrono::Utc::now);
            // A row is written once per attempt, but the id is still derived
            // from the attempt's own dispatch facts, never from a random UUID:
            // a repeated write of the same attempt must stay a no-op under
            // `INSERT OR IGNORE` instead of silently adding a second row. The
            // round is deliberately excluded because a carried attempt is
            // observed by more than one round of the same turn.
            let attempt_id = match attempt.started_at {
                Some(started_at) => format!(
                    "{}:{}:{}:{}",
                    turn_id.unwrap_or("no-turn"),
                    attempt.attempt,
                    attempt.model_ref,
                    started_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
                ),
                // A transport that never reported a start has no stable
                // identity to derive from.
                None => uuid::Uuid::new_v4().to_string(),
            };
            crate::runtime_db::usage::UsageAttemptRecord {
                agent_id: agent_id.to_string(),
                turn_id: turn_id.map(str::to_string),
                work_item_id: work_item_id.map(str::to_string),
                task_id: None,
                round_index: Some(round as u64),
                attempt_index: attempt.attempt as u64,
                attempt_id,
                started_at,
                provider,
                endpoint,
                model_id,
                model_ref: attempt.model_ref.clone(),
                transport: attempt.transport.clone(),
                service_tier: attempt.served_service_tier.clone(),
                outcome: usage_attempt_outcome(attempt.outcome),
                failure_category: attempt.failure_kind.clone(),
                token_usage: attempt.normalized_token_usage.map(|usage| {
                    crate::runtime_db::usage::UsageTokenCounts {
                        uncached_input_tokens: usage.uncached_input_tokens,
                        cache_read_tokens: usage.cache_read_tokens,
                        cache_write_tokens: usage.cache_write_tokens,
                        output_tokens: usage.output_tokens,
                        reasoning_tokens: usage.reasoning_tokens,
                    }
                }),
                trace_id: trace_id.map(str::to_string),
                span_id: None,
            }
        })
        .collect()
}

/// The attempt timeline a terminal provider round records.
///
/// A dispatch merges the attempts carried from an earlier dispatch of the same
/// round into its own result, so the merged terminal timeline already holds
/// every attempt of the round.
fn usage_ledger_terminal_timeline(
    result: &Result<(ProviderTurnResponse, Option<ProviderAttemptTimeline>)>,
) -> Option<&ProviderAttemptTimeline> {
    match result {
        Ok((_, timeline)) => timeline.as_ref(),
        Err(error) => crate::provider::provider_attempt_timeline(error),
    }
}

/// Whether the terminal timeline left the carried attempts out.
///
/// An abort propagates the runtime's control-flow error without merging the
/// probes carried by the round, so those attempts still need their own rows.
fn usage_ledger_carried_rows_are_unmerged(
    result: &Result<(ProviderTurnResponse, Option<ProviderAttemptTimeline>)>,
) -> bool {
    result
        .as_ref()
        .err()
        .is_some_and(|error| error.downcast_ref::<CurrentRunAborted>().is_some())
}

fn record_provider_round_span(
    parent: Option<&crate::observability::TraceContext>,
    agent_id: &str,
    round: usize,
    started_at: chrono::DateTime<chrono::Utc>,
    result: &Result<(ProviderTurnResponse, Option<ProviderAttemptTimeline>)>,
) {
    let Some(parent) = parent else {
        return;
    };
    let context = parent.child();
    let (response, timeline) = match result {
        Ok((response, timeline)) => (Some(response), timeline.as_ref()),
        Err(error) => (None, provider_attempt_timeline(error)),
    };
    let token_usage = timeline.and_then(|timeline| timeline.aggregated_token_usage.as_ref());
    let cache_usage = response.and_then(|response| response.cache_usage.as_ref());
    let attributes = crate::observability::TraceAttributes {
        agent_id: Some(agent_id.to_string()),
        round: Some(round as u64),
        outcome: Some(
            if result.is_ok() {
                "succeeded"
            } else {
                "failed"
            }
            .to_string(),
        ),
        input_tokens: response
            .map(|response| response.input_tokens)
            .or_else(|| token_usage.map(|usage| usage.input_tokens)),
        output_tokens: response
            .map(|response| response.output_tokens)
            .or_else(|| token_usage.map(|usage| usage.output_tokens)),
        cache_read_input_tokens: cache_usage.map(|usage| usage.read_input_tokens),
        cache_creation_input_tokens: cache_usage.map(|usage| usage.creation_input_tokens),
        provider_request_id: response.and_then(|response| response.provider_request_id.clone()),
        provider_message_id: response.and_then(|response| response.provider_message_id.clone()),
        ..Default::default()
    };
    crate::observability::record_span(
        &context,
        crate::observability::completed_span(
            "holon.provider.round",
            &context,
            Some(parent.span_id.clone()),
            started_at,
            if result.is_ok() {
                crate::observability::TraceSpanStatus::Ok
            } else {
                crate::observability::TraceSpanStatus::Error
            },
            attributes,
        ),
    );
    let Some(timeline) = timeline else {
        return;
    };
    for attempt in &timeline.attempts {
        let attempt_context = context.child();
        let cache_usage = attempt.cache_usage.as_ref();
        let token_usage = attempt.token_usage.as_ref();
        crate::observability::record_span(
            &attempt_context,
            crate::observability::completed_span_at(
                "holon.provider.attempt",
                &attempt_context,
                Some(context.span_id.clone()),
                attempt.started_at.unwrap_or(started_at),
                attempt.completed_at.unwrap_or_else(chrono::Utc::now),
                if attempt.outcome == ProviderAttemptOutcome::Succeeded {
                    crate::observability::TraceSpanStatus::Ok
                } else {
                    crate::observability::TraceSpanStatus::Error
                },
                crate::observability::TraceAttributes {
                    agent_id: Some(agent_id.to_string()),
                    provider: Some(attempt.provider.clone()),
                    model_ref: Some(attempt.model_ref.clone()),
                    provider_endpoint: provider_endpoint_of(&attempt.model_ref),
                    transport: attempt.transport.clone(),
                    served_service_tier: attempt.served_service_tier.clone(),
                    round: Some(round as u64),
                    attempt: Some(attempt.attempt as u64),
                    max_attempts: Some(attempt.max_attempts as u64),
                    outcome: Some(attempt.outcome.as_str().to_string()),
                    failure_kind: attempt.failure_kind.clone(),
                    disposition: attempt.disposition.clone(),
                    input_tokens: token_usage.map(|usage| usage.input_tokens),
                    output_tokens: token_usage.map(|usage| usage.output_tokens),
                    cache_read_input_tokens: cache_usage.map(|usage| usage.read_input_tokens),
                    cache_creation_input_tokens: cache_usage
                        .map(|usage| usage.creation_input_tokens),
                    provider_request_id: attempt.provider_request_id.clone(),
                    provider_message_id: attempt.provider_message_id.clone(),
                    provider_http_trace_id: attempt.provider_http_trace_id.clone(),
                    usage: attempt.normalized_token_usage.map(|usage| {
                        crate::observability::TraceTokenUsage {
                            uncached_input_tokens: usage.uncached_input_tokens,
                            cache_read_tokens: usage.cache_read_tokens,
                            cache_write_tokens: usage.cache_write_tokens,
                            output_tokens: usage.output_tokens,
                            reasoning_tokens: usage.reasoning_tokens,
                            semantics: crate::provider::AttemptTokenUsage::SEMANTICS.to_string(),
                        }
                    }),
                    ..Default::default()
                },
            ),
        );
        if let Some(transport) = attempt.transport_timeline.as_ref() {
            let transport_attributes = || crate::observability::TraceAttributes {
                agent_id: Some(agent_id.to_string()),
                provider: Some(attempt.provider.clone()),
                round: Some(round as u64),
                attempt: Some(attempt.attempt as u64),
                provider_request_id: attempt.provider_request_id.clone(),
                provider_message_id: attempt.provider_message_id.clone(),
                provider_http_trace_id: attempt.provider_http_trace_id.clone(),
                ..Default::default()
            };
            let http_context = attempt_context.child();
            crate::observability::record_span(
                &http_context,
                crate::observability::completed_span_at(
                    "holon.provider.http",
                    &http_context,
                    Some(attempt_context.span_id.clone()),
                    transport.request_started_at,
                    transport.response_headers_at,
                    crate::observability::TraceSpanStatus::Ok,
                    transport_attributes(),
                ),
            );
            let headers_context = attempt_context.child();
            crate::observability::record_span(
                &headers_context,
                crate::observability::completed_span_at(
                    "holon.provider.response_headers",
                    &headers_context,
                    Some(attempt_context.span_id.clone()),
                    transport.response_headers_at,
                    transport.response_headers_at,
                    crate::observability::TraceSpanStatus::Ok,
                    transport_attributes(),
                ),
            );
            if transport.streaming {
                if let Some(response_body_completed_at) = transport.response_body_completed_at {
                    let stream_context = attempt_context.child();
                    crate::observability::record_span(
                        &stream_context,
                        crate::observability::completed_span_at(
                            "holon.provider.stream",
                            &stream_context,
                            Some(attempt_context.span_id.clone()),
                            transport.response_headers_at,
                            response_body_completed_at,
                            crate::observability::TraceSpanStatus::Ok,
                            transport_attributes(),
                        ),
                    );
                }
            }
            let parse_context = attempt_context.child();
            crate::observability::record_span(
                &parse_context,
                crate::observability::completed_span_at(
                    "holon.provider.parse",
                    &parse_context,
                    Some(attempt_context.span_id.clone()),
                    transport
                        .response_body_completed_at
                        .unwrap_or(transport.response_headers_at),
                    transport.parse_completed_at,
                    crate::observability::TraceSpanStatus::Ok,
                    transport_attributes(),
                ),
            );
        }
        if let Some(backoff_ms) = attempt.backoff_ms {
            let backoff_context = attempt_context.child();
            let backoff_started_at = attempt.completed_at.unwrap_or(started_at);
            let backoff_duration =
                chrono::Duration::milliseconds(backoff_ms.min(i64::MAX as u64) as i64);
            let backoff_completed_at = backoff_started_at
                .checked_add_signed(backoff_duration)
                .unwrap_or(backoff_started_at);
            crate::observability::record_span(
                &backoff_context,
                crate::observability::TraceSpan {
                    name: "holon.provider.retry_backoff".to_string(),
                    span_id: backoff_context.span_id.clone(),
                    parent_span_id: Some(attempt_context.span_id.clone()),
                    started_at: backoff_started_at,
                    completed_at: backoff_completed_at,
                    duration_us: backoff_ms.saturating_mul(1_000),
                    status: crate::observability::TraceSpanStatus::Ok,
                    attributes: crate::observability::TraceAttributes {
                        agent_id: Some(agent_id.to_string()),
                        provider: Some(attempt.provider.clone()),
                        round: Some(round as u64),
                        attempt: Some(attempt.attempt as u64),
                        max_attempts: Some(attempt.max_attempts as u64),
                        backoff_source: attempt.backoff_source.clone(),
                        ..Default::default()
                    },
                },
            );
        }
    }
}

fn record_turn_local_span(
    parent: Option<&crate::observability::TraceContext>,
    name: &'static str,
    agent_id: &str,
    round: usize,
    started_at: chrono::DateTime<chrono::Utc>,
) {
    let Some(parent) = parent else {
        return;
    };
    let context = parent.child();
    crate::observability::record_span(
        &context,
        crate::observability::completed_span(
            name,
            &context,
            Some(parent.span_id.clone()),
            started_at,
            crate::observability::TraceSpanStatus::Ok,
            crate::observability::TraceAttributes {
                agent_id: Some(agent_id.to_string()),
                round: Some(round as u64),
                ..Default::default()
            },
        ),
    );
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod provider_span_tests;

pub(super) const TOOL_AUDIT_INPUT_STRING_LIMIT: usize = 4_096;
pub(super) const TOOL_AUDIT_INPUT_PREVIEW_LIMIT: usize = 240;
const TOOL_AUDIT_REDACTED: &str = "[REDACTED]";
const RECENT_TURNS_RETRY_LIMIT: usize = 3;
const RECENT_TURNS_RETRY_SAFETY_MARGIN_TOKENS: usize = 128;
const CONTEXT_LENGTH_RECOVERY_MAX_RETRIES: usize = 1;
const CONTEXT_LENGTH_RECOVERY_MIN_REDUCTION_TOKENS: usize = 1_024;

pub(super) fn tool_audit_input_field(call: &ToolCall) -> Option<Value> {
    if call.name == crate::tool::names::APPLY_PATCH {
        return Some(audit_large_input(&call.input));
    }
    Some(sanitize_audit_input(&call.input, None))
}

fn sanitize_audit_input(value: &Value, key: Option<&str>) -> Value {
    if key.is_some_and(is_sensitive_audit_input_key) {
        return Value::String(TOOL_AUDIT_REDACTED.into());
    }
    match value {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, value)| (key.clone(), sanitize_audit_input(value, Some(key.as_str()))))
                .collect(),
        ),
        Value::Array(values) => Value::Array(
            values
                .iter()
                .map(|value| sanitize_audit_input(value, None))
                .collect(),
        ),
        Value::String(value) => Value::String(truncate_audit_input_string(
            value,
            TOOL_AUDIT_INPUT_STRING_LIMIT,
        )),
        _ => value.clone(),
    }
}

fn audit_large_input(value: &Value) -> Value {
    let serialized = value
        .as_str()
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| value.to_string());
    let mut audit = Map::new();
    audit.insert(
        "preview".into(),
        Value::String(truncate_audit_input_string(
            &serialized,
            TOOL_AUDIT_INPUT_PREVIEW_LIMIT,
        )),
    );
    audit.insert("bytes".into(), Value::from(serialized.len() as u64));
    audit.insert(
        "truncated".into(),
        Value::Bool(serialized.chars().count() > TOOL_AUDIT_INPUT_PREVIEW_LIMIT),
    );
    Value::Object(audit)
}

fn is_sensitive_audit_input_key(key: &str) -> bool {
    let normalized = key.to_ascii_lowercase().replace(['-', ' '], "_");
    [
        "secret",
        "token",
        "api_key",
        "apikey",
        "authorization",
        "password",
        "material",
        "capability",
    ]
    .iter()
    .any(|sensitive| normalized.contains(sensitive))
}

fn truncate_audit_input_string(value: &str, max_chars: usize) -> String {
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

pub(super) fn provider_lineage_failure_text(text: &str) -> String {
    if text.trim().is_empty() {
        "provider failed".into()
    } else {
        truncate_preview(text, ROUND_TEXT_PREVIEW_LIMIT)
    }
}

pub(super) fn provider_lineage_operator_message(
    fallback_ref: &str,
    side_effect_boundary_crossed: bool,
    failure: &str,
) -> String {
    let queued = if side_effect_boundary_crossed {
        "Queued recovery turn"
    } else {
        "Queued fallback turn"
    };
    let stopped = if side_effect_boundary_crossed {
        "current turn stopped after the active provider lineage failed"
    } else {
        "current turn stopped before provider output was accepted"
    };
    format!("{queued} on {fallback_ref}; {stopped}: {failure}.")
}

pub(super) fn provider_recovery_delay_ms(fallback_attempt: usize, seed: &str) -> u64 {
    let exponent = u32::try_from(fallback_attempt).unwrap_or(u32::MAX).min(16);
    let multiplier = 1_u64.checked_shl(exponent).unwrap_or(u64::MAX);
    let backoff = PROVIDER_RECOVERY_BASE_BACKOFF_MS
        .saturating_mul(multiplier)
        .min(PROVIDER_RECOVERY_MAX_BACKOFF_MS);
    let digest = Sha256::digest(seed.as_bytes());
    let jitter_seed = u64::from_le_bytes(
        digest[..8]
            .try_into()
            .expect("sha256 digest prefix has eight bytes"),
    );
    let jitter_window = (backoff / 4).max(1);
    backoff
        .saturating_add(jitter_seed % jitter_window)
        .min(PROVIDER_RECOVERY_MAX_BACKOFF_MS)
}

pub(super) struct TurnExecution<'a> {
    pub(super) runtime: &'a RuntimeHandle,
    pub(super) agent_id: &'a str,
    pub(super) authority_class: AuthorityClass,
    pub(super) effective_prompt: EffectivePrompt,
    pub(super) model_selection: TurnModelSelection,
    pub(super) loop_control: LoopControlOptions,
    pub(super) persist_terminal: bool,
    pub(super) trace_context: Option<crate::observability::TraceContext>,
}

// Response processing never owns the turn's pending settlement state. Returning
// Continue ends this borrow before the next provider request is built.
struct ProviderResponseState<'a> {
    completed_rounds: &'a mut Vec<TurnRoundRecord>,
    sleep_duration_ms: &'a mut Option<u64>,
    completed_work_item_this_turn: &'a mut bool,
    prepared_work_item_completion: &'a mut Option<Box<crate::runtime::PreparedWorkItemCompletion>>,
    prepared_wait_for: &'a mut Option<Box<crate::runtime::PreparedWaitForSettlement>>,
    pending_completion_report: &'a mut Option<PendingCompletionReport>,
    pending_wait_report: &'a mut Option<PendingWaitReport>,
    truncated_text_history: &'a mut Vec<String>,
    truncated_citation_history: &'a mut Vec<Citation>,
    last_assistant_message: &'a mut Option<String>,
    last_assistant_citations: &'a mut Vec<Citation>,
    last_assistant_round_id: &'a mut Option<String>,
    max_output_recovery_count: &'a mut usize,
    active_compaction_cut: &'a ActiveCompactionCut,
}

struct ProviderResponseContext<'a> {
    agent_id: &'a str,
    authority_class: &'a AuthorityClass,
    effective_prompt: &'a EffectivePrompt,
    available_tools: &'a [ToolSpec],
    allowed_tool_names: &'a HashSet<String>,
    loop_control: &'a LoopControlOptions,
    persist_terminal: bool,
    trace_context: &'a Option<crate::observability::TraceContext>,
    decision_tool_calls: &'a Arc<AtomicUsize>,
    tool_output_budget_estimated_tokens: usize,
    round: usize,
    turn_started_at: Instant,
    provider_round_started: Instant,
    inference_time: String,
    reselected_attempts: bool,
}

enum ProviderResponseControl {
    Continue,
    Terminal(AgentLoopOutcome),
}

impl RuntimeHandle {
    #[inline(never)]
    fn rematerialize_reselected_turn_model<'a>(
        &'a self,
        agent_id: &'a str,
        model: &'a ModelRouteRef,
    ) -> std::pin::Pin<
        Box<
            impl std::future::Future<Output = Result<Arc<crate::runtime::PreparedAgentModelState>>>
                + Send
                + 'a,
        >,
    > {
        Box::pin(async move {
            let state = self.capture_committed_state().await?;
            let config = self.inner.config_snapshot.load();
            let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
                agent_id: agent_id.to_owned(),
                identity_incarnation: self.inner.identity_incarnation,
            };
            crate::runtime::prepare_agent_model_state_for_turn(
                &config.model_catalog,
                &config.base_context_config,
                &state,
                Some(model),
                &scope,
            )
        })
    }

    #[inline(never)]
    fn process_provider_response<'a>(
        &'a self,
        context: ProviderResponseContext<'a>,
        state: ProviderResponseState<'a>,
        provider_round: ProviderRoundSuccess,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<ProviderResponseControl>> + Send + 'a>,
    > {
        // Build and poll the response/tool phase independently of run_inner's
        // provider request state. No task or scheduling boundary is introduced.
        Box::pin(async move {
            let runtime = self;
            let ProviderResponseContext {
                agent_id,
                authority_class,
                effective_prompt,
                available_tools,
                allowed_tool_names,
                loop_control,
                persist_terminal,
                trace_context,
                decision_tool_calls,
                tool_output_budget_estimated_tokens,
                round,
                turn_started_at,
                provider_round_started,
                inference_time,
                reselected_attempts,
            } = context;
            let ProviderResponseState {
                completed_rounds,
                sleep_duration_ms,
                completed_work_item_this_turn,
                prepared_work_item_completion,
                prepared_wait_for,
                pending_completion_report,
                pending_wait_report,
                truncated_text_history,
                truncated_citation_history,
                last_assistant_message,
                last_assistant_citations,
                last_assistant_round_id,
                max_output_recovery_count,
                active_compaction_cut,
            } = state;
            let (
                response,
                attempt_timeline,
                context_management,
                context_build_ms,
                provider_started_at,
                provider_completed_at,
                provider_round_ms,
                turn_local_compaction,
            ) = provider_round;
            if reselected_attempts {
                if let Some(timeline) = attempt_timeline.as_ref() {
                    runtime
                        .append_provider_attempt_failure_events(agent_id, round, timeline)
                        .await?;
                }
            }
            let stop_reason = response.stop_reason.clone();
            let cache_usage = response.cache_usage.clone();
            let request_diagnostics = response.request_diagnostics.clone();
            let model_attempt_state = provider_attempt_model_state(attempt_timeline.as_ref());

            let (turn_index, run_id, round_work_item_id, turn_id) = {
                let mut guard = runtime.begin_mutation().await?;
                guard.state.total_input_tokens += response.input_tokens;
                guard.state.total_output_tokens += response.output_tokens;
                guard.state.total_model_rounds += 1;
                guard.state.last_turn_token_usage = Some(TokenUsage::new(
                    response.input_tokens,
                    response.output_tokens,
                ));
                guard.state.last_requested_model = model_attempt_state.requested_model.clone();
                guard.state.last_active_model = model_attempt_state.active_model.clone();
                guard.persist_state(&runtime.inner.storage).await?;
                (
                    guard.state.turn_index,
                    guard.state.current_run_id.clone(),
                    guard
                        .state
                        .current_turn_work_item_id
                        .clone()
                        .or_else(|| guard.state.current_work_item_id.clone()),
                    guard.state.current_turn_id.clone(),
                )
            };

            super::round_admission::admit_provider_round(round, &response.blocks)
                .map_err(anyhow::Error::new)?;
            let assistant_blocks = response.blocks.clone();
            let round_purpose = AssistantRoundPurpose::AgentResponse;
            let mut tool_calls = Vec::new();
            let mut text_blocks = Vec::new();
            let mut citation_blocks = Vec::<Citation>::new();
            let mut thinking_block_count = 0usize;

            for block in &assistant_blocks {
                match block {
                    ModelBlock::Text { text } => {
                        if !text.trim().is_empty() {
                            text_blocks.push(text.clone());
                        }
                    }
                    ModelBlock::ToolUse {
                        id, name, input, ..
                    } => {
                        tool_calls.push(ToolCall {
                            id: id.clone(),
                            name: name.clone(),
                            input: input.clone(),
                        });
                    }
                    ModelBlock::Citations { citations } => {
                        extend_unique_citations(&mut citation_blocks, citations.iter().cloned());
                    }
                    ModelBlock::Thinking { .. }
                    | ModelBlock::ReasoningText { .. }
                    | ModelBlock::RedactedThinking { .. } => {
                        thinking_block_count += 1;
                    }
                    ModelBlock::ProviderToolUse { .. } | ModelBlock::ProviderToolResult { .. } => {}
                }
            }

            let visible_text_blocks = visible_assistant_text_blocks(&text_blocks);
            let combined_text = visible_text_blocks.join("\n\n");
            let current_round_has_assistant_text = !combined_text.is_empty();
            let empty_length_truncation = is_empty_length_truncation(
                round_purpose,
                stop_reason.as_deref(),
                current_round_has_assistant_text,
                !tool_calls.is_empty(),
            );
            let output_limit_recovery = tool_calls.is_empty()
                && (is_max_output_stop_reason(stop_reason.as_deref()) || empty_length_truncation);

            crate::diagnostics::record_turn_provider_round(provider_round_started.elapsed());
            crate::diagnostics::record_provider_round_total(provider_round_started.elapsed());
            let completed_round_assistant_blocks = assistant_blocks.clone();
            let only_legacy_sleep_tool_calls = !tool_calls.is_empty()
                && tool_calls
                    .iter()
                    .all(|call| call.name == crate::tool::names::SLEEP);
            let legacy_sleep_duration_ms = if only_legacy_sleep_tool_calls {
                tool_calls
                    .iter()
                    .filter_map(|call| call.input.get("duration_ms").and_then(Value::as_u64))
                    .filter(|duration| *duration > 0)
                    .last()
            } else {
                None
            };
            if round_purpose == AssistantRoundPurpose::AgentResponse {
                let (aggregated_text, aggregated_citations) = aggregate_continuation_segment(
                    truncated_text_history,
                    truncated_citation_history,
                    &visible_text_blocks,
                    &citation_blocks,
                );
                if !aggregated_text.is_empty() {
                    *last_assistant_message = Some(aggregated_text);
                    *last_assistant_citations = aggregated_citations;
                } else if !truncated_text_history.is_empty() {
                    // If current round has no text, preserve text history from previous rounds.
                    let history_text =
                        visible_assistant_text_blocks(&truncated_text_history).join("\n\n");
                    if !history_text.is_empty() {
                        *last_assistant_message = Some(history_text);
                        *last_assistant_citations = truncated_citation_history.clone();
                    }
                }
            }
            let token_usage = TokenUsage::new(response.input_tokens, response.output_tokens);
            let request_input_budget = context_management.get("request_input_budget");
            let projected_input_tokens = request_input_budget
                .and_then(|budget| budget.get("projection_estimated_input_tokens"))
                .and_then(Value::as_u64);
            let calibrated_input_tokens = request_input_budget
                .and_then(|budget| budget.get("calibrated_projection_estimated_input_tokens"))
                .and_then(Value::as_u64);
            let calibration_active = request_input_budget
                .and_then(|budget| budget.get("calibration_source"))
                .and_then(Value::as_str)
                == Some("previous_actual_input");
            // Report the raw weighted projection estimate on uncalibrated rounds
            // (without the provider-side conservative text margin) so telemetry
            // compares directly against provider-reported `input_tokens`; once
            // calibrated from a prior round's actual `input_tokens`, report the
            // calibrated estimate alongside `estimation_scale_factor`.
            let estimated_input_tokens = if calibration_active {
                calibrated_input_tokens.or(projected_input_tokens)
            } else {
                projected_input_tokens.or(calibrated_input_tokens)
            };
            let estimation_scale_factor = if calibration_active {
                match (calibrated_input_tokens, projected_input_tokens) {
                    (Some(calibrated), Some(projected)) if projected > 0 => {
                        Some(((calibrated as f64 / projected as f64) * 10_000.0).round() / 10_000.0)
                    }
                    _ => None,
                }
            } else {
                None
            };

            runtime.append_original_audit_event(AuditEvent::legacy(
                "provider_round_completed",
                serde_json::json!({
                    "agent_id": agent_id,
                    "turn_index": turn_index,
                    "run_id": run_id,
                    "round": round,
                    "round_purpose": round_purpose.as_str(),
                    "visibility": "operator_visible",
                    "work_item_id": round_work_item_id.clone(),
                    "stop_reason": stop_reason,
                    "context_build_ms": context_build_ms,
                    "provider_round_ms": provider_round_ms,
                    "provider_started_at": provider_started_at,
                    "provider_completed_at": provider_completed_at,
                    "input_tokens": response.input_tokens,
                    "output_tokens": response.output_tokens,
                    "estimated_input_tokens": estimated_input_tokens,
                    "estimation_scale_factor": estimation_scale_factor,
                    "token_usage": token_usage,
                    "provider_message_id": response.provider_message_id,
                    "provider_request_id": response.provider_request_id,
                    "tool_call_count": tool_calls.len(),
                    "tool_names": tool_calls.iter().map(|call| call.name.clone()).collect::<Vec<_>>(),
                    "text_block_count": text_blocks.len(),
                    "text_char_count": combined_text.chars().count(),
                    "only_sleep_tools": only_legacy_sleep_tool_calls,
                    "provider_cache_usage": cache_usage,
                    "prompt_cache_key": effective_prompt.cache_identity.prompt_cache_key.clone(),
                    "context_fingerprint": effective_prompt.cache_identity.context_fingerprint.clone(),
                    "compression_epoch": effective_prompt.cache_identity.compression_epoch,
                    "requested_model": model_attempt_state.requested_model.clone(),
                    "active_model": model_attempt_state.active_model.clone(),
                    "fallback_active": model_attempt_state.fallback_active,
                    "context_management": context_management,
                    "turn_local_compaction": turn_local_compaction,
                    "provider_request_diagnostics": request_diagnostics.clone(),
                    "provider_attempt_timeline": attempt_timeline,
                }),
            )).await?;
            let assistant_round_transcript_entry = TranscriptEntry {
                stop_reason: stop_reason.clone(),
                input_tokens: Some(response.input_tokens),
                output_tokens: Some(response.output_tokens),
                ..TranscriptEntry::new(
                    agent_id.to_string(),
                    TranscriptEntryKind::AssistantRound,
                    Some(round),
                    None,
                    serde_json::json!({
                        "blocks": &completed_round_assistant_blocks,
                        "turn_id": turn_id.clone(),
                        "round_purpose": round_purpose.as_str(),
                        "visibility": "operator_visible",
                        "work_item_id": round_work_item_id.clone(),
                        "token_usage": token_usage,
                        "provider_cache_usage": cache_usage,
                        "prompt_cache_key": effective_prompt.cache_identity.prompt_cache_key.clone(),
                        "context_fingerprint": effective_prompt.cache_identity.context_fingerprint.clone(),
                        "compression_epoch": effective_prompt.cache_identity.compression_epoch,
                        "requested_model": model_attempt_state.requested_model,
                        "active_model": model_attempt_state.active_model,
                        "fallback_active": model_attempt_state.fallback_active,
                        "context_management": context_management,
                        "provider_request_diagnostics": request_diagnostics,
                        "provider_attempt_timeline": attempt_timeline,
                    }),
                )
            };
            let assistant_round_id = assistant_round_transcript_entry.id.clone();
            runtime
                .persist_transcript_evidence(&assistant_round_transcript_entry)
                .await?;
            if current_round_has_assistant_text {
                *last_assistant_round_id = Some(assistant_round_id.clone());
            }
            runtime.append_original_audit_event(AuditEvent::legacy(
                "assistant_round_recorded",
                serde_json::json!({
                    "assistant_round_id": assistant_round_id,
                    "agent_id": agent_id,
                    "turn_index": turn_index,
                    "run_id": run_id,
                    "round": round,
                    "round_purpose": round_purpose.as_str(),
                    "visibility": "operator_visible",
                    "work_item_id": round_work_item_id.clone(),
                    "stop_reason": stop_reason,
                    "text_block_count": text_blocks.len(),
                    "text_char_count": combined_text.chars().count(),
                    "tool_call_count": tool_calls.len(),
                    "tool_names": tool_calls.iter().map(|call| call.name.clone()).collect::<Vec<_>>(),
                    "has_text": !combined_text.is_empty(),
                    "has_tool_calls": !tool_calls.is_empty(),
                    "thinking_block_count": thinking_block_count,
                    "has_thinking": thinking_block_count > 0,
                }),
            )).await?;

            if (pending_wait_report.is_some() || pending_completion_report.is_some())
                && output_limit_recovery
            {
                runtime
                    .append_original_audit_event(AuditEvent::legacy(
                        "text_only_round_observed",
                        serde_json::json!({
                            "agent_id": agent_id,
                            "turn_index": turn_index,
                            "run_id": run_id,
                            "round": round,
                            "round_purpose": round_purpose.as_str(),
                            "visibility": "operator_visible",
                            "stop_reason": stop_reason,
                            "has_text": !combined_text.is_empty(),
                            "text_preview": if combined_text.is_empty() {
                                None::<String>
                            } else {
                                Some(truncate_preview(&combined_text, ROUND_TEXT_PREVIEW_LIMIT))
                            },
                            "triggered_recovery": true,
                            "recovery_attempt": (*max_output_recovery_count),
                        }),
                    ))
                    .await?;
                if (*max_output_recovery_count) < MAX_OUTPUT_RECOVERY_ATTEMPTS {
                    if round_purpose == AssistantRoundPurpose::AgentResponse
                        && !combined_text.is_empty()
                    {
                        truncated_text_history.push(combined_text.clone());
                        extend_unique_citations(
                            truncated_citation_history,
                            citation_blocks.iter().cloned(),
                        );
                    }
                    (*max_output_recovery_count) += 1;
                    let continuation_text =
                        "Output token limit hit. Continue exactly where you left off. Do not restart from the top, repeat analysis, or re-read context already provided. Finish the remaining report directly.".to_string();
                    completed_rounds.push(TurnRoundRecord {
                        inference_time: Some(inference_time.clone()),
                        round,
                        estimated_tokens: build_round_estimated_tokens_with_controls(
                            &completed_round_assistant_blocks,
                            &[],
                            &[],
                            std::slice::from_ref(&continuation_text),
                        ),
                        assistant_blocks: completed_round_assistant_blocks,
                        text_blocks,
                        tool_calls: Vec::new(),
                        tool_results: Vec::new(),
                        tool_result_envelopes: Vec::new(),
                        follow_up_user_texts: Vec::new(),
                        runtime_control_texts: vec![continuation_text.clone()],
                        output_limit_recovery_continuation: true,
                    });
                    runtime
                        .persist_transcript_evidence(&TranscriptEntry::new(
                            agent_id.to_string(),
                            TranscriptEntryKind::ContinuationPrompt,
                            Some(round),
                            None,
                            serde_json::json!({
                                "text": continuation_text,
                                "reason": "max_output_tokens",
                            }),
                        ))
                        .await?;
                    runtime
                        .append_original_audit_event(AuditEvent::legacy(
                            "max_output_tokens_recovery",
                            serde_json::json!({
                                "agent_id": agent_id,
                                "attempt": (*max_output_recovery_count),
                                "stop_reason": stop_reason,
                                "input_tokens": response.input_tokens,
                                "output_tokens": response.output_tokens,
                                "token_usage": token_usage,
                            }),
                        ))
                        .await?;
                    return Ok(ProviderResponseControl::Continue);
                }

                // Output-limit recovery is exhausted while a deferred WaitFor or
                // CompleteWorkItem report is pending: refuse to commit empty or
                // partial fragments as a completed/waiting report, mark the
                // original deferred tool execution Interrupted once, and abort
                // with a Failure Brief.
                let has_partial_report_text =
                    current_round_has_assistant_text || !truncated_text_history.is_empty();
                clear_report_continuation_history(
                    truncated_text_history,
                    truncated_citation_history,
                );
                let _ = prepared_work_item_completion.take();
                let _ = prepared_wait_for.take();
                let completed_at = Utc::now();
                let mut terminal_tool_executions = Vec::new();
                if let Some(mut pending) = pending_wait_report.take() {
                    pending.tool_execution.status = ToolExecutionStatus::Interrupted;
                    pending.tool_execution.completed_at = Some(completed_at);
                    pending.tool_execution.duration_ms = completed_at
                        .signed_duration_since(pending.tool_execution.created_at)
                        .num_milliseconds()
                        .max(0) as u64;
                    pending.tool_execution.summary =
                        "Interrupted: wait report output recovery exhausted".into();
                    pending.tool_execution.output = serde_json::json!({
                        "disposition": "interrupted",
                        "reason": "max_output_tokens_recovery_exhausted",
                        "tool_call_id": pending.request_tool_call_id,
                    });
                    terminal_tool_executions.push(pending.tool_execution);
                }
                if let Some(mut pending) = pending_completion_report.take() {
                    pending.tool_execution.status = ToolExecutionStatus::Interrupted;
                    pending.tool_execution.completed_at = Some(completed_at);
                    pending.tool_execution.duration_ms = completed_at
                        .signed_duration_since(pending.tool_execution.created_at)
                        .num_milliseconds()
                        .max(0) as u64;
                    pending.tool_execution.summary =
                        "Interrupted: completion report output recovery exhausted".into();
                    pending.tool_execution.output = serde_json::json!({
                        "disposition": "interrupted",
                        "reason": "max_output_tokens_recovery_exhausted",
                        "completion_request_id": pending.request_id,
                    });
                    terminal_tool_executions.push(pending.tool_execution);
                }
                let stop_reason_label = stop_reason.as_deref().unwrap_or("output_limit");
                let failure_text = if has_partial_report_text {
                    format!(
                        "Turn stopped because the provider response was truncated ({stop_reason_label}) and output recovery was exhausted before completing the pending final report."
                    )
                } else {
                    format!(
                        "Turn stopped because the provider response was truncated ({stop_reason_label}) with no visible output and output recovery was exhausted before producing deliverable text."
                    )
                };
                runtime
                    .append_original_audit_event(AuditEvent::legacy(
                        "max_output_tokens_recovery_exhausted",
                        serde_json::json!({
                            "agent_id": agent_id,
                            "attempts": (*max_output_recovery_count),
                            "stop_reason": stop_reason,
                            "input_tokens": response.input_tokens,
                            "output_tokens": response.output_tokens,
                            "token_usage": token_usage,
                        }),
                    ))
                    .await?;
                let terminal = runtime
                    .persist_turn_terminal_record_with_tool_executions(
                        TurnTerminalKind::Aborted,
                        Some(failure_text.clone()),
                        None,
                        turn_started_at.elapsed().as_millis() as u64,
                        None,
                        persist_terminal,
                        terminal_tool_executions.clone(),
                    )
                    .await?;
                return Ok(ProviderResponseControl::Terminal(AgentLoopOutcome {
                    final_text: failure_text,
                    final_citations: Vec::new(),
                    final_text_source_assistant_round_id: None,
                    turn_index: terminal.turn_index,
                    terminal,
                    should_sleep: false,
                    sleep_duration_ms: None,
                    allow_sleep_runnable_work_override: false,
                    terminal_kind: TurnTerminalKind::Aborted,
                    prepared_work_item_completion: None,
                    prepared_wait_for: None,
                    provider_recovery_message: None,
                    terminal_tool_executions,
                }));
            }

            let mut pending_wait_report_error: Option<(
                String,
                crate::tool::ToolResult,
                ToolExecutionRecord,
            )> = None;
            if let Some(mut pending) = pending_wait_report.take() {
                let disallowed_report_tool = tool_calls
                    .iter()
                    .any(|call| !report_tool_allowed(&call.name));
                if disallowed_report_tool
                    || (round_purpose == AssistantRoundPurpose::AgentResponse
                        && tool_calls.is_empty()
                        && combined_text.trim().is_empty())
                {
                    clear_report_continuation_history(
                        truncated_text_history,
                        truncated_citation_history,
                    );
                    if !pending.corrective_retry_attempted {
                        pending.corrective_retry_attempted = true;
                        let continuation_text = "Final wait report expected. Finish any remaining authorized cleanup or verification with the available tools, then reply with non-empty operator-facing final text. Do not call WaitFor, CompleteWorkItem, PickWorkItem, or Sleep while this report is pending.".to_string();
                        let corrective_blocks =
                            corrective_replay_blocks(&completed_round_assistant_blocks);
                        completed_rounds.push(TurnRoundRecord {
                            inference_time: Some(inference_time.clone()),
                            round,
                            estimated_tokens: build_round_estimated_tokens_with_controls(
                                &corrective_blocks,
                                &[],
                                &[],
                                std::slice::from_ref(&continuation_text),
                            ),
                            assistant_blocks: corrective_blocks,
                            text_blocks,
                            tool_calls: Vec::new(),
                            tool_results: Vec::new(),
                            tool_result_envelopes: Vec::new(),
                            follow_up_user_texts: Vec::new(),
                            runtime_control_texts: vec![continuation_text.clone()],
                            output_limit_recovery_continuation: false,
                        });
                        runtime
                            .persist_transcript_evidence(&TranscriptEntry::new(
                                agent_id.to_string(),
                                TranscriptEntryKind::ContinuationPrompt,
                                Some(round),
                                None,
                                serde_json::json!({
                                    "text": continuation_text,
                                    "reason": "wait_report_corrective_retry",
                                }),
                            ))
                            .await?;
                        *pending_wait_report = Some(pending);
                        return Ok(ProviderResponseControl::Continue);
                    }
                    anyhow::bail!("wait final report protocol abandoned after corrective retry");
                }

                if !tool_calls.is_empty() || round_purpose != AssistantRoundPurpose::AgentResponse {
                    // Private checkpoints cannot bind the operator-facing report.
                    *pending_wait_report = Some(pending);
                } else {
                    let args = crate::tool::tools::wait_for::parse_wait_for_args(&pending.input)?;
                    let mut result = crate::tool::tools::wait_for::prepare_settlement(
                        runtime,
                        agent_id,
                        &authority_class,
                        args,
                    )
                    .await?;
                    if result.is_error() {
                        let error = result.tool_error().cloned().ok_or_else(|| {
                            anyhow::anyhow!("wait report error missing tool error")
                        })?;
                        let completed_at = Utc::now();
                        let mut failed_record = pending.tool_execution;
                        failed_record.completed_at = Some(completed_at);
                        failed_record.duration_ms = completed_at
                            .signed_duration_since(failed_record.created_at)
                            .num_milliseconds()
                            .max(0) as u64;
                        failed_record.status = ToolExecutionStatus::Error;
                        failed_record.output = serde_json::json!({
                            "error": error.render(),
                            "tool_error": &error,
                        });
                        failed_record.summary = format!("Failed: {}", failed_record.tool_name);
                        runtime
                            .persist_tool_execution_evidence(&failed_record)
                            .await?;
                        runtime
                            .append_original_audit_event(AuditEvent::legacy(
                                "wait_report_request_failed",
                                serde_json::json!({
                                    "agent_id": agent_id,
                                    "tool_call_id": pending.request_tool_call_id,
                                    "tool_execution_id": failed_record.id,
                                    "round": round,
                                    "error_kind": error.kind,
                                    "tool_error": error,
                                }),
                            ))
                            .await?;
                        pending_wait_report_error =
                            Some((pending.request_tool_call_id, result, failed_record));
                        clear_report_continuation_history(
                            truncated_text_history,
                            truncated_citation_history,
                        );
                    } else {
                        let mut success_record = pending.tool_execution;
                        let completed_at = Utc::now();
                        success_record.completed_at = Some(completed_at);
                        success_record.duration_ms = completed_at
                            .signed_duration_since(success_record.created_at)
                            .num_milliseconds()
                            .max(0) as u64;
                        success_record.status = ToolExecutionStatus::Success;
                        success_record.output = serde_json::json!({
                            "envelope": result.envelope,
                            "is_error": false,
                            "should_sleep": result.should_sleep,
                            "sleep_duration_ms": result.sleep_duration_ms,
                            "error": null,
                        });
                        success_record.summary =
                            crate::tool::summary::tool_result_summary(&result.envelope);
                        if let Some(mut prepared) = result.runtime_state.prepared_wait_for.take() {
                            prepared.tool_execution = Some(success_record.clone());
                            prepared.command.audit_events.push(AuditEvent::legacy(
                                "wait_report_request_completed",
                                serde_json::json!({
                                    "agent_id": agent_id,
                                    "report_assistant_round_id": assistant_round_id,
                                    "source": "followup_final_text",
                                }),
                            ));
                            *prepared_wait_for = Some(prepared);
                        } else {
                            runtime
                                .persist_tool_execution_evidence(&success_record)
                                .await?;
                        }
                        if !result.should_sleep {
                            clear_report_continuation_history(
                                truncated_text_history,
                                truncated_citation_history,
                            );
                            // The task result may have been consumed or claimed while
                            // the report was being written. Resume with the new receipt,
                            // not the obsolete deferred-report instruction.
                            let result_content =
                                crate::tool::tools::render_tool_result_for_model(&result)?;
                            let continuation_text = format!(
                                "The previous WaitFor final report request now resolves as \
                                 {result_content}. No wait was registered and no waiting report \
                                 was published. Continue the current turn; the pending-report \
                             terminal intent has been cleared."
                            );
                            runtime
                                .persist_transcript_evidence(&TranscriptEntry::new(
                                    agent_id.to_string(),
                                    TranscriptEntryKind::ContinuationPrompt,
                                    Some(round),
                                    None,
                                    serde_json::json!({
                                        "text": continuation_text,
                                        "reason": "wait_report_continue_turn",
                                    }),
                                ))
                                .await?;
                            completed_rounds.push(TurnRoundRecord {
                                inference_time: Some(inference_time.clone()),
                                round,
                                estimated_tokens: build_round_estimated_tokens_with_controls(
                                    &completed_round_assistant_blocks,
                                    &[],
                                    &[],
                                    std::slice::from_ref(&continuation_text),
                                ),
                                assistant_blocks: completed_round_assistant_blocks,
                                text_blocks,
                                tool_calls: Vec::new(),
                                tool_results: Vec::new(),
                                tool_result_envelopes: Vec::new(),
                                follow_up_user_texts: Vec::new(),
                                runtime_control_texts: vec![continuation_text],
                                output_limit_recovery_continuation: false,
                            });
                            return Ok(ProviderResponseControl::Continue);
                        }
                        let state = runtime.capture_committed_state().await?;
                        let (final_text, final_citations) = aggregate_continuation_segment(
                            truncated_text_history,
                            truncated_citation_history,
                            &visible_text_blocks,
                            &citation_blocks,
                        );
                        clear_report_continuation_history(
                            truncated_text_history,
                            truncated_citation_history,
                        );
                        let atomic_wait_settlement = prepared_wait_for.is_some();
                        let terminal = TurnTerminalRecord {
                            turn_id: state
                                .current_turn_id
                                .clone()
                                .filter(|turn_id| !turn_id.trim().is_empty())
                                .unwrap_or_else(crate::ids::turn_id),
                            turn_index,
                            kind: TurnTerminalKind::Completed,
                            reason: None,
                            last_assistant_message: Some(final_text.clone()),
                            no_brief_reason: None,
                            checkpoint: None,
                            completed_at: runtime.now(),
                            duration_ms: turn_started_at.elapsed().as_millis() as u64,
                        };
                        return Ok(ProviderResponseControl::Terminal(AgentLoopOutcome {
                            final_text,
                            final_citations,
                            final_text_source_assistant_round_id: Some(assistant_round_id),
                            turn_index,
                            terminal,
                            should_sleep: true,
                            sleep_duration_ms: result.sleep_duration_ms,
                            allow_sleep_runnable_work_override: true,
                            terminal_kind: TurnTerminalKind::Completed,
                            prepared_work_item_completion: None,
                            prepared_wait_for: prepared_wait_for.take(),
                            provider_recovery_message: None,
                            terminal_tool_executions: if atomic_wait_settlement {
                                Vec::new()
                            } else {
                                vec![success_record]
                            },
                        }));
                    }
                }
            }

            if let Some(mut pending) = pending_completion_report.take() {
                let disallowed_report_tool = tool_calls
                    .iter()
                    .any(|call| !report_tool_allowed(&call.name));
                if disallowed_report_tool
                    || (round_purpose == AssistantRoundPurpose::AgentResponse
                        && tool_calls.is_empty()
                        && combined_text.trim().is_empty())
                {
                    clear_report_continuation_history(
                        truncated_text_history,
                        truncated_citation_history,
                    );
                    let reason = if disallowed_report_tool {
                        "tool_call_not_allowed"
                    } else {
                        "empty_completion_report"
                    };
                    if !pending.corrective_retry_attempted {
                        pending.corrective_retry_attempted = true;
                        let continuation_text = "Completion report expected. Finish any remaining authorized cleanup or verification with the available tools, then reply with the final operator-facing completion report. Do not call CompleteWorkItem, WaitFor, PickWorkItem, or Sleep while this report is pending.".to_string();
                        let corrective_blocks =
                            corrective_replay_blocks(&completed_round_assistant_blocks);
                        completed_rounds.push(TurnRoundRecord {
                            inference_time: Some(inference_time.clone()),
                            round,
                            estimated_tokens: build_round_estimated_tokens_with_controls(
                                &corrective_blocks,
                                &[],
                                &[],
                                std::slice::from_ref(&continuation_text),
                            ),
                            assistant_blocks: corrective_blocks,
                            text_blocks,
                            tool_calls: Vec::new(),
                            tool_results: Vec::new(),
                            tool_result_envelopes: Vec::new(),
                            follow_up_user_texts: Vec::new(),
                            runtime_control_texts: vec![continuation_text.clone()],
                            output_limit_recovery_continuation: false,
                        });
                        runtime
                            .persist_transcript_evidence(&TranscriptEntry::new(
                                agent_id.to_string(),
                                TranscriptEntryKind::ContinuationPrompt,
                                Some(round),
                                None,
                                serde_json::json!({
                                    "text": continuation_text,
                                    "reason": "completion_report_expected",
                                    "completion_request_id": pending.request_id,
                                }),
                            ))
                            .await?;
                        runtime
                            .append_original_audit_event(AuditEvent::legacy(
                                "completion_report_request_corrective_retry",
                                serde_json::json!({
                                    "agent_id": agent_id,
                                    "completion_request_id": pending.request_id,
                                    "work_item_id": pending.work_item_id,
                                    "reason": reason,
                                }),
                            ))
                            .await?;
                        *pending_completion_report = Some(pending);
                        return Ok(ProviderResponseControl::Continue);
                    }
                    runtime
                        .append_original_audit_event(AuditEvent::legacy(
                            "completion_report_request_abandoned",
                            serde_json::json!({
                                "agent_id": agent_id,
                                "completion_request_id": pending.request_id,
                                "work_item_id": pending.work_item_id,
                                "reason": reason,
                            }),
                        ))
                        .await?;
                    return runtime
                        .interrupt_completion_report_protocol(
                            &mut pending,
                            "report_protocol_abandoned",
                            "Interrupted: completion report protocol abandoned",
                            last_assistant_message.clone(),
                            last_assistant_citations.clone(),
                            last_assistant_round_id.clone(),
                            turn_started_at.elapsed().as_millis() as u64,
                            persist_terminal,
                        )
                        .await
                        .map(ProviderResponseControl::Terminal);
                }

                if !tool_calls.is_empty() || round_purpose != AssistantRoundPurpose::AgentResponse {
                    *pending_completion_report = Some(pending);
                    // Cleanup tools and private checkpoints preserve the intent
                    // until an agent response binds the final report.
                } else {
                    let (invalidation_reason, current_turn_id) = {
                        let mut request =
                            crate::runtime::resident_work::WorkCaptureRequest::current();
                        request.include_live = false;
                        request.nonopen_limit = 0;
                        request.mandatory_roots.insert(
                            crate::runtime::resident_work::WorkKey::new(
                                crate::runtime::resident_work::WorkFamily::Work,
                                &pending.work_item_id,
                            ),
                        );
                        let read = runtime.capture_work_read(&request).await?;
                        let current = read.work.work_item(&pending.work_item_id)?;
                        let reason = if read.state.current_execution_binding.as_ref()
                            != Some(&pending.execution_binding)
                        {
                            Some("execution_binding_changed")
                        } else if current.is_none() {
                            Some("work_item_missing")
                        } else if current.is_some_and(|current| {
                            current.revision != pending.expected_work_revision
                        }) {
                            Some("work_item_revision_changed")
                        } else {
                            None
                        };
                        (reason, read.state.current_turn_id.clone())
                    };
                    if let Some(reason) = invalidation_reason {
                        runtime
                            .append_original_audit_event(AuditEvent::legacy(
                                "completion_report_request_invalidated",
                                serde_json::json!({
                                    "agent_id": agent_id,
                                    "completion_request_id": pending.request_id,
                                    "work_item_id": pending.work_item_id,
                                    "reason": reason,
                                }),
                            ))
                            .await?;
                        return runtime
                            .interrupt_completion_report_protocol(
                                &mut pending,
                                reason,
                                "Interrupted: completion report binding invalidated",
                                last_assistant_message.clone(),
                                last_assistant_citations.clone(),
                                last_assistant_round_id.clone(),
                                turn_started_at.elapsed().as_millis() as u64,
                                persist_terminal,
                            )
                            .await
                            .map(ProviderResponseControl::Terminal);
                    }
                    let (report_text, report_citations) = aggregate_continuation_segment(
                        truncated_text_history,
                        truncated_citation_history,
                        &visible_text_blocks,
                        &citation_blocks,
                    );
                    clear_report_continuation_history(
                        truncated_text_history,
                        truncated_citation_history,
                    );
                    let candidate = crate::tool::spec::CompletionReportCandidate {
                        text: report_text.clone(),
                        citations: report_citations.clone(),
                        source_turn_index: turn_index,
                        source_round: round,
                        source_turn_id: Some(pending.execution_binding.turn_id.clone()),
                        source_message_id: Some(
                            pending.execution_binding.source_message_id.clone(),
                        ),
                        source_assistant_round_id: assistant_round_id.clone(),
                        source_tool_call_id: pending.request_tool_call_id.clone(),
                    };
                    let warnings = pending
                        .warnings
                        .iter()
                        .filter_map(|warning| serde_json::from_value(warning.clone()).ok())
                        .collect::<Vec<_>>();
                    let mut result =
                        crate::tool::tools::complete_work_item::complete_with_report_candidate(
                            runtime,
                            pending.work_item_id.clone(),
                            crate::runtime::WorkItemCompletionAuthority::AgentExecution {
                                binding: pending.execution_binding.clone(),
                                effective_work_item_id: pending.effective_work_item_id.clone(),
                            },
                            Some(&candidate),
                            warnings,
                            "followup_final_text",
                        )
                        .await?;
                    crate::tool::tools::attach_result_recovery(
                        runtime,
                        &mut result,
                        &pending.tool_execution.id,
                    )
                    .await?;
                    let result_envelope = result.envelope.clone();
                    let mut success_record = pending.tool_execution.clone();
                    let completed_at = Utc::now();
                    success_record.completed_at = Some(completed_at);
                    success_record.duration_ms = completed_at
                        .signed_duration_since(success_record.created_at)
                        .num_milliseconds()
                        .max(0) as u64;
                    success_record.status = ToolExecutionStatus::Success;
                    success_record.output = serde_json::json!({
                        "envelope": result_envelope,
                        "is_error": false,
                        "should_sleep": result.should_sleep,
                        "sleep_duration_ms": result.sleep_duration_ms,
                        "error": null,
                        "completion_request_id": pending.request_id,
                    });
                    success_record.summary =
                        crate::tool::summary::tool_result_summary(&result.envelope);
                    let completion_event = AuditEvent::legacy(
                        "completion_report_request_completed",
                        serde_json::json!({
                            "agent_id": agent_id,
                            "completion_request_id": pending.request_id,
                            "work_item_id": pending.work_item_id,
                            "request_turn_index": pending.request_turn_index,
                            "request_round": pending.request_round,
                            "request_assistant_round_id": pending.request_assistant_round_id,
                            "report_assistant_round_id": assistant_round_id,
                            "source": "followup_final_text",
                        }),
                    );
                    let detached_completed = if let Some(mut prepared) =
                        result.runtime_state.prepared_work_item_completion.take()
                    {
                        prepared.tool_execution = Some(success_record.clone());
                        prepared.audit_events.push(completion_event.clone());
                        if prepared.settlement
                            == crate::runtime::WorkItemCompletionSettlement::Detached
                        {
                            let issuing_lane = Some(
                                crate::runtime_db::transitions::WorkCommandLane::for_binding(
                                    &pending.execution_binding,
                                ),
                            );
                            runtime
                                .commit_prepared_detached_work_item_completion(
                                    *prepared,
                                    issuing_lane,
                                )
                                .await?;
                            true
                        } else {
                            *prepared_work_item_completion = Some(prepared);
                            false
                        }
                    } else {
                        runtime
                            .persist_tool_execution_evidence(&success_record)
                            .await?;
                        runtime
                            .append_original_audit_event(completion_event)
                            .await?;
                        true
                    };
                    if detached_completed {
                        let continuation_text = format!(
                        "WorkItem {} was completed as a detached target. Continue the current execution objective; this completion does not end the current turn.",
                        pending.work_item_id
                    );
                        runtime
                            .persist_transcript_evidence(&TranscriptEntry::new(
                                agent_id.to_string(),
                                TranscriptEntryKind::ContinuationPrompt,
                                Some(round),
                                None,
                                serde_json::json!({
                                    "text": continuation_text,
                                    "reason": "detached_work_item_completed",
                                    "completion_request_id": pending.request_id,
                                }),
                            ))
                            .await?;
                        completed_rounds.push(TurnRoundRecord {
                            inference_time: Some(inference_time.clone()),
                            round,
                            estimated_tokens: build_round_estimated_tokens_with_controls(
                                &completed_round_assistant_blocks,
                                &[],
                                &[],
                                std::slice::from_ref(&continuation_text),
                            ),
                            assistant_blocks: completed_round_assistant_blocks,
                            text_blocks,
                            tool_calls: Vec::new(),
                            tool_results: Vec::new(),
                            tool_result_envelopes: Vec::new(),
                            follow_up_user_texts: Vec::new(),
                            runtime_control_texts: vec![continuation_text],
                            output_limit_recovery_continuation: false,
                        });
                        *completed_work_item_this_turn = true;
                        return Ok(ProviderResponseControl::Continue);
                    }
                    let final_text = report_text;
                    let terminal = TurnTerminalRecord {
                        turn_id: current_turn_id
                            .filter(|turn_id| !turn_id.trim().is_empty())
                            .unwrap_or_else(crate::ids::turn_id),
                        turn_index,
                        kind: TurnTerminalKind::Completed,
                        reason: None,
                        last_assistant_message: Some(final_text.clone()),
                        no_brief_reason: None,
                        checkpoint: None,
                        completed_at: runtime.now(),
                        duration_ms: turn_started_at.elapsed().as_millis() as u64,
                    };
                    return Ok(ProviderResponseControl::Terminal(AgentLoopOutcome {
                        final_text,
                        final_citations: report_citations,
                        final_text_source_assistant_round_id: Some(assistant_round_id),
                        turn_index,
                        terminal,
                        should_sleep: true,
                        sleep_duration_ms: None,
                        allow_sleep_runnable_work_override: true,
                        terminal_kind: TurnTerminalKind::Completed,
                        prepared_work_item_completion: prepared_work_item_completion.take(),
                        prepared_wait_for: prepared_wait_for.take(),
                        provider_recovery_message: None,
                        terminal_tool_executions: Vec::new(),
                    }));
                }
            }

            if tool_calls.is_empty() {
                runtime
                    .append_original_audit_event(AuditEvent::legacy(
                        "text_only_round_observed",
                        serde_json::json!({
                            "agent_id": agent_id,
                            "turn_index": turn_index,
                            "run_id": run_id,
                            "round": round,
                            "round_purpose": round_purpose.as_str(),
                            "visibility": "operator_visible",
                            "stop_reason": stop_reason,
                            "has_text": !combined_text.is_empty(),
                            "text_preview": if combined_text.is_empty() {
                                None::<String>
                            } else {
                                Some(truncate_preview(&combined_text, ROUND_TEXT_PREVIEW_LIMIT))
                            },
                            "triggered_recovery": output_limit_recovery,
                            "recovery_attempt": (*max_output_recovery_count),
                        }),
                    ))
                    .await?;
            }

            if tool_calls.is_empty() {
                let interjections = runtime
                    .drain_operator_interjections_with_budget(
                        agent_id,
                        round,
                        scheduler::InterjectionBoundary::AfterProviderRound,
                        runtime
                            .operator_interjection_budget(
                                &effective_prompt,
                                &completed_rounds,
                                &available_tools,
                                tool_output_budget_estimated_tokens,
                                &completed_round_assistant_blocks,
                                &[],
                                &[],
                            )
                            .await,
                    )
                    .await?;
                let mut interjections = interjections;
                if pending_completion_report.is_none()
                    && pending_wait_report.is_none()
                    && prepared_work_item_completion.is_none()
                    && loop_control.max_tool_rounds.is_none_or(|max| round < max)
                {
                    let candidate = TurnRoundRecord {
                        inference_time: Some(inference_time.clone()),
                        round,
                        estimated_tokens: build_round_estimated_tokens(
                            &completed_round_assistant_blocks,
                            &[],
                            &interjections,
                        ),
                        assistant_blocks: completed_round_assistant_blocks.clone(),
                        text_blocks: text_blocks.clone(),
                        tool_calls: Vec::new(),
                        tool_results: Vec::new(),
                        tool_result_envelopes: Vec::new(),
                        follow_up_user_texts: interjections.clone(),
                        runtime_control_texts: Vec::new(),
                        output_limit_recovery_continuation: false,
                    };
                    let mut rounds = completed_rounds.clone();
                    rounds.push(candidate);
                    let context_config = runtime.current_context_config().await;
                    let available_bytes = live_input_budget(
                        &effective_prompt,
                        &rounds,
                        &available_tools,
                        &context_config,
                        tool_output_budget_estimated_tokens,
                        &TurnLocalCompactionConstraints::default(),
                        active_compaction_cut,
                    );
                    interjections.extend(
                        Box::pin(runtime.attach_live_inputs(
                            agent_id,
                            round + 1,
                            available_bytes,
                            true,
                        ))
                        .await?,
                    );
                }
                if !interjections.is_empty() {
                    clear_report_continuation_history(
                        truncated_text_history,
                        truncated_citation_history,
                    );
                    let mut round_record = TurnRoundRecord {
                        inference_time: Some(inference_time.clone()),
                        round,
                        estimated_tokens: build_round_estimated_tokens(
                            &completed_round_assistant_blocks,
                            &[],
                            &[],
                        ),
                        assistant_blocks: completed_round_assistant_blocks,
                        text_blocks,
                        tool_calls: Vec::new(),
                        tool_results: Vec::new(),
                        tool_result_envelopes: Vec::new(),
                        follow_up_user_texts: Vec::new(),
                        runtime_control_texts: Vec::new(),
                        output_limit_recovery_continuation: false,
                    };
                    append_follow_up_user_texts(&mut round_record, interjections);
                    completed_rounds.push(round_record);
                    return Ok(ProviderResponseControl::Continue);
                }
            }

            let mut before_tool_execution_interjections = Vec::new();
            if !tool_calls.is_empty() {
                before_tool_execution_interjections = runtime
                    .drain_operator_interjections_with_budget(
                        agent_id,
                        round,
                        scheduler::InterjectionBoundary::BeforeToolExecution,
                        runtime
                            .operator_interjection_budget(
                                &effective_prompt,
                                &completed_rounds,
                                &available_tools,
                                tool_output_budget_estimated_tokens,
                                &completed_round_assistant_blocks,
                                &[],
                                &[],
                            )
                            .await,
                    )
                    .await?;
            }

            if output_limit_recovery {
                if (*max_output_recovery_count) < MAX_OUTPUT_RECOVERY_ATTEMPTS {
                    if round_purpose == AssistantRoundPurpose::AgentResponse
                        && !combined_text.is_empty()
                    {
                        truncated_text_history.push(combined_text.clone());
                        extend_unique_citations(
                            truncated_citation_history,
                            citation_blocks.iter().cloned(),
                        );
                    }
                    (*max_output_recovery_count) += 1;
                    let continuation_text =
                        "Output token limit hit. Continue exactly where you left off. Do not restart from the top, repeat analysis, or re-read context already provided. Finish the remaining report directly.".to_string();
                    completed_rounds.push(TurnRoundRecord {
                        inference_time: Some(inference_time.clone()),
                        round,
                        estimated_tokens: build_round_estimated_tokens_with_controls(
                            &completed_round_assistant_blocks,
                            &[],
                            &[],
                            std::slice::from_ref(&continuation_text),
                        ),
                        assistant_blocks: completed_round_assistant_blocks,
                        text_blocks,
                        tool_calls: Vec::new(),
                        tool_results: Vec::new(),
                        tool_result_envelopes: Vec::new(),
                        follow_up_user_texts: Vec::new(),
                        runtime_control_texts: vec![continuation_text.clone()],
                        output_limit_recovery_continuation: true,
                    });
                    runtime
                        .persist_transcript_evidence(&TranscriptEntry::new(
                            agent_id.to_string(),
                            TranscriptEntryKind::ContinuationPrompt,
                            Some(round),
                            None,
                            serde_json::json!({
                                "text": continuation_text,
                                "reason": "max_output_tokens",
                            }),
                        ))
                        .await?;
                    runtime
                        .append_original_audit_event(AuditEvent::legacy(
                            "max_output_tokens_recovery",
                            serde_json::json!({
                                "agent_id": agent_id,
                                "attempt": (*max_output_recovery_count),
                                "stop_reason": stop_reason,
                                "input_tokens": response.input_tokens,
                                "output_tokens": response.output_tokens,
                                "token_usage": token_usage,
                            }),
                        ))
                        .await?;
                    return Ok(ProviderResponseControl::Continue);
                }
            }

            let has_deliverable_recovery_text =
                current_round_has_assistant_text || !truncated_text_history.is_empty();
            if output_limit_recovery
                && (*max_output_recovery_count) >= MAX_OUTPUT_RECOVERY_ATTEMPTS
                && (!has_deliverable_recovery_text
                    || last_assistant_message
                        .as_ref()
                        .is_none_or(|message| message.trim().is_empty()))
            {
                let stop_reason_label = stop_reason.as_deref().unwrap_or("output_limit");
                let failure_text = format!(
                    "Turn stopped because the provider response was truncated ({stop_reason_label}) with no visible output and output recovery was exhausted before producing deliverable text."
                );
                runtime
                    .append_original_audit_event(AuditEvent::legacy(
                        "max_output_tokens_recovery_exhausted",
                        serde_json::json!({
                            "agent_id": agent_id,
                            "attempts": (*max_output_recovery_count),
                            "stop_reason": stop_reason,
                            "input_tokens": response.input_tokens,
                            "output_tokens": response.output_tokens,
                            "token_usage": token_usage,
                        }),
                    ))
                    .await?;
                let terminal = runtime
                    .persist_turn_terminal_record(
                        TurnTerminalKind::Aborted,
                        Some(failure_text.clone()),
                        None,
                        turn_started_at.elapsed().as_millis() as u64,
                        None,
                        persist_terminal,
                    )
                    .await?;
                return Ok(ProviderResponseControl::Terminal(AgentLoopOutcome {
                    final_text: failure_text,
                    final_citations: Vec::new(),
                    final_text_source_assistant_round_id: None,
                    turn_index: terminal.turn_index,
                    terminal,
                    should_sleep: false,
                    sleep_duration_ms: None,
                    allow_sleep_runnable_work_override: false,
                    terminal_kind: TurnTerminalKind::Aborted,
                    prepared_work_item_completion: prepared_work_item_completion.take(),
                    prepared_wait_for: prepared_wait_for.take(),
                    provider_recovery_message: None,
                    terminal_tool_executions: Vec::new(),
                }));
            }

            if let Some((tool_call_id, result, _record)) = pending_wait_report_error.take() {
                clear_report_continuation_history(
                    truncated_text_history,
                    truncated_citation_history,
                );
                let result_content = crate::tool::tools::render_tool_result_for_model(&result)?;
                let continuation_text = format!(
                    "The previous WaitFor final report request (tool call `{tool_call_id}`) \
                     failed with a recoverable tool error: {result_content} \
                     Reply with a new non-empty operator-facing final report as text only. \
                     Do not repeat the failed WaitFor call."
                );
                let corrective_blocks = corrective_replay_blocks(&completed_round_assistant_blocks);
                completed_rounds.push(TurnRoundRecord {
                    inference_time: Some(inference_time.clone()),
                    round,
                    estimated_tokens: build_round_estimated_tokens_with_controls(
                        &corrective_blocks,
                        &[],
                        &[],
                        std::slice::from_ref(&continuation_text),
                    ),
                    assistant_blocks: corrective_blocks,
                    text_blocks,
                    tool_calls: Vec::new(),
                    tool_results: Vec::new(),
                    tool_result_envelopes: Vec::new(),
                    follow_up_user_texts: Vec::new(),
                    runtime_control_texts: vec![continuation_text.clone()],
                    output_limit_recovery_continuation: false,
                });
                runtime
                    .persist_transcript_evidence(&TranscriptEntry::new(
                        agent_id.to_string(),
                        TranscriptEntryKind::ContinuationPrompt,
                        Some(round),
                        None,
                        serde_json::json!({
                            "text": continuation_text,
                            "reason": "wait_report_error_follow_up",
                            "tool_call_id": tool_call_id,
                        }),
                    ))
                    .await?;
                runtime
                    .append_original_audit_event(AuditEvent::legacy(
                        "wait_report_error_follow_up_injected",
                        serde_json::json!({
                            "agent_id": agent_id,
                            "tool_call_id": tool_call_id,
                            "round": round,
                        }),
                    ))
                    .await?;
                return Ok(ProviderResponseControl::Continue);
            }

            if tool_calls.is_empty() {
                let final_text = last_assistant_message.clone().unwrap_or_default();
                let terminal = runtime
                    .persist_turn_terminal_record(
                        TurnTerminalKind::Completed,
                        last_assistant_message.clone(),
                        None,
                        turn_started_at.elapsed().as_millis() as u64,
                        None,
                        persist_terminal,
                    )
                    .await?;
                return Ok(ProviderResponseControl::Terminal(AgentLoopOutcome {
                    final_text,
                    final_citations: last_assistant_citations.clone(),
                    final_text_source_assistant_round_id: last_assistant_round_id.clone(),
                    turn_index: terminal.turn_index,
                    terminal,
                    should_sleep: true,
                    sleep_duration_ms: *sleep_duration_ms,
                    allow_sleep_runnable_work_override: *completed_work_item_this_turn,
                    terminal_kind: TurnTerminalKind::Completed,
                    prepared_work_item_completion: prepared_work_item_completion.take(),
                    prepared_wait_for: prepared_wait_for.take(),
                    provider_recovery_message: None,
                    terminal_tool_executions: Vec::new(),
                }));
            }

            clear_report_continuation_history(truncated_text_history, truncated_citation_history);
            let round_tool_calls = tool_calls.clone();
            let completion_report_texts =
                completion_report_texts_by_tool_id(&completed_round_assistant_blocks);
            let mut tool_results = Vec::new();
            let mut tool_result_envelopes = Vec::new();
            let mut tool_execution_refs: Vec<(String, String)> = Vec::new();
            let mut all_tool_results_should_sleep = !round_tool_calls.is_empty();
            let wait_report_error_tool_call_id = pending_wait_report_error
                .as_ref()
                .map(|(tool_call_id, _, _)| tool_call_id.clone());
            let wait_report_error_delivered = pending_wait_report_error.is_some();
            if let Some((tool_call_id, result, record)) = pending_wait_report_error.take() {
                tool_execution_refs.push((tool_call_id.clone(), record.id));
                let result_content = crate::tool::tools::render_tool_result_for_model(&result)?;
                let error = result.tool_error().cloned();
                tool_result_envelopes.push(result.envelope);
                tool_results.push(ToolResultBlock {
                    tool_use_id: tool_call_id,
                    content: result_content,
                    is_error: true,
                    error,
                });
                all_tool_results_should_sleep = false;
            }
            let mut terminal_tool_transition = false;
            let mut execution_terminal_transition_seen = false;
            for (tool_call_index, call) in tool_calls.into_iter().enumerate() {
                if let Err(err) = runtime.ensure_not_aborted().await {
                    if let Some(aborted) = err.downcast_ref::<CurrentRunAborted>() {
                        runtime
                            .persist_turn_aborted_record(
                                &aborted.run_id,
                                &aborted.reason,
                                last_assistant_message.clone(),
                                turn_started_at.elapsed().as_millis() as u64,
                                persist_terminal,
                            )
                            .await?;
                    }
                    return Err(err);
                }
                let tool_call_id = call.id.clone();
                let tool_name = call.name.clone();
                if wait_report_error_tool_call_id.as_deref() == Some(tool_call_id.as_str()) {
                    continue;
                }
                // On shell-enabled rounds (`ExecCommand` exposed), the 15 CLI-backed
                // tools in `SHELL_HIDDEN_MODEL_TOOLS` are omitted from `available_tools`
                // to save prompt budget rather than to revoke capability. Allow them
                // through the round-exposure check on all shell rounds (not only
                // transcript-present replay); `ToolRegistry::execute_with_context`
                // still enforces the agent's capability policy for every call.
                let shell_hidden_compat =
                    crate::tool::names::is_hidden_when_shell_available(&call.name)
                        && allowed_tool_names.contains(crate::tool::names::EXEC_COMMAND);
                if !allowed_tool_names.contains(&call.name)
                    && call.name != crate::tool::names::SLEEP
                    && !shell_hidden_compat
                {
                    let error = ToolError::new(
                        "tool_not_exposed_for_round",
                        format!("tool {tool_name} was not exposed in this round"),
                    )
                    .with_details(serde_json::json!({
                        "tool_name": tool_name,
                    }))
                    .with_recovery_hint(
                        "request the current tool list again and call only tools exposed in this round",
                    )
                    .with_retryable(false);
                    let audit_error = error.render();
                    let result = crate::tool::ToolResult::error(&tool_name, error.clone());
                    let result_content = crate::tool::tools::render_tool_result_for_model(&result)?;
                    let (turn_index, run_id, work_item_id, turn_id) = {
                        let guard = runtime.inner.agent.lock().await;
                        (
                            guard.state.turn_index,
                            guard.state.current_run_id.clone(),
                            guard
                                .state
                                .current_turn_work_item_id
                                .clone()
                                .or_else(|| guard.state.current_work_item_id.clone()),
                            guard.state.current_turn_id.clone(),
                        )
                    };
                    let failed_id = crate::ids::tool_execution_id();
                    let now = chrono::Utc::now();
                    let failed_record = crate::types::ToolExecutionRecord {
                        id: failed_id.clone(),
                        agent_id: agent_id.to_string(),
                        work_item_id: work_item_id.clone(),
                        turn_index,
                        turn_id: turn_id.clone(),
                        tool_name: tool_name.clone(),
                        created_at: now,
                        completed_at: Some(now),
                        duration_ms: 0,
                        authority_class: authority_class.clone(),
                        status: crate::types::ToolExecutionStatus::Error,
                        input: call.input.clone(),
                        output: serde_json::json!({
                            "error": audit_error,
                            "tool_error": &error,
                        }),
                        summary: format!("Failed: {tool_name} not exposed for round"),
                        call_binding: None,
                        invocation_surface: None,
                    };
                    runtime
                        .persist_tool_execution_evidence(&failed_record)
                        .await?;
                    tool_execution_refs.push((tool_call_id.clone(), failed_id.clone()));
                    runtime
                        .append_original_audit_event(AuditEvent::legacy(
                            "tool_execution_failed",
                            to_json_value(&ToolExecutionAuditEvent {
                                tool_call_id: tool_call_id.clone(),
                                tool_execution_id: failed_id,
                                agent_id: failed_record.agent_id.clone(),
                                tool_name: tool_name.clone(),
                                turn_index,
                                turn_id,
                                run_id,
                                work_item_id,
                                status: failed_record.status.clone(),
                                duration_ms: failed_record.duration_ms,
                                summary: failed_record.summary.clone(),
                                input: tool_audit_input_field(&call),
                                exec_command_cmd: command_preview_field(&call),
                                exec_command_display: command_display_field(&call),
                                exec_command_batch_items: command_batch_preview_field(&call),
                                exec_command_cost: command_cost_field(
                                    &call,
                                    {
                                        let snap = runtime.inner.config_snapshot.load();
                                        snap.default_tool_output_tokens
                                    },
                                    {
                                        let snap = runtime.inner.config_snapshot.load();
                                        snap.max_tool_output_tokens
                                    },
                                ),
                                exec_command_disposition: None,
                                exit_status: None,
                                task_handle: None,
                                error: Some(audit_error),
                                error_kind: Some(error.kind.clone()),
                                tool_error: Some(error.clone()),
                                reason: Some("tool_not_exposed_for_round".into()),
                            }),
                        ))
                        .await?;
                    tool_results.push(ToolResultBlock {
                        tool_use_id: tool_call_id.clone(),
                        content: result_content,
                        is_error: true,
                        error: Some(error.clone()),
                    });
                    tool_result_envelopes.push(result.envelope);
                    all_tool_results_should_sleep = false;
                    continue;
                }
                if is_max_output_stop_reason(stop_reason.as_deref())
                    && rejects_truncated_mutation_tool_call(&call.name)
                {
                    let stop_reason_label = stop_reason.as_deref().unwrap_or("an output limit");
                    let error = ToolError::new(
                        "truncated_mutation_tool_call",
                        format!(
                            "{tool_name} was not executed because the provider stopped with {stop_reason_label}; mutation tool arguments may be incomplete"
                        ),
                    )
                    .with_details(serde_json::json!({
                        "tool_name": tool_name.clone(),
                        "stop_reason": stop_reason.clone(),
                        "round": round,
                    }))
                    .with_recovery_hint(truncated_mutation_recovery_hint(&tool_name))
                    .with_retryable(true);
                    let result = crate::tool::ToolResult::error(&tool_name, error.clone());
                    let result_content = crate::tool::tools::render_tool_result_for_model(&result)?;
                    runtime
                        .append_original_audit_event(AuditEvent::legacy(
                            "truncated_mutation_tool_call_rejected",
                            serde_json::json!({
                                "tool_call_id": tool_call_id.clone(),
                                "tool_name": tool_name.clone(),
                                "stop_reason": stop_reason.clone(),
                                "round": round,
                                "error_kind": error.kind.clone(),
                                "tool_error": error.clone(),
                            }),
                        ))
                        .await?;
                    tool_results.push(ToolResultBlock {
                        tool_use_id: tool_call_id.clone(),
                        content: result_content,
                        is_error: true,
                        error: Some(error.clone()),
                    });
                    tool_result_envelopes.push(result.envelope);
                    all_tool_results_should_sleep = false;
                    continue;
                }
                let (pre_tool_work_item_id, execution_binding) = {
                    let guard = runtime.inner.agent.lock().await;
                    (
                        guard
                            .state
                            .current_turn_work_item_id
                            .clone()
                            .or_else(|| guard.state.current_work_item_id.clone()),
                        guard.state.current_execution_binding.clone(),
                    )
                };
                let tool_execution_context = crate::tool::spec::ToolExecutionContext {
                    completion_report_candidate: completion_report_texts
                        .iter()
                        .find(|(candidate_tool_call_id, _, _)| {
                            candidate_tool_call_id == &tool_call_id
                        })
                        .map(
                            |(_, text, citations)| crate::tool::spec::CompletionReportCandidate {
                                text: text.clone(),
                                citations: citations.clone(),
                                source_turn_index: turn_index,
                                source_round: round,
                                source_turn_id: execution_binding
                                    .as_ref()
                                    .map(|binding| binding.turn_id.clone()),
                                source_message_id: execution_binding
                                    .as_ref()
                                    .map(|binding| binding.source_message_id.clone()),
                                source_assistant_round_id: assistant_round_id.clone(),
                                source_tool_call_id: tool_call_id.clone(),
                            },
                        ),
                    effective_work_item_id: pre_tool_work_item_id.clone(),
                    turn_id: if matches!(
                        tool_name.as_str(),
                        crate::tool::names::EXEC_COMMAND | crate::tool::names::EXEC_COMMAND_BATCH
                    ) {
                        turn_id.clone()
                    } else {
                        execution_binding
                            .as_ref()
                            .map(|binding| binding.turn_id.clone())
                    },
                    external_command_attempt: (crate::tool::names::EXTERNAL_COMMAND_TOOLS
                        .contains(&tool_name.as_str())
                        && turn_id.is_some())
                    .then(|| {
                        std::sync::Arc::new(crate::tool::spec::ExternalCommandAttempt {
                            assistant_round_id: assistant_round_id.clone(),
                            model_output_budget: tool_output_budget_estimated_tokens,
                            submitted: Default::default(),
                        })
                    }),
                    message_id: execution_binding
                        .as_ref()
                        .map(|binding| binding.source_message_id.clone()),
                    tool_call_id: Some(tool_call_id.clone()),
                    assistant_round_id: Some(assistant_round_id.clone()),
                    trace_context: trace_context.as_ref().map(|parent| parent.child()),
                    decision_tool_calls: decision_tool_calls.clone(),
                };
                let tool_started_at = chrono::Utc::now();
                let tool_exec_started = std::time::Instant::now();
                // These decisions predate the newly admitted input. Settling
                // them now would consume that input without a provider round.
                let stale_terminal_decision = !before_tool_execution_interjections.is_empty()
                    && matches!(
                        call.name.as_str(),
                        crate::tool::names::WAIT_FOR
                            | crate::tool::names::COMPLETE_WORK_ITEM
                            | crate::tool::names::PICK_WORK_ITEM
                    );
                let tool_execution = if stale_terminal_decision {
                    Err(ToolError::new(
                        "operator_input_changed",
                        "New operator input must be observed before this terminal decision",
                    )
                    .with_recovery_hint(
                        "Read the new operator message in the next model round, then choose whether to wait, complete, or switch work",
                    )
                    .into())
                } else {
                    *max_output_recovery_count = 0;
                    if let Some(snapshot) = runtime.current_run_abort_token().await {
                        tokio::select! {
                            result = runtime.inner.tools.execute_with_context(runtime, agent_id, &authority_class, &call, &tool_execution_context) => result,
                            _ = snapshot.token.cancelled() => Err(CurrentRunAborted {
                                run_id: snapshot.run_id.clone(),
                                reason: snapshot.reason(),
                            }.into()),
                        }
                    } else {
                        runtime
                            .inner
                            .tools
                            .execute_with_context(
                                runtime,
                                agent_id,
                                &authority_class,
                                &call,
                                &tool_execution_context,
                            )
                            .await
                    }
                };
                crate::diagnostics::record_turn_tool_execution(tool_exec_started.elapsed());
                if let (Some(parent), Some(tool_context)) = (
                    trace_context.as_ref(),
                    tool_execution_context.trace_context.as_ref(),
                ) {
                    crate::observability::record_span(
                        tool_context,
                        crate::observability::completed_span(
                            "holon.tool.execute",
                            tool_context,
                            Some(parent.span_id.clone()),
                            tool_started_at,
                            if tool_execution.is_ok() {
                                crate::observability::TraceSpanStatus::Ok
                            } else {
                                crate::observability::TraceSpanStatus::Error
                            },
                            crate::observability::TraceAttributes {
                                agent_id: Some(agent_id.to_string()),
                                work_item_id: pre_tool_work_item_id.clone(),
                                tool_name: Some(tool_name.clone()),
                                round: Some(round as u64),
                                ..Default::default()
                            },
                        ),
                    );
                }
                match tool_execution {
                    Ok((mut result, mut record)) => {
                        let render_started_at = chrono::Utc::now();
                        let render_result =
                            crate::tool::tools::render_tool_result_for_model_with_context(
                                &result,
                                &crate::tool::tools::ToolModelRenderContext {
                                    tool_execution_id: &record.id,
                                    tool_output_budget_estimated_tokens:
                                        tool_output_budget_estimated_tokens,
                                },
                            );
                        if let Some(parent) = tool_execution_context.trace_context.as_ref() {
                            let context = parent.child();
                            crate::observability::record_span(
                                &context,
                                crate::observability::completed_span(
                                    "holon.tool.render_for_model",
                                    &context,
                                    Some(parent.span_id.clone()),
                                    render_started_at,
                                    if render_result.is_ok() {
                                        crate::observability::TraceSpanStatus::Ok
                                    } else {
                                        crate::observability::TraceSpanStatus::Error
                                    },
                                    crate::observability::TraceAttributes {
                                        agent_id: Some(agent_id.to_string()),
                                        work_item_id: pre_tool_work_item_id.clone(),
                                        tool_name: Some(tool_name.clone()),
                                        round: Some(round as u64),
                                        ..Default::default()
                                    },
                                ),
                            );
                        }
                        let render_result = if record.call_binding.is_some() {
                            render_result
                        } else {
                            Ok(render_result?)
                        };
                        let loop_directive = result.loop_directive.take();
                        let duration_ms = record.duration_ms;
                        let (turn_index, turn_id, run_id, current_work_item_id) = {
                            let guard = runtime.inner.agent.lock().await;
                            (
                                guard.state.turn_index,
                                guard.state.current_turn_id.clone(),
                                guard.state.current_run_id.clone(),
                                guard
                                    .state
                                    .current_turn_work_item_id
                                    .clone()
                                    .or_else(|| guard.state.current_work_item_id.clone()),
                            )
                        };
                        if record.call_binding.is_none() {
                            record.turn_index = turn_index;
                            record.turn_id = turn_id;
                            if record.work_item_id.is_none() {
                                record.work_item_id = pre_tool_work_item_id
                                    .clone()
                                    .or(current_work_item_id)
                                    .or_else(|| result_work_item_id(&result.envelope));
                            }
                        }

                        if result.should_sleep {
                            *sleep_duration_ms = result.sleep_duration_ms;
                        } else {
                            all_tool_results_should_sleep = false;
                        }
                        tool_execution_refs.push((tool_call_id.clone(), record.id.clone()));
                        let tool_executed_event = AuditEvent::legacy(
                            "tool_executed",
                            to_json_value(&ToolExecutionAuditEvent {
                                tool_call_id: tool_call_id.clone(),
                                tool_execution_id: record.id.clone(),
                                agent_id: record.agent_id.clone(),
                                tool_name: tool_name.clone(),
                                turn_index,
                                turn_id: record.turn_id.clone(),
                                run_id,
                                work_item_id: record.work_item_id.clone(),
                                status: record.status.clone(),
                                duration_ms,
                                summary: record.summary.clone(),
                                input: tool_audit_input_field(&call),
                                exec_command_cmd: command_preview_field(&call),
                                exec_command_display: command_display_field(&call),
                                exec_command_batch_items: command_batch_preview_field(&call),
                                exec_command_cost: command_cost_field(
                                    &call,
                                    runtime
                                        .inner
                                        .config_snapshot
                                        .load()
                                        .default_tool_output_tokens,
                                    runtime.inner.config_snapshot.load().max_tool_output_tokens,
                                ),
                                exec_command_disposition: exec_command_disposition_field(
                                    &call,
                                    &result.envelope,
                                ),
                                exit_status: exec_command_exit_status_field(
                                    &call,
                                    &result.envelope,
                                ),
                                task_handle: exec_command_task_handle_field(
                                    &call,
                                    &result.envelope,
                                ),
                                error: result.tool_error().map(|error| error.render()),
                                error_kind: result.tool_error().map(|error| error.kind.clone()),
                                tool_error: result.tool_error().cloned(),
                                reason: None,
                            }),
                        );
                        let stops_tool_batch =
                            result.runtime_state.prepared_work_item_completion.is_some()
                                || result.runtime_state.prepared_wait_for.is_some();
                        let persist_started_at = chrono::Utc::now();
                        let persist_result: Result<()> = Box::pin(async {
                            if let Some(mut prepared) =
                                result.runtime_state.prepared_work_item_completion.take()
                            {
                                prepared.tool_execution = Some(record.clone());
                                prepared.audit_events.push(tool_executed_event);
                                if prepared.settlement
                                    == crate::runtime::WorkItemCompletionSettlement::Detached
                                {
                                    let issuing_lane = execution_binding.as_ref().map(
                                        crate::runtime_db::transitions::WorkCommandLane::for_binding,
                                    );
                                    runtime
                                        .commit_prepared_detached_work_item_completion(
                                            *prepared,
                                            issuing_lane,
                                        )
                                        .await?;
                                } else {
                                    *prepared_work_item_completion = Some(prepared);
                                }
                            } else if let Some(mut prepared) =
                                result.runtime_state.prepared_wait_for.take()
                            {
                                prepared.tool_execution = Some(record.clone());
                                prepared.command.audit_events.push(tool_executed_event);
                                *prepared_wait_for = Some(prepared);
                            } else {
                                runtime
                                    .persist_tool_result_evidence(&record, tool_executed_event)
                                    .await?;
                            }
                            Ok(())
                        })
                        .await;
                        if let Some(parent) = tool_execution_context.trace_context.as_ref() {
                            let context = parent.child();
                            crate::observability::record_span(
                                &context,
                                crate::observability::completed_span(
                                    "holon.tool.persist",
                                    &context,
                                    Some(parent.span_id.clone()),
                                    persist_started_at,
                                    if persist_result.is_ok() {
                                        crate::observability::TraceSpanStatus::Ok
                                    } else {
                                        crate::observability::TraceSpanStatus::Error
                                    },
                                    crate::observability::TraceAttributes {
                                        agent_id: Some(agent_id.to_string()),
                                        work_item_id: record.work_item_id.clone(),
                                        tool_name: Some(tool_name.clone()),
                                        round: Some(round as u64),
                                        ..Default::default()
                                    },
                                ),
                            );
                        }
                        persist_result?;
                        let result_content = render_result?;
                        if let Some(crate::tool::spec::ToolLoopDirective::AwaitCompletionReport(
                            directive,
                        )) = loop_directive.as_ref()
                        {
                            let execution_binding = execution_binding.clone().ok_or_else(|| {
                                anyhow::anyhow!(
                                    "completion report request lost its execution binding"
                                )
                            })?;
                            anyhow::ensure!(
                                record.status == ToolExecutionStatus::Deferred,
                                "completion report request must persist a deferred tool execution"
                            );
                            runtime
                                .append_original_audit_event(AuditEvent::legacy(
                                    "completion_report_request_created",
                                    serde_json::json!({
                                        "agent_id": agent_id,
                                        "completion_request_id": directive.request_id,
                                        "work_item_id": directive.work_item_id,
                                        "expected_work_revision": directive.expected_work_revision,
                                        "turn_index": turn_index,
                                        "round": round,
                                        "assistant_round_id": assistant_round_id,
                                        "tool_call_id": tool_call_id,
                                        "tool_execution_id": record.id,
                                    }),
                                ))
                                .await?;
                            *pending_completion_report = Some(PendingCompletionReport {
                                request_id: directive.request_id.clone(),
                                work_item_id: directive.work_item_id.clone(),
                                expected_work_revision: directive.expected_work_revision,
                                execution_binding,
                                effective_work_item_id: pre_tool_work_item_id.clone(),
                                request_turn_index: turn_index,
                                request_round: round,
                                request_assistant_round_id: assistant_round_id.clone(),
                                request_tool_call_id: tool_call_id.clone(),
                                tool_execution: record.clone(),
                                warnings: directive.warnings.clone(),
                                corrective_retry_attempted: false,
                            });
                        }
                        if let Some(crate::tool::spec::ToolLoopDirective::AwaitWaitReport(
                            directive,
                        )) = loop_directive.as_ref()
                        {
                            anyhow::ensure!(
                                record.status == ToolExecutionStatus::Deferred,
                                "wait report request must persist a deferred tool execution"
                            );
                            *pending_wait_report = Some(PendingWaitReport {
                                input: directive.input.clone(),
                                request_tool_call_id: tool_call_id.clone(),
                                tool_execution: record.clone(),
                                corrective_retry_attempted: false,
                            });
                        }
                        if prepared_work_item_completion.is_none()
                            && matches!(record.status, crate::types::ToolExecutionStatus::Success)
                        {
                            runtime
                                .record_skill_tool_activation(
                                    &record.tool_name,
                                    &record.input,
                                    &result,
                                )
                                .await?;
                        }
                        tool_result_envelopes.push(result.envelope.clone());
                        tool_results.push(ToolResultBlock {
                            tool_use_id: tool_call_id.clone(),
                            content: result_content.clone(),
                            is_error: result.is_error(),
                            error: result.tool_error().cloned(),
                        });
                        execution_terminal_transition_seen |= result.terminal_transition;
                        if matches!(
                            loop_directive,
                            Some(
                                crate::tool::spec::ToolLoopDirective::AwaitCompletionReport(_)
                                    | crate::tool::spec::ToolLoopDirective::AwaitWaitReport(_)
                            )
                        ) {
                            break;
                        }
                        if result.terminal_transition || stops_tool_batch {
                            terminal_tool_transition = result.terminal_transition
                                || tool_call_index + 1 < round_tool_calls.len();
                            break;
                        }
                    }
                    Err(err) => {
                        if err.is::<crate::runtime::command_task::ForegroundCommandPanic>() {
                            let pending = tool_execution_context
                                .external_command_attempt
                                .as_ref()
                                .and_then(|attempt| attempt.submitted.get())
                                .expect("foreground exit follows durable command registration");
                            return Err(crate::runtime::command_task::ForegroundCommandExit {
                                binding: execution_binding,
                                pending: pending.clone(),
                            }
                            .into());
                        }
                        if let Some(aborted) = err.downcast_ref::<CurrentRunAborted>() {
                            runtime
                                .persist_turn_aborted_record(
                                    &aborted.run_id,
                                    &aborted.reason,
                                    last_assistant_message.clone(),
                                    turn_started_at.elapsed().as_millis() as u64,
                                    persist_terminal,
                                )
                                .await?;
                            return Err(err);
                        }
                        let pending = tool_execution_context
                            .external_command_attempt
                            .as_ref()
                            .and_then(|attempt| attempt.submitted.get());
                        if pending.is_some()
                            && !err.is::<crate::system::process::ProcessNotStarted>()
                        {
                            return Err(err.context(
                                "external command result is unavailable after attempt submission",
                            ));
                        }
                        let error = crate::tool::tool_error_from_anyhow(&err);
                        let audit_error = error.render();
                        let result = crate::tool::ToolResult::error(&tool_name, error.clone());
                        let result_content =
                            crate::tool::tools::render_tool_result_for_model(&result)?;
                        let (turn_index, run_id) = {
                            let guard = runtime.inner.agent.lock().await;
                            (guard.state.turn_index, guard.state.current_run_id.clone())
                        };
                        let (work_item_id, turn_id) = {
                            let guard = runtime.inner.agent.lock().await;
                            (
                                guard
                                    .state
                                    .current_turn_work_item_id
                                    .clone()
                                    .or_else(|| guard.state.current_work_item_id.clone()),
                                guard.state.current_turn_id.clone(),
                            )
                        };
                        let failed_id = pending
                            .map_or_else(crate::ids::tool_execution_id, |record| record.id.clone());
                        let mut failed_output = serde_json::json!({
                            "error": audit_error,
                            "tool_error": &error,
                        });
                        if pending.is_some() {
                            failed_output["envelope"] = serde_json::to_value(&result.envelope)?;
                            failed_output["should_sleep"] = serde_json::Value::Bool(false);
                        }
                        let failed_record = crate::types::ToolExecutionRecord {
                            id: failed_id.clone(),
                            agent_id: agent_id.to_string(),
                            work_item_id: pending.map_or_else(
                                || work_item_id.clone(),
                                |record| record.work_item_id.clone(),
                            ),
                            turn_index,
                            turn_id: turn_id.clone(),
                            tool_name: tool_name.clone(),
                            created_at: pending
                                .map_or_else(chrono::Utc::now, |record| record.created_at),
                            completed_at: Some(chrono::Utc::now()),
                            duration_ms: tool_exec_started.elapsed().as_millis() as u64,
                            authority_class: authority_class.clone(),
                            status: crate::types::ToolExecutionStatus::Error,
                            input: call.input.clone(),
                            output: failed_output,
                            summary: format!("Failed: {tool_name}"),
                            call_binding: pending.and_then(|record| record.call_binding.clone()),
                            invocation_surface: None,
                        };
                        let failed_event = AuditEvent::legacy(
                            "tool_execution_failed",
                            to_json_value(&ToolExecutionAuditEvent {
                                tool_call_id: tool_call_id.clone(),
                                tool_execution_id: failed_id,
                                agent_id: failed_record.agent_id.clone(),
                                tool_name: tool_name.clone(),
                                turn_index,
                                turn_id,
                                run_id,
                                work_item_id,
                                status: failed_record.status.clone(),
                                duration_ms: failed_record.duration_ms,
                                summary: failed_record.summary.clone(),
                                input: tool_audit_input_field(&call),
                                exec_command_cmd: command_preview_field(&call),
                                exec_command_display: command_display_field(&call),
                                exec_command_batch_items: command_batch_preview_field(&call),
                                exec_command_cost: command_cost_field(
                                    &call,
                                    runtime
                                        .inner
                                        .config_snapshot
                                        .load()
                                        .default_tool_output_tokens,
                                    runtime.inner.config_snapshot.load().max_tool_output_tokens,
                                ),
                                exec_command_disposition: None,
                                exit_status: None,
                                task_handle: None,
                                error: Some(audit_error),
                                error_kind: Some(error.kind.clone()),
                                tool_error: Some(error.clone()),
                                reason: None,
                            }),
                        );
                        if err.is::<crate::system::process::ProcessNotStarted>()
                            && (pending.is_some()
                                || (tool_name == crate::tool::names::EXEC_COMMAND
                                    && tool_execution_context.external_command_attempt.is_none()
                                    && tool_execution_context.turn_id.is_some()))
                        {
                            runtime
                                .persist_tool_result_evidence(&failed_record, failed_event)
                                .await?;
                        } else {
                            runtime
                                .persist_tool_execution_evidence(&failed_record)
                                .await?;
                            runtime.append_original_audit_event(failed_event).await?;
                        }
                        tool_execution_refs.push((tool_call_id.clone(), failed_record.id));
                        tool_results.push(ToolResultBlock {
                            tool_use_id: tool_call_id,
                            content: result_content,
                            is_error: true,
                            error: Some(error.clone()),
                        });
                        tool_result_envelopes.push(result.envelope);
                        all_tool_results_should_sleep = false;
                    }
                }
            }
            // The promoted-report audit event must correlate with the turn
            // so turn-content deletion can scrub its text preview; the agent
            // state is the authoritative source while the turn is current.
            let completion_turn_id = {
                let guard = runtime.inner.agent.lock().await;
                guard.state.current_turn_id.clone()
            };
            let _completion_promotions = runtime
                .promote_round_completion_report_if_present(
                    agent_id,
                    completion_turn_id.as_deref().unwrap_or_default(),
                    round,
                    turn_index,
                    &completed_round_assistant_blocks,
                    &mut tool_results,
                    &mut tool_result_envelopes,
                )
                .await?;
            if tool_result_envelopes
                .iter()
                .any(envelope_completes_work_item)
            {
                *completed_work_item_this_turn = true;
            }
            // Build ref-backed tool result metadata for transcript
            use crate::types::{ToolResultData, ToolResultRef};
            let refs: Vec<ToolResultRef> = tool_results
                .iter()
                .map(|result| {
                    let tool_call_id = &result.tool_use_id;
                    let tool_execution_id = tool_execution_refs
                        .iter()
                        .find(|(id, _)| id == tool_call_id)
                        .map(|(_, exec_id)| exec_id);
                    // Store full content for now - truncation breaks structured JSON receipts
                    let (provider_visible_text, content_truncated) =
                        (Some(result.content.clone()), false);
                    ToolResultRef {
                        tool_call_id: tool_call_id.clone(),
                        tool_execution_id: tool_execution_id.map(|id| id.clone()),
                        provider_visible_text,
                        content_truncated,
                        is_error: result.is_error,
                    }
                })
                .collect();
            let data = serde_json::to_value(ToolResultData::RefsWithWrapper {
                turn_id: turn_id.clone(),
                refs,
            })?;
            let tool_results_transcript = TranscriptEntry::new(
                agent_id.to_string(),
                TranscriptEntryKind::ToolResults,
                Some(round),
                None,
                data,
            );
            if let Some(prepared) = prepared_work_item_completion.as_mut() {
                prepared.transcript_entries.push(tool_results_transcript);
            } else {
                runtime
                    .persist_transcript_evidence(&tool_results_transcript)
                    .await?;
            }
            #[cfg(test)]
            if execution_terminal_transition_seen {
                runtime
                    .pause_at_terminal_tool_interjection_checkpoint()
                    .await;
            }
            let after_tool_results_interjections = if pending_completion_report.is_some()
                || pending_wait_report.is_some()
                || prepared_work_item_completion.is_some()
                || execution_terminal_transition_seen
            {
                Vec::new()
            } else {
                runtime
                    .drain_operator_interjections_with_budget(
                        agent_id,
                        round,
                        scheduler::InterjectionBoundary::AfterToolResults,
                        runtime
                            .operator_interjection_budget(
                                &effective_prompt,
                                &completed_rounds,
                                &available_tools,
                                tool_output_budget_estimated_tokens,
                                &completed_round_assistant_blocks,
                                &tool_results,
                                &before_tool_execution_interjections,
                            )
                            .await,
                    )
                    .await?
            };
            let mut interjections = before_tool_execution_interjections;
            interjections.extend(after_tool_results_interjections);
            let has_operator_interjections = !interjections.is_empty();
            let terminal_wait_without_text =
                all_tool_results_should_sleep && last_assistant_message.is_none();
            let round_record = TurnRoundRecord {
                inference_time: Some(inference_time.clone()),
                round,
                estimated_tokens: build_round_estimated_tokens(
                    &completed_round_assistant_blocks,
                    &tool_results,
                    &interjections,
                ),
                assistant_blocks: completed_round_assistant_blocks,
                text_blocks,
                tool_calls: round_tool_calls,
                tool_results,
                tool_result_envelopes,
                follow_up_user_texts: interjections,
                runtime_control_texts: Vec::new(),
                output_limit_recovery_continuation: false,
            };
            completed_rounds.push(round_record);

            if wait_report_error_delivered {
                return Ok(ProviderResponseControl::Continue);
            }

            if prepared_work_item_completion.is_some()
                || ((all_tool_results_should_sleep || terminal_tool_transition)
                    && (!has_operator_interjections || terminal_tool_transition)
                    && !wait_report_error_delivered)
            {
                let terminal_assistant_message = if terminal_wait_without_text {
                    None
                } else {
                    last_assistant_message.clone()
                };
                let final_text = terminal_assistant_message.clone().unwrap_or_default();
                let terminal = runtime
                    .persist_turn_terminal_record(
                        TurnTerminalKind::Completed,
                        terminal_assistant_message,
                        terminal_wait_without_text.then_some(TurnNoBriefReason::ToolOnlyWait),
                        turn_started_at.elapsed().as_millis() as u64,
                        None,
                        persist_terminal,
                    )
                    .await?;
                return Ok(ProviderResponseControl::Terminal(AgentLoopOutcome {
                    final_text,
                    final_citations: if terminal_wait_without_text {
                        Vec::new()
                    } else {
                        last_assistant_citations.clone()
                    },
                    final_text_source_assistant_round_id: (!terminal_wait_without_text)
                        .then(|| last_assistant_round_id.clone())
                        .flatten(),
                    turn_index: terminal.turn_index,
                    terminal,
                    should_sleep: true,
                    sleep_duration_ms: (*sleep_duration_ms).or(legacy_sleep_duration_ms),
                    allow_sleep_runnable_work_override: *completed_work_item_this_turn,
                    terminal_kind: TurnTerminalKind::Completed,
                    prepared_work_item_completion: prepared_work_item_completion.take(),
                    prepared_wait_for: prepared_wait_for.take(),
                    provider_recovery_message: None,
                    terminal_tool_executions: Vec::new(),
                }));
            }
            Ok(ProviderResponseControl::Continue)
        })
    }
}

impl<'a> TurnExecution<'a> {
    #[inline(never)]
    pub(super) fn run(
        self,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Result<AgentLoopOutcome>> + Send + 'a>>
    {
        // Construct before entering the nested provider/tool polling stack.
        Box::pin(self.run_inner())
    }

    async fn run_inner(self) -> Result<AgentLoopOutcome> {
        let TurnExecution {
            runtime,
            agent_id,
            authority_class,
            mut effective_prompt,
            model_selection,
            loop_control,
            persist_terminal,
            trace_context,
        } = self;
        let mut completed_rounds = Vec::<TurnRoundRecord>::new();
        let turn_started_at = Instant::now();
        let mut sleep_duration_ms = None;
        let mut completed_work_item_this_turn = false;
        let mut prepared_work_item_completion = None;
        let mut prepared_wait_for = None;
        let mut pending_completion_report: Option<PendingCompletionReport> = None;
        let mut pending_wait_report: Option<PendingWaitReport> = None;
        let mut round = 0usize;
        let mut provider_switch_ordinal: u64 = 0;
        let mut truncated_text_history = Vec::new();
        let mut truncated_citation_history = Vec::<Citation>::new();
        let mut last_assistant_message: Option<String> = None;
        let mut last_assistant_citations = Vec::<Citation>::new();
        let mut last_assistant_round_id: Option<String> = None;
        let mut max_output_recovery_count = 0usize;
        let mut context_length_recovery_attempts = 0usize;
        let mut context_length_recovery_state = ContextLengthRecoveryState::Unused;
        let mut compaction_constraints = TurnLocalCompactionConstraints::default();
        let mut active_compaction_cut = ActiveCompactionCut::default();
        let mut remote_compaction_failed_last_round = false;
        let mut last_round_remote_window_eligible = false;
        let mut post_response_remote_compaction_tokens: Option<usize> = None;
        let mut input_budget_sample: Option<InputBudgetSample> = None;
        let decision_tool_calls = Arc::new(AtomicUsize::new(0));
        let provider_recovery = model_selection.recovery.clone();
        let mut turn_model = if let Some(model) = effective_prompt
            ._resource_read_material
            .as_ref()
            .and_then(|material| material.model.as_ref())
        {
            model.clone()
        } else {
            let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
                agent_id: agent_id.to_owned(),
                identity_incarnation: runtime.inner.identity_incarnation,
            };
            let state = runtime.inner.agent.lock().await;
            let config = runtime.inner.config_snapshot.load();
            crate::runtime::prepare_agent_model_state_for_turn(
                &config.model_catalog,
                &config.base_context_config,
                &state.state,
                model_selection.fallback_model(),
                &scope,
            )?
        };
        let time_timezone = runtime.current_time_timezone().await?;
        let (
            mut provider,
            mut available_tools,
            _apply_patch_surface,
            mut native_web_search,
            builtin_web_search_selection,
        ) = runtime
            .provider_tool_selection_for_turn(model_selection.fallback_model())
            .await?;
        let prepared_projection_budget = match effective_prompt.frozen_projection_budget() {
            Some(budget) => budget,
            None => runtime
                .current_context_config()
                .await
                .turn_projection_budget(),
        };
        let mut projection_budget =
            effective_prompt.history_reprojection_budget(prepared_projection_budget);
        let history_selection = effective_prompt.history_selection();
        let projection_selector = history_selection.selector;
        let projection_fallback_reason = history_selection.fallback_reason;
        let projection_outcome = history_selection.outcome;
        let history_window_scope = history_selection.window_scope;
        let history_window_limit = history_selection.window_limit;
        let history_window_source = history_selection.window_source;
        let history_window_turns_loaded = history_selection.turns_loaded;
        let allowed_tool_names = available_tools
            .iter()
            .map(|tool| tool.name.clone())
            .collect::<HashSet<_>>();
        let tool_schema_fingerprint = tool_capability_projection_fingerprint(&available_tools);
        runtime.append_original_audit_event(AuditEvent::legacy(
            "lineage_selected",
            serde_json::json!({
                "agent_id": agent_id,
                "model_override": &turn_model.model.override_model,
                "recovery_fallback_model": model_selection.fallback_model(),
                "model": &turn_model.model,
                "builtin_web_search_selection": builtin_web_search_selection,
                "tool_capability_projection": {
                    "policy": "static_agent_profile_runtime_route",
                    "pruning": "none",
                    "reason": "no provider-specific tool pruning declared",
                    "tool_count": available_tools.len(),
                    "tool_names": available_tools.iter().map(|tool| tool.name.clone()).collect::<Vec<_>>(),
                    "schema_fingerprint": tool_schema_fingerprint,
                },
            }),
        )).await?;
        if let Some(pending) = model_selection.fallback_model() {
            runtime
                .append_original_audit_event(AuditEvent::legacy(
                    "pending_model_promoted",
                    serde_json::json!({
                        "agent_id": agent_id,
                        "fallback_model": pending,
                    }),
                ))
                .await?;
        }

        loop {
            if let Err(err) = runtime.ensure_not_aborted().await {
                if let Some(aborted) = err.downcast_ref::<CurrentRunAborted>() {
                    runtime
                        .persist_turn_aborted_record(
                            &aborted.run_id,
                            &aborted.reason,
                            last_assistant_message.clone(),
                            turn_started_at.elapsed().as_millis() as u64,
                            persist_terminal,
                        )
                        .await?;
                }
                return Err(err);
            }
            round += 1;
            if let Some(max_tool_rounds) = loop_control.max_tool_rounds {
                if round > max_tool_rounds {
                    let final_text = format!(
                        "Stopped after reaching the maximum tool loop depth ({max_tool_rounds})."
                    );
                    let terminal = runtime
                        .persist_turn_terminal_record(
                            TurnTerminalKind::Aborted,
                            Some(final_text.clone()),
                            None,
                            turn_started_at.elapsed().as_millis() as u64,
                            None,
                            persist_terminal,
                        )
                        .await?;
                    return Ok(AgentLoopOutcome {
                        final_text,
                        final_citations: Vec::new(),
                        final_text_source_assistant_round_id: None,
                        turn_index: terminal.turn_index,
                        terminal,
                        should_sleep: false,
                        sleep_duration_ms: None,
                        allow_sleep_runnable_work_override: false,
                        terminal_kind: TurnTerminalKind::Aborted,
                        prepared_work_item_completion: None,
                        prepared_wait_for: None,
                        provider_recovery_message: None,
                        terminal_tool_executions: Vec::new(),
                    });
                }
            }
            if round > 1 && pending_completion_report.is_none() && pending_wait_report.is_none() {
                let tool_output_budget = turn_model
                    .model
                    .resolved_policy
                    .tool_output_truncation_estimated_tokens;
                let operator_budget = runtime
                    .operator_interjection_budget(
                        &effective_prompt,
                        &completed_rounds,
                        &available_tools,
                        tool_output_budget,
                        &[],
                        &[],
                        &[],
                    )
                    .await;
                if runtime
                    .append_operator_interjections_to_last_round(
                        agent_id,
                        round,
                        scheduler::InterjectionBoundary::BeforeProviderContinuation,
                        &mut completed_rounds,
                        operator_budget,
                    )
                    .await?
                {
                    clear_report_continuation_history(
                        &mut truncated_text_history,
                        &mut truncated_citation_history,
                    );
                }
                let context_config = runtime.current_context_config().await;
                let available_bytes = live_input_budget(
                    &effective_prompt,
                    &completed_rounds,
                    &available_tools,
                    &context_config,
                    tool_output_budget,
                    &compaction_constraints,
                    &active_compaction_cut,
                );
                let attached =
                    Box::pin(runtime.attach_live_inputs(agent_id, round, available_bytes, false))
                        .await?;
                if !attached.is_empty() {
                    clear_report_continuation_history(
                        &mut truncated_text_history,
                        &mut truncated_citation_history,
                    );
                    if let Some(last) = completed_rounds.last_mut() {
                        append_follow_up_user_texts(last, attached);
                    }
                }
            }

            // One sample per logical inference; request retries and budget
            // reprojection below must not read the clock again.
            let runtime_time = RuntimeTime::new(runtime.now(), time_timezone);
            let inference_time = runtime_time.render();
            let provider_round_started = std::time::Instant::now();
            let mut excluded_candidates = std::collections::BTreeSet::new();
            let mut reselected_attempts = None;
            let provider_round = match boxed_provider_round(|| async {
                let (turn_id, turn_index) = {
                    let guard = runtime.inner.agent.lock().await;
                    (
                        guard
                            .state
                            .current_turn_id
                            .clone()
                            .filter(|turn_id| !turn_id.trim().is_empty())
                            .unwrap_or_else(crate::ids::turn_id),
                        guard.state.turn_index,
                    )
                };
                let mut dispatch_ordinal: u64 = 0;
                let mut next_dispatch_reason = ProviderDispatchReason::Initial;
                let mut pending_context_retry: Option<PendingContextRetry> = None;
                'provider_round: loop {
                let context_build_started = Instant::now();
                let context_build_started_at = chrono::Utc::now();

                if round == 1 {
                    let pending_recovery = pending_context_retry.take();
                    let (
                        mut request,
                        mut context_management,
                        context_build_ms,
                        mut wire_budget,
                        context_retry_rejection,
                        context_retry_constraints,
                    ) = if let Some(recovery) = pending_recovery {
                        let context_management = {
                            let mut context_management =
                                context_management_diagnostic(provider.as_ref(), &recovery.request);
                            context_management["runtime_time"] = serde_json::json!({
                                "current_time": runtime_time.current_time(),
                                "timezone": runtime_time.timezone().to_string(),
                                "sample_fingerprint": format!("sha256:{:x}", Sha256::digest(inference_time.as_bytes())),
                            });
                            context_management["history_projection"] = projection_diagnostic(
                                &effective_prompt,
                                projection_selector,
                                projection_fallback_reason,
                                history_window_scope,
                                history_window_limit,
                                history_window_turns_loaded,
                                history_window_source,
                                projection_budget,
                                projection_outcome,
                            );
                            context_management
                        };
                        runtime.record_context_retry(agent_id, round, &recovery).await?;
                        context_length_recovery_attempts += 1;
                        context_length_recovery_state = ContextLengthRecoveryState::InFlight;
                        next_dispatch_reason = ProviderDispatchReason::Retry;
                        (
                            recovery.request,
                            context_management,
                            context_build_started.elapsed().as_millis() as u64,
                            Some(recovery.preview),
                            Some(recovery.rejection),
                            Some(recovery.committed_constraints),
                        )
                    } else {
                        let (request, context_management, context_build_ms) =
                            boxed_provider_round(|| async {
                                let request_build_started = std::time::Instant::now();
                                let request_build_started_at = chrono::Utc::now();
                                let mut request = build_initial_provider_turn_request(
                                    provider.as_ref(),
                                    &effective_prompt,
                                    available_tools.clone(),
                                    native_web_search.clone(),
                                    Some(runtime.inner.provider_session_id.clone()),
                                )?;
                                append_inference_time(&mut request.conversation, &inference_time);
                                crate::diagnostics::io_probe::context_request_prepared(agent_id);
                                crate::diagnostics::record_provider_request_build(
                                    request_build_started.elapsed(),
                                );
                                record_turn_local_span(
                                    trace_context.as_ref(),
                                    "holon.provider.request_build",
                                    agent_id,
                                    round,
                                    request_build_started_at,
                                );
                                let mut context_management =
                                    context_management_diagnostic(provider.as_ref(), &request);
                                context_management["runtime_time"] = serde_json::json!({
                                    "current_time": runtime_time.current_time(),
                                    "timezone": runtime_time.timezone().to_string(),
                                    "sample_fingerprint": format!("sha256:{:x}", Sha256::digest(inference_time.as_bytes())),
                                });
                                context_management["history_projection"] = projection_diagnostic(
                                    &effective_prompt,
                                    projection_selector,
                                    projection_fallback_reason,
                                    history_window_scope,
                                    history_window_limit,
                                    history_window_turns_loaded,
                                    history_window_source,
                                    projection_budget,
                                    projection_outcome,
                                );
                                let context_build_ms =
                                    context_build_started.elapsed().as_millis() as u64;
                                record_turn_local_span(
                                    trace_context.as_ref(),
                                    "holon.turn.context_build",
                                    agent_id,
                                    round,
                                    context_build_started_at,
                                );
                                Ok::<_, anyhow::Error>((
                                    request,
                                    context_management,
                                    context_build_ms,
                                ))
                            })
                            .await?;
                        let wire_budget = provider.preview_context_retry(&request, &request);
                        (
                            request,
                            context_management,
                            context_build_ms,
                            wire_budget,
                            None,
                            None,
                        )
                    };
                    let dispatch_started_at = Utc::now();
                    dispatch_ordinal += 1;
                    let request_id = format!("{turn_id}:{round}:{dispatch_ordinal}");
                    let dispatch_provider =
                        turn_model.model.effective_model.provider.as_str().to_string();
                    let dispatch_model_ref = turn_model.model.effective_model.as_string();
                    let round1_context_config = runtime.current_context_config().await;
                    let (_, effective_round1_trigger) = effective_projection_budgets(
                        turn_model.model.resolved_policy.context_window_tokens,
                        turn_model.model.resolved_policy.runtime_max_output_tokens,
                        round1_context_config.prompt_budget_estimated_tokens,
                        round1_context_config.compaction_trigger_estimated_tokens,
                    );
                    let mut projection_input = ProjectionInputEstimate::new(
                        &request.prompt_frame, &request.conversation, &request.tools,
                    );
                    let mut input_template = template_fingerprint(&request);
                    let (mut estimated_input_tokens, mut calibration_source) = projection_input
                        .estimate(input_budget_sample.as_ref().and_then(|sample| {
                            sample.for_request(
                                &dispatch_model_ref,
                                provider.transport_id(),
                                input_template,
                                active_compaction_cut.epoch,
                            )
                        }));
                    let mut provider_count = provider.count_request_input_tokens(&request).await;
                    let mut pre_send = PreSendInputBudgetEvaluation::evaluate(
                        turn_model.model.resolved_policy.context_window_tokens,
                        turn_model.model.resolved_policy.runtime_max_output_tokens,
                        effective_round1_trigger,
                        projection_input.original_tokens,
                        estimated_input_tokens,
                        calibration_source,
                        wire_budget.map(|budget| budget.candidate_input_tokens),
                        &provider_count,
                    );
                    let mut pre_send_decision = PreSendBudgetDecision::Allowed;
                    let mut pre_send_initial_effective_input = None;
                    let mut pre_send_compacted = false;
                    let mut pre_send_compaction_reason: Option<&str> = None;
                    if pre_send.output_headroom_insufficient {
                        pre_send_initial_effective_input = Some(pre_send.effective_input_tokens);
                        if let Some((
                            reprojected_prompt,
                            candidate_request,
                            previous_budget,
                            next_budget,
                        )) = prepare_pre_send_initial_reprojection(
                            provider.as_ref(),
                            &effective_prompt,
                            &available_tools,
                            native_web_search.as_ref(),
                            &runtime.inner.provider_session_id,
                            &inference_time,
                            projection_input,
                            &pre_send,
                        ) {
                            let deficit = pre_send.output_headroom_deficit_tokens;
                            runtime
                                .append_original_audit_event(AuditEvent::legacy(
                                    "turn_local_recent_turns_retry",
                                    serde_json::json!({
                                        "agent_id": agent_id,
                                        "round": round,
                                        "attempt": 1,
                                        "reason": "pre_send_output_headroom_insufficient",
                                        "previous_recent_turns_budget": previous_budget,
                                        "next_recent_turns_budget": next_budget,
                                        "deficit_estimated_tokens": deficit,
                                    }),
                                ))
                                .await?;
                            effective_prompt = reprojected_prompt;
                            request = candidate_request;
                            wire_budget = provider.preview_context_retry(&request, &request);
                            input_budget_sample = None;
                            projection_input = ProjectionInputEstimate::new(
                                &request.prompt_frame,
                                &request.conversation,
                                &request.tools,
                            );
                            input_template = template_fingerprint(&request);
                            (estimated_input_tokens, calibration_source) =
                                projection_input.estimate(None);
                            provider_count = provider.count_request_input_tokens(&request).await;
                            pre_send = PreSendInputBudgetEvaluation::evaluate(
                                turn_model.model.resolved_policy.context_window_tokens,
                                turn_model.model.resolved_policy.runtime_max_output_tokens,
                                effective_round1_trigger,
                                projection_input.original_tokens,
                                estimated_input_tokens,
                                calibration_source,
                                wire_budget.map(|budget| budget.candidate_input_tokens),
                                &provider_count,
                            );
                            context_management["history_projection"] = projection_diagnostic(
                                &effective_prompt,
                                projection_selector,
                                projection_fallback_reason,
                                history_window_scope,
                                history_window_limit,
                                history_window_turns_loaded,
                                history_window_source,
                                projection_budget,
                                projection_outcome,
                            );
                            pre_send_compacted = true;
                            pre_send_compaction_reason =
                                Some("pre_send_output_headroom_insufficient");
                            if !pre_send.output_headroom_insufficient {
                                pre_send_decision = PreSendBudgetDecision::CompactedAndAllowed;
                            }
                        }
                        if pre_send.output_headroom_insufficient {
                            let outcome = runtime
                                .persist_pre_send_budget_blocked_outcome(
                                    agent_id,
                                    round,
                                    &request_id,
                                    &pre_send,
                                    pre_send_initial_effective_input,
                                    pre_send_compacted,
                                    pre_send_compaction_reason,
                                    wire_budget,
                                    turn_started_at.elapsed().as_millis() as u64,
                                    persist_terminal,
                                )
                                .await?;
                            return Ok(ProviderRoundResult::Terminal(outcome));
                        }
                    }
                    runtime
                        .append_provider_request_started_event(
                            agent_id,
                            &request_id,
                            &turn_id,
                            turn_index,
                            round,
                            &dispatch_provider,
                            &dispatch_model_ref,
                            dispatch_started_at,
                            next_dispatch_reason,
                        )
                        .await?;
                    let (result, provider_started_at, provider_completed_at, provider_round_ms) =
                        Box::pin(runtime.complete_turn_with_cooling_recovery(
                            provider.clone(), request.clone(),
                            !completed_rounds.is_empty() || last_assistant_message.is_some(),
                            continuation_supports_candidate_reselection(&completed_rounds),
                            &mut excluded_candidates, reselected_attempts.as_ref(),
                            CoolingInputBoundary {
                                agent_id, round, prompt: &effective_prompt,
                                rounds: &mut completed_rounds, tools: &available_tools,
                                tool_output_budget: turn_model
                                    .model
                                    .resolved_policy
                                    .tool_output_truncation_estimated_tokens,
                            },
                        )).await;
                    let dispatch_timeline = match &result {
                        ProviderRoundDispatch::Completed(Ok((_, timeline)))
                        | ProviderRoundDispatch::Reselect(_, timeline)
                        | ProviderRoundDispatch::Interjected(timeline) => timeline.clone(),
                        ProviderRoundDispatch::Completed(Err(error)) => {
                            provider_attempt_timeline(error).cloned()
                        }
                    };
                    let observed = match &result {
                        ProviderRoundDispatch::Completed(Ok((response, timeline))) => {
                            remote_compaction_failed_last_round =
                                remote_compaction_failed_in_response(response);
                            last_round_remote_window_eligible = response
                                .request_diagnostics
                                .as_ref()
                                .and_then(|d| d.provider_transport.as_deref())
                                == Some("openai_responses");
                            post_response_remote_compaction_tokens =
                                post_response_remote_compaction_effective_tokens(response);
                            input_budget_sample = InputBudgetSample::observe(
                                &dispatch_model_ref, provider.transport_id(), input_template,
                                active_compaction_cut.epoch,
                                projection_input, response, timeline.as_ref(),
                            );
                            observed_input(response)
                        }
                        ProviderRoundDispatch::Completed(Err(error)) =>
                            holon_provider::provider::provider_error_normalized_token_usage(error)
                                .and_then(|usage| usize::try_from(usage.prompt_total()).ok())
                                .filter(|tokens| *tokens > 0),
                        _ => None,
                    };
                    let request_input = request_budget_diagnostics(
                        &request_id,
                        round,
                        &pre_send,
                        pre_send_decision,
                        pre_send_initial_effective_input,
                        pre_send_compacted,
                        pre_send_compaction_reason,
                        observed,
                        wire_budget,
                    );
                    context_management["request_input_budget"] = request_input.clone();
                    let dispatch_outcome = match &result {
                        ProviderRoundDispatch::Completed(Ok(_)) => {
                            ProviderRequestOutcome::Succeeded
                        }
                        ProviderRoundDispatch::Completed(Err(error))
                            if super::super::provider_admission::is_continuation_input_changed(
                                error,
                            ) || is_prompt_deletion_fence_rejected(error) =>
                        {
                            ProviderRequestOutcome::Aborted
                        }
                        ProviderRoundDispatch::Completed(Err(_)) => {
                            ProviderRequestOutcome::Failed
                        }
                        // A reselection happens because the dispatch failed on
                        // the route it was sent to.
                        ProviderRoundDispatch::Reselect(..) => ProviderRequestOutcome::Failed,
                        // The runtime abandoned this dispatch to apply pending
                        // operator input; the response is discarded.
                        ProviderRoundDispatch::Interjected(_) => ProviderRequestOutcome::Aborted,
                    };
                    runtime
                        .append_provider_request_finished_event(
                            agent_id,
                            &request_id,
                            &turn_id,
                            dispatch_started_at,
                            next_dispatch_reason,
                            &dispatch_provider,
                            &dispatch_model_ref,
                            dispatch_outcome,
                            dispatch_timeline.as_ref(),
                            provider_completed_at,
                            provider_round_ms,
                            request_input,
                        )
                        .await?;
                    // Only an implicit fallback inside one dispatch is reported
                    // here; an explicit reselection has its own switch branch.
                    if let Some((to_provider, to_model_ref, reason)) = fallback_switch(
                        &result,
                        &dispatch_model_ref,
                        dispatch_timeline.as_ref(),
                    ) {
                        provider_switch_ordinal += 1;
                        runtime
                            .append_provider_switch_event(
                                agent_id,
                                &turn_id,
                                turn_index,
                                round,
                                provider_switch_ordinal,
                                &dispatch_provider,
                                &dispatch_model_ref,
                                &to_provider,
                                &to_model_ref,
                                reason,
                            )
                            .await?;
                    }
                    let result = match result {
                        ProviderRoundDispatch::Completed(result) => result,
                        ProviderRoundDispatch::Interjected(timeline) => {
                            if let Some(committed) = context_retry_constraints.as_ref() {
                                compaction_constraints.tighten_from(committed);
                            }
                            // Carried into the next dispatch and recorded once
                            // with the terminal timeline. Recording here as well
                            // writes a second row for the same attempts.
                            reselected_attempts = timeline;
                            next_dispatch_reason = ProviderDispatchReason::AfterInterjection;
                            continue 'provider_round;
                        }
                        ProviderRoundDispatch::Reselect(model, timeline) => {
                            if let Some(committed) = context_retry_constraints.as_ref() {
                                compaction_constraints.tighten_from(committed);
                            }
                            remote_compaction_failed_last_round = false;
                            last_round_remote_window_eligible = false;
                            post_response_remote_compaction_tokens = None;
                            reselected_attempts = timeline;
                            input_budget_sample = None;
                            let from_model = turn_model.model.effective_model.clone();
                            runtime.reconfigure_provider_for_turn(Some(&model)).await?;
                            (provider, available_tools, _, native_web_search, _) = runtime
                                .provider_tool_selection_for_turn(Some(&model)).await?;
                            turn_model = runtime
                                .rematerialize_reselected_turn_model(agent_id, &model)
                                .await?;
                            let context_config = runtime.current_context_config().await;
                            projection_budget = effective_prompt.history_reprojection_budget(
                                context_config.turn_projection_budget(),
                            );
                            provider_switch_ordinal += 1;
                            runtime
                                .append_provider_switch_event(
                                    agent_id,
                                    &turn_id,
                                    turn_index,
                                    round,
                                    provider_switch_ordinal,
                                    from_model.provider.as_str(),
                                    &from_model.as_string(),
                                    model.provider.as_str(),
                                    &model.as_string(),
                                    ProviderSwitchReason::from_failure_kind(
                                        reselected_attempts
                                            .as_ref()
                                            .and_then(provider_timeline_failure_kind),
                                    ),
                                )
                                .await?;
                            next_dispatch_reason = ProviderDispatchReason::AfterSwitch;
                            continue 'provider_round;
                        }
                    };
                    record_provider_round_span(
                        trace_context.as_ref(),
                        agent_id,
                        round,
                        provider_started_at,
                        &result,
                    );
                    runtime
                        .record_provider_attempt_usage(
                            agent_id,
                            round,
                            usage_ledger_terminal_timeline(&result),
                            trace_context.as_ref(),
                        )
                        .await?;
                    // An aborted dispatch keeps the runtime's control-flow
                    // error, so the attempts carried from an earlier dispatch of
                    // the same round never merge into it. Record them here
                    // instead of losing their rows; every other terminal result
                    // already carries them merged, and recording there too would
                    // double count.
                    if usage_ledger_carried_rows_are_unmerged(&result) {
                        runtime
                            .record_provider_attempt_usage(
                                agent_id,
                                round,
                                reselected_attempts.as_ref(),
                                trace_context.as_ref(),
                            )
                            .await?;
                    }
                    if result.as_ref().err().is_some_and(|error| error.downcast_ref::<CurrentRunAborted>().is_some()) {
                        if let Some(timeline) = reselected_attempts.as_ref() {
                            runtime.append_provider_attempt_failure_events(agent_id, round, timeline).await?;
                        }
                    }
                    break Ok(match result {
                        Ok((response, attempt_timeline)) => {
                            if let Some(committed) = context_retry_constraints.as_ref() {
                                compaction_constraints.tighten_from(committed);
                            }
                            if context_retry_rejection.is_some()
                                || matches!(
                                    context_length_recovery_state,
                                    ContextLengthRecoveryState::InFlight
                                )
                            {
                                context_length_recovery_state =
                                    ContextLengthRecoveryState::SucceededEarlierRound {
                                        recovered_round: round,
                                    };
                            }
                            let identities = if runtime.active_provider_admission()?.is_some() {
                                Vec::new()
                            } else if let Some(timeline) = attempt_timeline.as_ref() {
                                provider_quota_incident_identities_to_resolve(timeline, agent_id)?
                            } else {
                                provider_quota_clean_success_identities(
                                    provider.as_ref(),
                                    agent_id,
                                    &turn_model.model.effective_model,
                                )?
                            };
                            for (identity_key, model_ref) in identities {
                                let resolved = runtime
                                    .inner
                                    .runtime_db
                                    .resolve_provider_quota_incident(
                                    &identity_key,
                                    &runtime.now().to_rfc3339(),
                                )?;
                                if resolved {
                                    runtime.append_original_audit_event(AuditEvent::legacy(
                                            "provider_quota_resolved",
                                            serde_json::json!({
                                                "agent_id": agent_id,
                                                "round": round,
                                                "identity_key": identity_key,
                                                "model_ref": model_ref,
                                            }),
                                        )).await?;
                                }
                            }
                            ProviderRoundResult::Completed((
                                response,
                                attempt_timeline,
                                context_management
                                    .as_object()
                                    .cloned()
                                    .unwrap_or_default(),
                                context_build_ms,
                                provider_started_at,
                                provider_completed_at,
                                provider_round_ms,
                                None,
                            ))
                        }
                        Err(err) => {
                            if let Some(committed) = context_retry_constraints.as_ref() {
                                compaction_constraints.tighten_from(committed);
                            }
                            if let Some(aborted) = err.downcast_ref::<CurrentRunAborted>() {
                                runtime
                                    .persist_turn_aborted_record(
                                        &aborted.run_id,
                                        &aborted.reason,
                                        last_assistant_message.clone(),
                                        turn_started_at.elapsed().as_millis() as u64,
                                        persist_terminal,
                                    )
                                    .await?;
                                return Err(err);
                            }
                            if crate::provider::is_dispatch_guard_rejected(&err) {
                                if let Some(timeline) = provider_attempt_timeline(&err) {
                                    runtime.append_provider_attempt_failure_events(agent_id, round, timeline).await?;
                                }
                                if is_prompt_deletion_fence_rejected(&err) {
                                    runtime
                                        .persist_turn_terminal_record(
                                            TurnTerminalKind::Aborted,
                                            last_assistant_message.clone(),
                                            Some(TurnNoBriefReason::Aborted),
                                            turn_started_at.elapsed().as_millis() as u64,
                                            None,
                                            persist_terminal,
                                        )
                                        .await?;
                                    return Err(err);
                                }
                                if let Some(rejection) = context_retry_rejection.as_ref() {
                                    let outcome = runtime.maybe_handle_context_length_exceeded(
                                        agent_id, round, rejection,
                                        turn_started_at.elapsed().as_millis() as u64, persist_terminal,
                                        &completed_rounds, ContextLengthExceededPhase::NotRetried,
                                        "the smaller request was not admitted",
                                    ).await?.expect("pending context retry requires a context rejection");
                                    return Ok(ProviderRoundResult::Terminal(outcome));
                                }
                                return Err(err);
                            }
                            let mut not_retried_reason: Option<&'static str> = None;
                            let err = if provider_error_is_http_context_length_exceeded(&err)
                                && context_length_recovery_attempts < CONTEXT_LENGTH_RECOVERY_MAX_RETRIES
                                && provider_error_is_safe_for_context_recovery(&err)
                            {
                                match prepare_initial_context_recovery_candidate(
                                    provider.as_ref(),
                                    &effective_prompt,
                                    &available_tools,
                                    native_web_search.as_ref(),
                                    &runtime.inner.provider_session_id,
                                    &inference_time,
                                    &request,
                                    wire_budget.map(|budget| budget.candidate_input_tokens),
                                    err,
                                ) {
                                    Ok((recovered_prompt, prepared)) => {
                                        effective_prompt = recovered_prompt;
                                        pending_context_retry = Some(prepared);
                                        input_budget_sample = None;
                                        continue 'provider_round;
                                    }
                                    Err((err, reason)) => {
                                        not_retried_reason = Some(reason);
                                        err
                                    }
                                }
                            } else {
                                err
                            };
                            if let Some(timeline) = provider_attempt_timeline(&err) {
                                runtime
                                    .append_provider_attempt_failure_events(
                                        agent_id, round, timeline,
                                    )
                                    .await?;
                            }
                            let (phase, reason) = match not_retried_reason {
                                Some(reason) => (ContextLengthExceededPhase::NotRetried, reason),
                                None => context_length_exceeded_disposition(
                                    &err,
                                    context_retry_rejection.is_some(),
                                    context_length_recovery_state,
                                ),
                            };
                            if let Some(outcome) = runtime
                                .maybe_handle_context_length_exceeded(
                                    agent_id,
                                    round,
                                    &err,
                                    turn_started_at.elapsed().as_millis() as u64,
                                    persist_terminal,
                                    &completed_rounds,
                                    phase,
                                    reason,
                                )
                                .await?
                            {
                                return Ok(ProviderRoundResult::Terminal(outcome));
                            }
                            if let Some(outcome) = runtime
                                .maybe_defer_provider_lineage_failure(
                                    agent_id,
                                    round,
                                    &err,
                                    provider_recovery.as_ref(),
                                    last_assistant_message.clone(),
                                    turn_started_at.elapsed().as_millis() as u64,
                                    !completed_rounds.is_empty()
                                        || last_assistant_message.is_some(),
                                    persist_terminal,
                                )
                                .await?
                            {
                                return Ok(ProviderRoundResult::Terminal(outcome));
                            }
                            runtime
                                .persist_turn_terminal_record(
                                    TurnTerminalKind::Aborted,
                                    last_assistant_message.clone(),
                                    Some(TurnNoBriefReason::Aborted),
                                    turn_started_at.elapsed().as_millis() as u64,
                                    None,
                                    persist_terminal,
                                )
                                .await?;
                            return Err(err);
                        }
                    });
                } else {
                    let pending_recovery = pending_context_retry.take();
                    let (
                        mut request_resources,
                        mut turn_local_compaction,
                        mut request,
                        mut context_management,
                        context_build_ms,
                        mut wire_budget,
                        context_retry_rejection,
                        mut context_retry_constraints,
                    ) = if let Some(recovery) = pending_recovery {
                        let context_config = runtime.current_context_config().await;
                        let turn_local_compaction = recovery
                            .projection_compaction
                            .as_ref()
                            .map(compaction_stats_to_json);
                        if let Some(compaction_json) = turn_local_compaction.as_ref() {
                            let mut event_data = compaction_json.clone();
                            event_data["agent_id"] = agent_id.into();
                            event_data["round"] = round.into();
                            runtime
                                .append_original_audit_event(AuditEvent::legacy(
                                    "turn_local_compaction_applied",
                                    event_data,
                                ))
                                .await?;
                        }
                        if recovery.committed_cut.epoch > active_compaction_cut.epoch {
                            if let Some(scope) =
                                crate::provider::ContinuationScopeId::new(agent_id).as_ref()
                            {
                                provider.reset_remote_continuation_state(scope);
                            }
                        }
                        let mut context_management =
                            context_management_diagnostic(provider.as_ref(), &recovery.request);
                        context_management["runtime_time"] = serde_json::json!({
                            "current_time": runtime_time.current_time(),
                            "timezone": runtime_time.timezone().to_string(),
                            "sample_fingerprint": format!("sha256:{:x}", Sha256::digest(inference_time.as_bytes())),
                        });
                        context_management["history_projection"] = projection_diagnostic(
                            &effective_prompt,
                            projection_selector,
                            projection_fallback_reason,
                            history_window_scope,
                            history_window_limit,
                            history_window_turns_loaded,
                            history_window_source,
                            projection_budget,
                            projection_outcome,
                        );
                        runtime.record_context_retry(agent_id, round, &recovery).await?;
                        context_length_recovery_attempts += 1;
                        context_length_recovery_state = ContextLengthRecoveryState::InFlight;
                        next_dispatch_reason = ProviderDispatchReason::Retry;
                        let tools = recovery.request.tools.clone();
                        let request_compaction_epoch = recovery.committed_cut.epoch;
                        let last_round_degraded = recovery
                            .projection_compaction
                            .as_ref()
                            .is_some_and(|stats| stats.last_round_degraded);
                        (
                            ProviderContinuationRequestResources {
                                projection_compaction: recovery.projection_compaction,
                                candidate_cut: recovery.committed_cut,
                                request_compaction_epoch,
                                last_round_degraded,
                                tools,
                                runtime_reminder: None,
                                _turn_budget: None,
                                effective_compaction_trigger: context_config
                                    .compaction_trigger_estimated_tokens,
                                remote_compaction_active: false,
                                context_config,
                            },
                            turn_local_compaction,
                            recovery.request,
                            context_management,
                            context_build_started.elapsed().as_millis() as u64,
                            Some(recovery.preview),
                            Some(recovery.rejection),
                            Some(recovery.committed_constraints),
                        )
                    } else {
                    let request_build = boxed_provider_round(|| async {
                        let context_config = runtime.current_context_config().await;
                        let (turn_index, turn_budget) = {
                            let guard = runtime.inner.agent.lock().await;
                            (guard.state.turn_index, guard.state.turn_budget.clone())
                        };
                        let mut prompt_frame = build_provider_prompt_frame(&effective_prompt);
                        let budget_warning = if let Some(budget) = turn_budget.as_ref() {
                            let turns_elapsed = turn_index.saturating_sub(budget.run_start_turn_index);

                            if turns_elapsed >= budget.max_turns.saturating_sub(1) {
                                let warning =
                                    build_turn_budget_warning(budget.max_turns, turns_elapsed);
                                runtime.append_original_audit_event(AuditEvent::legacy(
                                "turn_budget_warning_injected",
                                serde_json::json!({
                                    "agent_id": agent_id,
                                    "round": round,
                                    "max_turns": budget.max_turns,
                                    "turns_elapsed": turns_elapsed,
                                    "text_preview": truncate_preview(&warning, ROUND_TEXT_PREVIEW_LIMIT),
                                }),
                            )).await?;
                                Some(warning)
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        let runtime_reminder = budget_warning;
                        let mut recent_turns_budget = effective_prompt.recent_turns_initial_budget();
                        let mut recent_turns_retry_attempts = 0usize;
                        let request_tools = available_tools.clone();
                        let continuation_scope = crate::provider::ContinuationScopeId::new(agent_id);
                        let remote_window_state = if remote_compaction_failed_last_round
                            || !last_round_remote_window_eligible
                        {
                            None
                        } else {
                            continuation_scope
                                .as_ref()
                                .and_then(|scope| provider.remote_compaction_window_state(scope))
                                .filter(|state| state.active)
                        };
                        let (
                            effective_compaction_trigger,
                            active_tail_tool_output_trigger,
                            remote_window_effective_tokens,
                        ) = if let Some(remote_state) = remote_window_state {
                            let hard_floor_trigger =
                                holon_domain::default_openai_remote_local_fallback_trigger_estimated_tokens(
                                    context_config.prompt_budget_estimated_tokens,
                                );
                            let remote_effective = remote_window_effective_tokens_for_next_round(
                                remote_state,
                                &completed_rounds,
                                post_response_remote_compaction_tokens,
                            );
                            (
                                hard_floor_trigger,
                                Some(usize::MAX),
                                remote_effective,
                            )
                        } else {
                            (
                                context_config.compaction_trigger_estimated_tokens,
                                None,
                                None,
                            )
                        };
                        let output_headroom_input_ceiling = turn_model
                            .model
                            .resolved_policy
                            .context_window_tokens
                            .and_then(|window| {
                                let requested_output = turn_model
                                    .model
                                    .resolved_policy
                                    .runtime_max_output_tokens
                                    as usize;
                                (requested_output < window)
                                    .then(|| window.saturating_sub(requested_output))
                            });
                        let (
                            effective_prompt_budget,
                            effective_compaction_trigger,
                        ) = effective_projection_budgets(
                            turn_model.model.resolved_policy.context_window_tokens,
                            turn_model.model.resolved_policy.runtime_max_output_tokens,
                            context_config.prompt_budget_estimated_tokens,
                            effective_compaction_trigger,
                        );
                        let (projection, candidate_cut) = loop {
                            let mut candidate_cut = active_compaction_cut.clone();
                            let template = fingerprint(&prompt_frame, &request_tools);
                            let candidate_model = turn_model.model.effective_model.as_string();
                            match build_turn_local_projection_with_hysteresis(
                                &prompt_frame,
                                &completed_rounds,
                                &request_tools,
                                TurnLocalProjectionOptions {
                                    // Turn-local continuation projection covers the complete provider request.
                                    // The bounded turn projection budget only applies to initial recent_turns.
                                    request_prompt_budget: effective_prompt_budget,
                                    compaction_trigger_budget: effective_compaction_trigger,
                                    keep_recent_budget: context_config
                                        .compaction_keep_recent_estimated_tokens,
                                    tool_output_budget: turn_model
                                        .model
                                        .resolved_policy
                                        .tool_output_truncation_estimated_tokens,
                                    output_headroom_input_ceiling,
                                    calibrated_positive_delta_tokens: 0,
                                    active_tail_tool_output_trigger,
                                    remote_window_effective_tokens,
                                },
                                runtime_reminder.as_deref(),
                                Some(&inference_time),
                                &compaction_constraints,
                                &mut candidate_cut,
                                |projection_estimate, epoch| {
                                    projection_estimate
                                        .estimate(input_budget_sample.as_ref().and_then(|sample| {
                                            sample.for_request(
                                                &candidate_model,
                                                provider.transport_id(),
                                                template,
                                                epoch,
                                            )
                                        }))
                                        .0
                                },
                            ) {
                                TurnLocalProjectionOutcome::Projection(projection) => {
                                    break (projection, candidate_cut);
                                }
                                TurnLocalProjectionOutcome::BaselineOverBudget(diagnostics)
                                    if diagnostics.reason == "minimum_exact_round_unfit"
                                        && recent_turns_retry_attempts < RECENT_TURNS_RETRY_LIMIT
                                        && recent_turns_budget.is_some() =>
                                {
                                    let current_budget = recent_turns_budget.unwrap_or_default();
                                    let deficit = diagnostics
                                        .minimum_projection_estimated_tokens
                                        .saturating_sub(diagnostics.effective_budget_estimated_tokens);
                                    let next_budget = current_budget.saturating_sub(
                                        deficit.saturating_add(RECENT_TURNS_RETRY_SAFETY_MARGIN_TOKENS),
                                    );
                                    if next_budget == current_budget {
                                        recent_turns_budget = None;
                                        continue;
                                    }
                                    let Some(reprojected_prompt) = effective_prompt
                                        .reproject_recent_turns(
                                            next_budget,
                                            &request_tools,
                                        )
                                    else {
                                        recent_turns_budget = None;
                                        continue;
                                    };
                                    recent_turns_retry_attempts += 1;
                                    runtime.append_original_audit_event(AuditEvent::legacy(
                                    "turn_local_recent_turns_retry",
                                    serde_json::json!({
                                        "agent_id": agent_id,
                                        "round": round,
                                        "attempt": recent_turns_retry_attempts,
                                        "reason": &diagnostics.reason,
                                        "previous_recent_turns_budget": current_budget,
                                        "next_recent_turns_budget": next_budget,
                                        "deficit_estimated_tokens": deficit,
                                        "previous_context_attachment_estimated_tokens": diagnostics.context_attachment_estimated_tokens,
                                    }),
                                )).await?;
                                    effective_prompt = reprojected_prompt;
                                    prompt_frame = build_provider_prompt_frame(&effective_prompt);
                                    input_budget_sample = None;
                                    recent_turns_budget = Some(next_budget);
                                }
                                TurnLocalProjectionOutcome::BaselineOverBudget(diagnostics) => {
                                    runtime.append_original_audit_event(AuditEvent::legacy(
                                    "turn_local_baseline_over_budget",
                                    serde_json::json!({
                                        "agent_id": agent_id,
                                        "round": round,
                                        "reason": &diagnostics.reason,
                                        "estimated_baseline_tokens": diagnostics.estimated_baseline_tokens,
                                        "minimum_exact_round_estimated_tokens": diagnostics.minimum_exact_round_estimated_tokens,
                                        "minimum_projection_estimated_tokens": diagnostics.minimum_projection_estimated_tokens,
                                        "effective_budget_estimated_tokens": diagnostics.effective_budget_estimated_tokens,
                                        "tool_overhead_estimated_tokens": diagnostics.tool_overhead_estimated_tokens,
                                        "system_prompt_estimated_tokens": diagnostics.system_prompt_estimated_tokens,
                                        "context_attachment_estimated_tokens": diagnostics.context_attachment_estimated_tokens,
                                        "recent_turns_retry_attempts": recent_turns_retry_attempts,
                                        "final_recent_turns_budget": recent_turns_budget,
                                    }),
                                )).await?;
                                    let final_text = format!(
                                    "Turn stopped because the continuation baseline exceeded the prompt budget after {} recent-turns recovery attempt(s) (reason={}, estimated_baseline_tokens={}, minimum_projection_estimated_tokens={}, effective_budget_estimated_tokens={}, tool_overhead_estimated_tokens={}).",
                                    recent_turns_retry_attempts,
                                    diagnostics.reason,
                                    diagnostics.estimated_baseline_tokens,
                                    diagnostics.minimum_projection_estimated_tokens,
                                    diagnostics.effective_budget_estimated_tokens,
                                    diagnostics.tool_overhead_estimated_tokens,
                                );
                                    let terminal = runtime
                                        .persist_turn_terminal_record(
                                            TurnTerminalKind::BaselineOverBudget,
                                            Some(final_text.clone()),
                                            None,
                                            turn_started_at.elapsed().as_millis() as u64,
                                            None,
                                            persist_terminal,
                                        )
                                        .await?;
                                    return Ok(ProviderRequestBuild::Terminal(AgentLoopOutcome {
                                        final_text,
                                        final_citations: Vec::new(),
                                        final_text_source_assistant_round_id: None,
                                        turn_index: terminal.turn_index,
                                        terminal,
                                        should_sleep: false,
                                        sleep_duration_ms: None,
                                        allow_sleep_runnable_work_override: false,
                                        terminal_kind: TurnTerminalKind::BaselineOverBudget,
                                        prepared_work_item_completion: None,
                                        prepared_wait_for: None,
                                        provider_recovery_message: None,
                                        terminal_tool_executions: Vec::new(),
                                    }));
                                }
                            }
                        };
                        if projection.cut_advanced {
                            if let Some(scope) = continuation_scope.as_ref() {
                                provider.reset_remote_continuation_state(scope);
                            }
                        }
                        let turn_local_compaction = projection
                            .compaction
                            .as_ref()
                            .map(compaction_stats_to_json);
                        if let Some(compaction_json) = turn_local_compaction.as_ref() {
                            let mut event_data = compaction_json.clone();
                            event_data["agent_id"] = agent_id.into();
                            event_data["round"] = round.into();
                            runtime
                                .append_original_audit_event(AuditEvent::legacy(
                                    "turn_local_compaction_applied",
                                    event_data,
                                ))
                                .await?;
                        }
                        let request_build_started_at = chrono::Utc::now();
                        let request = build_continuation_request(
                            continuation_scope,
                            Some(runtime.inner.provider_session_id.clone()),
                            prompt_frame,
                            projection.conversation,
                            request_tools.clone(),
                            native_web_search.clone(),
                        );
                        record_turn_local_span(
                            trace_context.as_ref(),
                            "holon.provider.request_build",
                            agent_id,
                            round,
                            request_build_started_at,
                        );
                        let mut context_management =
                            context_management_diagnostic(provider.as_ref(), &request);
                        context_management["runtime_time"] = serde_json::json!({
                            "current_time": runtime_time.current_time(),
                            "timezone": runtime_time.timezone().to_string(),
                            "sample_fingerprint": format!("sha256:{:x}", Sha256::digest(inference_time.as_bytes())),
                        });
                        context_management["history_projection"] = projection_diagnostic(
                            &effective_prompt,
                            projection_selector,
                            projection_fallback_reason,
                            history_window_scope,
                            history_window_limit,
                            history_window_turns_loaded,
                            history_window_source,
                            projection_budget,
                            projection_outcome,
                        );
                        let context_build_ms = context_build_started.elapsed().as_millis() as u64;
                        record_turn_local_span(
                            trace_context.as_ref(),
                            "holon.turn.context_build",
                            agent_id,
                            round,
                            context_build_started_at,
                        );
                        let request_compaction_epoch = projection.active_cut_epoch;
                        let last_round_degraded = projection
                            .compaction
                            .as_ref()
                            .is_some_and(|stats| stats.last_round_degraded);
                        let remote_compaction_active =
                            remote_window_state.is_some() && !projection.cut_advanced;
                        Ok::<_, anyhow::Error>(ProviderRequestBuild::Ready((
                            ProviderContinuationRequestResources {
                                projection_compaction: projection.compaction,
                                candidate_cut,
                                request_compaction_epoch,
                                last_round_degraded,
                                tools: request_tools,
                                runtime_reminder,
                                _turn_budget: turn_budget,
                                context_config,
                                effective_compaction_trigger,
                                remote_compaction_active,
                            },
                            turn_local_compaction,
                            request,
                            context_management,
                            context_build_ms,
                        )))
                    })
                    .await?;
                    let (
                        request_resources,
                        turn_local_compaction,
                        request,
                        context_management,
                        context_build_ms,
                    ) = match request_build {
                        ProviderRequestBuild::Ready(request) => request,
                        ProviderRequestBuild::Terminal(outcome) => {
                            return Ok(ProviderRoundResult::Terminal(outcome));
                        }
                    };
                    let wire_budget = provider.preview_context_retry(&request, &request);
                    (
                        request_resources,
                        turn_local_compaction,
                        request,
                        context_management,
                        context_build_ms,
                        wire_budget,
                        None,
                        None,
                    )
                    };
                    let dispatch_started_at = Utc::now();
                    dispatch_ordinal += 1;
                    let request_id = format!("{turn_id}:{round}:{dispatch_ordinal}");
                    let dispatch_provider =
                        turn_model.model.effective_model.provider.as_str().to_string();
                    let dispatch_model_ref = turn_model.model.effective_model.as_string();
                    let (effective_prompt_budget, effective_trigger_budget) =
                        effective_projection_budgets(
                            turn_model.model.resolved_policy.context_window_tokens,
                            turn_model.model.resolved_policy.runtime_max_output_tokens,
                            request_resources.context_config.prompt_budget_estimated_tokens,
                            request_resources.effective_compaction_trigger,
                        );
                    let mut projection_input = ProjectionInputEstimate::new(
                        &request.prompt_frame,
                        &request.conversation,
                        &request.tools,
                    );
                    let mut input_template = template_fingerprint(&request);
                    let (mut estimated_input_tokens, mut calibration_source) = projection_input
                        .estimate(input_budget_sample.as_ref().and_then(|sample| {
                            sample.for_request(
                                &dispatch_model_ref,
                                provider.transport_id(),
                                input_template,
                                request_resources.request_compaction_epoch,
                            )
                        }));
                    let mut provider_count = provider.count_request_input_tokens(&request).await;
                    let mut pre_send = PreSendInputBudgetEvaluation::evaluate(
                        turn_model.model.resolved_policy.context_window_tokens,
                        turn_model.model.resolved_policy.runtime_max_output_tokens,
                        effective_trigger_budget,
                        projection_input.original_tokens,
                        estimated_input_tokens,
                        calibration_source,
                        wire_budget.map(|budget| budget.candidate_input_tokens),
                        &provider_count,
                    );
                    let mut pre_send_decision = PreSendBudgetDecision::Allowed;
                    let mut pre_send_initial_effective_input = None;
                    let needs_pre_send_compaction = !request_resources.remote_compaction_active
                        && (pre_send.output_headroom_insufficient
                            || (pre_send.exceeds_compaction_trigger
                                && turn_local_compaction.is_none()
                                && request_resources.candidate_cut.cut_round
                                    < completed_rounds.len().saturating_sub(1)));
                    if needs_pre_send_compaction {
                        pre_send_initial_effective_input = Some(pre_send.effective_input_tokens);
                        let active_constraints = context_retry_constraints
                            .as_ref()
                            .unwrap_or(&compaction_constraints);
                        if let Some(compacted) = prepare_pre_send_continuation_compaction(
                            agent_id,
                            &effective_prompt,
                            &completed_rounds,
                            &request_resources.tools,
                            native_web_search.as_ref(),
                            &runtime.inner.provider_session_id,
                            request_resources.runtime_reminder.as_deref(),
                            &inference_time,
                            effective_prompt_budget,
                            effective_trigger_budget,
                            request_resources
                                .context_config
                                .compaction_keep_recent_estimated_tokens,
                            turn_model
                                .model
                                .resolved_policy
                                .tool_output_truncation_estimated_tokens,
                            active_constraints,
                            &active_compaction_cut,
                            projection_input,
                            &pre_send,
                        ) {
                            if compacted.cut_advanced {
                                if let Some(scope) =
                                    crate::provider::ContinuationScopeId::new(agent_id)
                                {
                                    provider.reset_remote_continuation_state(&scope);
                                }
                            }
                            if let Some((previous_budget, next_budget)) =
                                compacted.recent_turns_reprojected
                            {
                                runtime
                                    .append_original_audit_event(AuditEvent::legacy(
                                        "turn_local_recent_turns_retry",
                                        serde_json::json!({
                                            "agent_id": agent_id,
                                            "round": round,
                                            "attempt": 1,
                                            "reason": "pre_send_output_headroom_insufficient",
                                            "previous_recent_turns_budget": previous_budget,
                                            "next_recent_turns_budget": next_budget,
                                            "deficit_estimated_tokens": pre_send.output_headroom_deficit_tokens,
                                        }),
                                    ))
                                    .await?;
                                effective_prompt = compacted.effective_prompt;
                                context_management["history_projection"] = projection_diagnostic(
                                    &effective_prompt,
                                    projection_selector,
                                    projection_fallback_reason,
                                    history_window_scope,
                                    history_window_limit,
                                    history_window_turns_loaded,
                                    history_window_source,
                                    projection_budget,
                                    projection_outcome,
                                );
                            }
                            let compacted_json = compacted
                                .projection_compaction
                                .as_ref()
                                .map(compaction_stats_to_json);
                            if let Some(compaction_json) = compacted_json.as_ref() {
                                let mut event_data = compaction_json.clone();
                                event_data["agent_id"] = agent_id.into();
                                event_data["round"] = round.into();
                                runtime
                                    .append_original_audit_event(AuditEvent::legacy(
                                        "turn_local_compaction_applied",
                                        event_data,
                                    ))
                                    .await?;
                            }
                            turn_local_compaction = compacted_json.or(turn_local_compaction);
                            request_resources.projection_compaction =
                                compacted.projection_compaction;
                            request_resources.candidate_cut = compacted.candidate_cut;
                            request_resources.request_compaction_epoch =
                                compacted.request_compaction_epoch;
                            request_resources.last_round_degraded = compacted.last_round_degraded;
                            if !compacted.committed_constraints.is_empty() {
                                match context_retry_constraints.as_mut() {
                                    Some(existing) => {
                                        existing.tighten_from(&compacted.committed_constraints);
                                    }
                                    None => {
                                        context_retry_constraints =
                                            Some(compacted.committed_constraints);
                                    }
                                }
                            }
                            request = compacted.request;
                            wire_budget = provider.preview_context_retry(&request, &request);
                            projection_input = ProjectionInputEstimate::new(
                                &request.prompt_frame,
                                &request.conversation,
                                &request.tools,
                            );
                            input_template = template_fingerprint(&request);
                            (estimated_input_tokens, calibration_source) = projection_input
                                .estimate(input_budget_sample.as_ref().and_then(|sample| {
                                    sample.for_request(
                                        &dispatch_model_ref,
                                        provider.transport_id(),
                                        input_template,
                                        request_resources.request_compaction_epoch,
                                    )
                                }));
                            provider_count = provider.count_request_input_tokens(&request).await;
                            pre_send = PreSendInputBudgetEvaluation::evaluate(
                                turn_model.model.resolved_policy.context_window_tokens,
                                turn_model.model.resolved_policy.runtime_max_output_tokens,
                                effective_trigger_budget,
                                projection_input.original_tokens,
                                estimated_input_tokens,
                                calibration_source,
                                wire_budget.map(|budget| budget.candidate_input_tokens),
                                &provider_count,
                            );
                            if !pre_send.output_headroom_insufficient {
                                pre_send_decision = PreSendBudgetDecision::CompactedAndAllowed;
                            }
                        }
                        if pre_send.output_headroom_insufficient {
                            let compaction_trigger_reason = request_resources
                                .projection_compaction
                                .as_ref()
                                .map(|stats| stats.trigger_reason);
                            let outcome = runtime
                                .persist_pre_send_budget_blocked_outcome(
                                    agent_id,
                                    round,
                                    &request_id,
                                    &pre_send,
                                    pre_send_initial_effective_input,
                                    turn_local_compaction.is_some(),
                                    compaction_trigger_reason,
                                    wire_budget,
                                    turn_started_at.elapsed().as_millis() as u64,
                                    persist_terminal,
                                )
                                .await?;
                            return Ok(ProviderRoundResult::Terminal(outcome));
                        }
                    }
                    runtime
                        .append_provider_request_started_event(
                            agent_id,
                            &request_id,
                            &turn_id,
                            turn_index,
                            round,
                            &dispatch_provider,
                            &dispatch_model_ref,
                            dispatch_started_at,
                            next_dispatch_reason,
                        )
                        .await?;
                    let (result, provider_started_at, provider_completed_at, provider_round_ms) =
                        Box::pin(runtime.complete_turn_with_cooling_recovery(
                            provider.clone(), request.clone(),
                            !completed_rounds.is_empty() || last_assistant_message.is_some(),
                            continuation_supports_candidate_reselection(&completed_rounds),
                            &mut excluded_candidates, reselected_attempts.as_ref(),
                            CoolingInputBoundary {
                                agent_id, round, prompt: &effective_prompt,
                                rounds: &mut completed_rounds, tools: &available_tools,
                                tool_output_budget: turn_model
                                    .model
                                    .resolved_policy
                                    .tool_output_truncation_estimated_tokens,
                            },
                        )).await;
                    let dispatch_timeline = match &result {
                        ProviderRoundDispatch::Completed(Ok((_, timeline)))
                        | ProviderRoundDispatch::Reselect(_, timeline)
                        | ProviderRoundDispatch::Interjected(timeline) => timeline.clone(),
                        ProviderRoundDispatch::Completed(Err(error)) => {
                            provider_attempt_timeline(error).cloned()
                        }
                    };
                    let observed = match &result {
                        ProviderRoundDispatch::Completed(Ok((response, timeline))) => {
                            remote_compaction_failed_last_round =
                                remote_compaction_failed_in_response(response);
                            last_round_remote_window_eligible = response
                                .request_diagnostics
                                .as_ref()
                                .and_then(|d| d.provider_transport.as_deref())
                                == Some("openai_responses");
                            post_response_remote_compaction_tokens =
                                post_response_remote_compaction_effective_tokens(response);
                            input_budget_sample = if request_resources.last_round_degraded {
                                None
                            } else {
                                InputBudgetSample::observe(
                                    &dispatch_model_ref,
                                    provider.transport_id(),
                                    input_template,
                                    request_resources.request_compaction_epoch,
                                    projection_input,
                                    response,
                                    timeline.as_ref(),
                                )
                            };
                            observed_input(response)
                        }
                        ProviderRoundDispatch::Completed(Err(error)) =>
                            holon_provider::provider::provider_error_normalized_token_usage(error)
                                .and_then(|usage| usize::try_from(usage.prompt_total()).ok())
                                .filter(|tokens| *tokens > 0),
                        _ => None,
                    };
                    let compaction_trigger_reason = request_resources
                        .projection_compaction
                        .as_ref()
                        .map(|stats| stats.trigger_reason);
                    let request_input = request_budget_diagnostics(
                        &request_id,
                        round,
                        &pre_send,
                        pre_send_decision,
                        pre_send_initial_effective_input,
                        turn_local_compaction.is_some(),
                        compaction_trigger_reason,
                        observed,
                        wire_budget,
                    );
                    context_management["request_input_budget"] = request_input.clone();
                    let dispatch_outcome = match &result {
                        ProviderRoundDispatch::Completed(Ok(_)) => {
                            ProviderRequestOutcome::Succeeded
                        }
                        ProviderRoundDispatch::Completed(Err(error))
                            if super::super::provider_admission::is_continuation_input_changed(
                                error,
                            ) || is_prompt_deletion_fence_rejected(error) =>
                        {
                            ProviderRequestOutcome::Aborted
                        }
                        ProviderRoundDispatch::Completed(Err(_)) => {
                            ProviderRequestOutcome::Failed
                        }
                        // A reselection happens because the dispatch failed on
                        // the route it was sent to.
                        ProviderRoundDispatch::Reselect(..) => ProviderRequestOutcome::Failed,
                        // The runtime abandoned this dispatch to apply pending
                        // operator input; the response is discarded.
                        ProviderRoundDispatch::Interjected(_) => ProviderRequestOutcome::Aborted,
                    };
                    runtime
                        .append_provider_request_finished_event(
                            agent_id,
                            &request_id,
                            &turn_id,
                            dispatch_started_at,
                            next_dispatch_reason,
                            &dispatch_provider,
                            &dispatch_model_ref,
                            dispatch_outcome,
                            dispatch_timeline.as_ref(),
                            provider_completed_at,
                            provider_round_ms,
                            request_input,
                        )
                        .await?;
                    // Only an implicit fallback inside one dispatch is reported
                    // here; an explicit reselection has its own switch branch.
                    if let Some((to_provider, to_model_ref, reason)) = fallback_switch(
                        &result,
                        &dispatch_model_ref,
                        dispatch_timeline.as_ref(),
                    ) {
                        provider_switch_ordinal += 1;
                        runtime
                            .append_provider_switch_event(
                                agent_id,
                                &turn_id,
                                turn_index,
                                round,
                                provider_switch_ordinal,
                                &dispatch_provider,
                                &dispatch_model_ref,
                                &to_provider,
                                &to_model_ref,
                                reason,
                            )
                            .await?;
                    }
                    let result = match result {
                        ProviderRoundDispatch::Completed(result) => result,
                        ProviderRoundDispatch::Interjected(timeline) => {
                            clear_report_continuation_history(
                                &mut truncated_text_history,
                                &mut truncated_citation_history,
                            );
                            // Commit tightened recovery constraints and any
                            // monotonically advanced cut so the post-interjection
                            // rebuild cannot re-expand an already-compacted tail
                            // or diverge from a reset remote continuation state.
                            if let Some(committed) = context_retry_constraints.as_ref() {
                                compaction_constraints.tighten_from(committed);
                            }
                            if request_resources.candidate_cut.cut_round
                                > active_compaction_cut.cut_round
                                || request_resources.candidate_cut.epoch
                                    > active_compaction_cut.epoch
                            {
                                active_compaction_cut = request_resources.candidate_cut;
                            }
                            // Carried into the next dispatch and recorded once
                            // with the terminal timeline. Recording here as well
                            // writes a second row for the same attempts.
                            reselected_attempts = timeline;
                            next_dispatch_reason = ProviderDispatchReason::AfterInterjection;
                            continue 'provider_round;
                        }
                        ProviderRoundDispatch::Reselect(model, timeline) => {
                            if let Some(committed) = context_retry_constraints.as_ref() {
                                compaction_constraints.tighten_from(committed);
                            }
                            if request_resources.candidate_cut.cut_round
                                > active_compaction_cut.cut_round
                                || request_resources.candidate_cut.epoch
                                    > active_compaction_cut.epoch
                            {
                                active_compaction_cut = request_resources.candidate_cut;
                            }
                            remote_compaction_failed_last_round = false;
                            last_round_remote_window_eligible = false;
                            post_response_remote_compaction_tokens = None;
                            reselected_attempts = timeline;
                            input_budget_sample = None;
                            let from_model = turn_model.model.effective_model.clone();
                            runtime.reconfigure_provider_for_turn(Some(&model)).await?;
                            (provider, available_tools, _, native_web_search, _) = runtime
                                .provider_tool_selection_for_turn(Some(&model)).await?;
                            turn_model = runtime
                                .rematerialize_reselected_turn_model(agent_id, &model)
                                .await?;
                            let context_config = runtime.current_context_config().await;
                            projection_budget = effective_prompt.history_reprojection_budget(
                                context_config.turn_projection_budget(),
                            );
                            provider_switch_ordinal += 1;
                            runtime
                                .append_provider_switch_event(
                                    agent_id,
                                    &turn_id,
                                    turn_index,
                                    round,
                                    provider_switch_ordinal,
                                    from_model.provider.as_str(),
                                    &from_model.as_string(),
                                    model.provider.as_str(),
                                    &model.as_string(),
                                    ProviderSwitchReason::from_failure_kind(
                                        reselected_attempts
                                            .as_ref()
                                            .and_then(provider_timeline_failure_kind),
                                    ),
                                )
                                .await?;
                            next_dispatch_reason = ProviderDispatchReason::AfterSwitch;
                            continue 'provider_round;
                        }
                    };
                    record_provider_round_span(
                        trace_context.as_ref(),
                        agent_id,
                        round,
                        provider_started_at,
                        &result,
                    );
                    runtime
                        .record_provider_attempt_usage(
                            agent_id,
                            round,
                            usage_ledger_terminal_timeline(&result),
                            trace_context.as_ref(),
                        )
                        .await?;
                    // An aborted dispatch keeps the runtime's control-flow
                    // error, so the attempts carried from an earlier dispatch of
                    // the same round never merge into it. Record them here
                    // instead of losing their rows; every other terminal result
                    // already carries them merged, and recording there too would
                    // double count.
                    if usage_ledger_carried_rows_are_unmerged(&result) {
                        runtime
                            .record_provider_attempt_usage(
                                agent_id,
                                round,
                                reselected_attempts.as_ref(),
                                trace_context.as_ref(),
                            )
                            .await?;
                    }
                    if result.as_ref().err().is_some_and(|error| error.downcast_ref::<CurrentRunAborted>().is_some()) {
                        if let Some(timeline) = reselected_attempts.as_ref() {
                            runtime.append_provider_attempt_failure_events(agent_id, round, timeline).await?;
                        }
                    }
                    break Ok(match result {
                        Ok((response, attempt_timeline)) => {
                            if let Some(committed) = context_retry_constraints.as_ref() {
                                compaction_constraints.tighten_from(committed);
                            }
                            active_compaction_cut = request_resources.candidate_cut;
                            if context_retry_rejection.is_some()
                                || matches!(
                                    context_length_recovery_state,
                                    ContextLengthRecoveryState::InFlight
                                )
                            {
                                context_length_recovery_state =
                                    ContextLengthRecoveryState::SucceededEarlierRound {
                                        recovered_round: round,
                                    };
                            } else if matches!(
                                context_length_recovery_state,
                                ContextLengthRecoveryState::SucceededEarlierRound { .. }
                            ) {
                                if let Some(stats) =
                                    request_resources.projection_compaction.as_ref()
                                {
                                    if stats.compacted_rounds > 0 {
                                        compaction_constraints.min_compacted_rounds =
                                            compaction_constraints
                                                .min_compacted_rounds
                                                .max(stats.compacted_rounds);
                                    }
                                }
                            }
                            ProviderRoundResult::Completed((
                                response,
                                attempt_timeline,
                                context_management
                                    .as_object()
                                    .cloned()
                                    .unwrap_or_default(),
                                context_build_ms,
                                provider_started_at,
                                provider_completed_at,
                                provider_round_ms,
                                turn_local_compaction,
                            ))
                        }
                        Err(err) => {
                            if let Some(committed) = context_retry_constraints.as_ref() {
                                compaction_constraints.tighten_from(committed);
                            }
                            if request_resources.candidate_cut.cut_round
                                > active_compaction_cut.cut_round
                                || request_resources.candidate_cut.epoch
                                    > active_compaction_cut.epoch
                            {
                                active_compaction_cut = request_resources.candidate_cut;
                            }
                            if let Some(aborted) = err.downcast_ref::<CurrentRunAborted>() {
                                runtime
                                    .persist_turn_aborted_record(
                                        &aborted.run_id,
                                        &aborted.reason,
                                        last_assistant_message.clone(),
                                        turn_started_at.elapsed().as_millis() as u64,
                                        persist_terminal,
                                    )
                                    .await?;
                                return Err(err);
                            }
                            if crate::provider::is_dispatch_guard_rejected(&err) {
                                if let Some(timeline) = provider_attempt_timeline(&err) {
                                    runtime.append_provider_attempt_failure_events(agent_id, round, timeline).await?;
                                }
                                if is_prompt_deletion_fence_rejected(&err) {
                                    runtime
                                        .persist_turn_terminal_record(
                                            TurnTerminalKind::Aborted,
                                            last_assistant_message.clone(),
                                            Some(TurnNoBriefReason::Aborted),
                                            turn_started_at.elapsed().as_millis() as u64,
                                            None,
                                            persist_terminal,
                                        )
                                        .await?;
                                    return Err(err);
                                }
                                if let Some(rejection) = context_retry_rejection.as_ref() {
                                    let outcome = runtime.maybe_handle_context_length_exceeded(
                                        agent_id, round, rejection,
                                        turn_started_at.elapsed().as_millis() as u64, persist_terminal,
                                        &completed_rounds, ContextLengthExceededPhase::NotRetried,
                                        "the smaller request was not admitted",
                                    ).await?.expect("pending context retry requires a context rejection");
                                    return Ok(ProviderRoundResult::Terminal(outcome));
                                }
                                return Err(err);
                            }
                            let mut not_retried_reason: Option<&'static str> = None;
                            let err = if provider_error_is_http_context_length_exceeded(&err)
                                && context_length_recovery_attempts < CONTEXT_LENGTH_RECOVERY_MAX_RETRIES
                                && provider_error_is_safe_for_context_recovery(&err)
                            {
                                match prepare_continuation_context_recovery_candidate(
                                    agent_id,
                                    provider.as_ref(),
                                    &effective_prompt,
                                    &completed_rounds,
                                    &request_resources.tools,
                                    native_web_search.as_ref(),
                                    &runtime.inner.provider_session_id,
                                    request_resources.runtime_reminder.as_deref(),
                                    &inference_time,
                                    &request_resources.context_config,
                                    turn_model
                                        .model
                                        .resolved_policy
                                        .tool_output_truncation_estimated_tokens,
                                    &compaction_constraints,
                                    &active_compaction_cut,
                                    &request,
                                    projection_input.original_tokens,
                                    wire_budget.map(|budget| budget.candidate_input_tokens),
                                    err,
                                ) {
                                    Ok((recovered_prompt, prepared)) => {
                                        effective_prompt = recovered_prompt;
                                        pending_context_retry = Some(prepared);
                                        input_budget_sample = None;
                                        continue 'provider_round;
                                    }
                                    Err((err, reason)) => {
                                        not_retried_reason = Some(reason);
                                        err
                                    }
                                }
                            } else {
                                err
                            };
                            if let Some(timeline) = provider_attempt_timeline(&err) {
                                runtime
                                    .append_provider_attempt_failure_events(
                                        agent_id, round, timeline,
                                    )
                                    .await?;
                            }
                            let (phase, reason) = match not_retried_reason {
                                Some(reason) => (ContextLengthExceededPhase::NotRetried, reason),
                                None => context_length_exceeded_disposition(
                                    &err,
                                    context_retry_rejection.is_some(),
                                    context_length_recovery_state,
                                ),
                            };
                            if let Some(outcome) = runtime
                                .maybe_handle_context_length_exceeded(
                                    agent_id,
                                    round,
                                    &err,
                                    turn_started_at.elapsed().as_millis() as u64,
                                    persist_terminal,
                                    &completed_rounds,
                                    phase,
                                    reason,
                                )
                                .await?
                            {
                                return Ok(ProviderRoundResult::Terminal(outcome));
                            }
                            if let Some(outcome) = runtime
                                .maybe_defer_provider_lineage_failure(
                                    agent_id,
                                    round,
                                    &err,
                                    provider_recovery.as_ref(),
                                    last_assistant_message.clone(),
                                    turn_started_at.elapsed().as_millis() as u64,
                                    !completed_rounds.is_empty()
                                        || last_assistant_message.is_some(),
                                    persist_terminal,
                                )
                                .await?
                            {
                                return Ok(ProviderRoundResult::Terminal(outcome));
                            }
                            runtime
                                .persist_turn_terminal_record(
                                    TurnTerminalKind::Aborted,
                                    last_assistant_message.clone(),
                                    Some(TurnNoBriefReason::Aborted),
                                    turn_started_at.elapsed().as_millis() as u64,
                                    None,
                                    persist_terminal,
                                )
                                .await?;
                            return Err(err);
                        }
                    });
                }
                }
            })
            .await?
            {
                ProviderRoundResult::Completed(round) => round,
                ProviderRoundResult::Terminal(outcome) => return Ok(outcome),
            };
            let response_control = runtime
                .process_provider_response(
                    ProviderResponseContext {
                        agent_id,
                        authority_class: &authority_class,
                        effective_prompt: &effective_prompt,
                        available_tools: &available_tools,
                        allowed_tool_names: &allowed_tool_names,
                        loop_control: &loop_control,
                        persist_terminal,
                        trace_context: &trace_context,
                        decision_tool_calls: &decision_tool_calls,
                        tool_output_budget_estimated_tokens: turn_model
                            .model
                            .resolved_policy
                            .tool_output_truncation_estimated_tokens,
                        round,
                        turn_started_at,
                        provider_round_started,
                        inference_time,
                        reselected_attempts: reselected_attempts.is_some(),
                    },
                    ProviderResponseState {
                        completed_rounds: &mut completed_rounds,
                        sleep_duration_ms: &mut sleep_duration_ms,
                        completed_work_item_this_turn: &mut completed_work_item_this_turn,
                        prepared_work_item_completion: &mut prepared_work_item_completion,
                        prepared_wait_for: &mut prepared_wait_for,
                        pending_completion_report: &mut pending_completion_report,
                        pending_wait_report: &mut pending_wait_report,
                        truncated_text_history: &mut truncated_text_history,
                        truncated_citation_history: &mut truncated_citation_history,
                        last_assistant_message: &mut last_assistant_message,
                        last_assistant_citations: &mut last_assistant_citations,
                        last_assistant_round_id: &mut last_assistant_round_id,
                        max_output_recovery_count: &mut max_output_recovery_count,
                        active_compaction_cut: &active_compaction_cut,
                    },
                    provider_round,
                )
                .await?;
            match response_control {
                ProviderResponseControl::Continue => {
                    // Re-check live input at the turn boundary after every
                    // successful provider round.  Use the next provider round
                    // so this checkpoint shares the safe point of the
                    // pre-round checkpoint, and never repeats a batch.
                    // Only run the bounded checkpoint when the next provider
                    // request will actually be issued; a round-limit stop must
                    // not consume queued input it cannot deliver.
                    if loop_control
                        .max_tool_rounds
                        .is_none_or(|max| round + 1 <= max)
                    {
                        let context_config = runtime.current_context_config().await;
                        let available_bytes = live_input_budget(
                            &effective_prompt,
                            &completed_rounds,
                            &available_tools,
                            &context_config,
                            turn_model
                                .model
                                .resolved_policy
                                .tool_output_truncation_estimated_tokens,
                            &compaction_constraints,
                            &active_compaction_cut,
                        );
                        let attached = Box::pin(runtime.attach_live_inputs(
                            agent_id,
                            round + 1,
                            available_bytes,
                            false,
                        ))
                        .await?;
                        if !attached.is_empty() {
                            clear_report_continuation_history(
                                &mut truncated_text_history,
                                &mut truncated_citation_history,
                            );
                            if let Some(last) = completed_rounds.last_mut() {
                                append_follow_up_user_texts(last, attached);
                            }
                        }
                    }
                }
                ProviderResponseControl::Terminal(outcome) => {
                    if outcome.prepared_wait_for.is_some()
                        || outcome.prepared_work_item_completion.is_some()
                        || outcome.terminal_kind.is_failure()
                    {
                        return Ok(outcome);
                    }
                    // A terminal response can still have produced a queued
                    // same-turn task result while its tools were executing.
                    // Check that boundary before persisting the terminal state
                    // so the result can continue in the same turn.  Ordinary
                    // inbound (including late fresh arrivals) and older-parent
                    // input stay queued for a later boundary turn: the
                    // pre-round checkpoint already used the safe point for this
                    // round, so only same-turn results are attached here.
                    let context_config = runtime.current_context_config().await;
                    let available_bytes = live_input_budget(
                        &effective_prompt,
                        &completed_rounds,
                        &available_tools,
                        &context_config,
                        turn_model
                            .model
                            .resolved_policy
                            .tool_output_truncation_estimated_tokens,
                        &compaction_constraints,
                        &active_compaction_cut,
                    );
                    let attached = Box::pin(runtime.attach_live_inputs(
                        agent_id,
                        round + 1,
                        available_bytes,
                        true,
                    ))
                    .await?;
                    if attached.is_empty() {
                        return Ok(outcome);
                    }
                    clear_report_continuation_history(
                        &mut truncated_text_history,
                        &mut truncated_citation_history,
                    );
                    if let Some(last) = completed_rounds.last_mut() {
                        append_follow_up_user_texts(last, attached);
                    }
                }
            }
        }
    }
}

fn extend_unique_citations(
    target: &mut Vec<Citation>,
    citations: impl IntoIterator<Item = Citation>,
) {
    let mut seen = target
        .iter()
        .map(|citation| citation.url.clone())
        .collect::<HashSet<_>>();
    target.extend(
        citations
            .into_iter()
            .filter(|citation| seen.insert(citation.url.clone())),
    );
}

fn provider_quota_incident_identities_to_resolve(
    timeline: &ProviderAttemptTimeline,
    agent_id: &str,
) -> Result<Vec<(String, String)>> {
    let Some(winning_model_ref) = timeline.winning_model_ref.as_deref() else {
        return Ok(Vec::new());
    };
    if !timeline.attempts.iter().any(|attempt| {
        attempt.model_ref == winning_model_ref
            && attempt.outcome == ProviderAttemptOutcome::Succeeded
    }) {
        return Ok(Vec::new());
    }

    let rate_limit_candidates: Vec<(String, String)> = timeline
        .attempts
        .iter()
        .filter(|attempt| {
            attempt.model_ref == winning_model_ref
                && attempt.failure_kind.as_deref() == Some("rate_limited")
        })
        .map(|attempt| {
            let identity = attempt
                .transport_diagnostics
                .as_ref()
                .and_then(|diagnostics| diagnostics.quota_identity.clone())
                .unwrap_or_else(|| {
                    ProviderQuotaIdentity::coarse(
                        "agent-provider-route",
                        &format!("{agent_id}:{}", attempt.model_ref),
                    )
                });
            Ok(quota_incident_keys(&identity, &attempt.model_ref)
                .into_iter()
                .map(|identity_key| (identity_key, attempt.model_ref.clone()))
                .collect::<Vec<_>>())
        })
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect();
    let mut candidates = rate_limit_candidates;
    if winning_model_ref == timeline.requested_model_ref
        || candidates
            .iter()
            .any(|(_, model_ref)| model_ref == winning_model_ref)
    {
        let coarse_identity = ProviderQuotaIdentity::coarse(
            "agent-provider-route",
            &format!("{agent_id}:{winning_model_ref}"),
        );
        candidates.extend(
            quota_incident_keys(&coarse_identity, winning_model_ref)
                .into_iter()
                .map(|identity_key| (identity_key, winning_model_ref.to_string())),
        );
    }
    let mut resolved = HashSet::new();
    Ok(candidates
        .into_iter()
        .filter(|result| resolved.insert(result.0.clone()))
        .collect())
}

fn provider_quota_clean_success_identities(
    provider: &dyn AgentProvider,
    agent_id: &str,
    model_ref: &ModelRouteRef,
) -> Result<Vec<(String, String)>> {
    let mut identities = Vec::new();
    if let Some(identity) = provider.quota_identity() {
        identities.extend(
            quota_incident_keys(&identity, &model_ref.as_string())
                .into_iter()
                .map(|identity_key| (identity_key, model_ref.as_string())),
        );
    }
    let coarse_identity = ProviderQuotaIdentity::coarse(
        "agent-provider-route",
        &format!("{agent_id}:{}", model_ref.as_string()),
    );
    identities.extend(
        quota_incident_keys(&coarse_identity, &model_ref.as_string())
            .into_iter()
            .map(|identity_key| (identity_key, model_ref.as_string())),
    );
    Ok(identities)
}

fn quota_incident_keys(identity: &ProviderQuotaIdentity, model_ref: &str) -> Vec<String> {
    let current = quota_incident_key(identity, model_ref);
    if matches!(
        identity.confidence,
        crate::provider::ProviderQuotaIdentityConfidence::Coarse
    ) {
        vec![
            current,
            serde_json::to_string(identity).expect("quota identity is serializable"),
        ]
    } else {
        vec![current]
    }
}

fn quota_incident_key(identity: &ProviderQuotaIdentity, model_ref: &str) -> String {
    if matches!(
        identity.confidence,
        crate::provider::ProviderQuotaIdentityConfidence::Coarse
    ) {
        serde_json::json!({
            "version": 2,
            "identity": identity,
            "model_ref": model_ref,
        })
        .to_string()
    } else {
        serde_json::to_string(identity).expect("quota identity is serializable")
    }
}

struct PromptDeletionDispatchGuard {
    runtime_db: crate::runtime_db::RuntimeDb,
    deletion_fence: crate::runtime_db::cached_scoped_evidence_reader::PreviewDeletionFence,
    inner: Option<Arc<dyn crate::provider::ProviderDispatchGuard>>,
}

impl std::fmt::Debug for PromptDeletionDispatchGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PromptDeletionDispatchGuard")
            .field("scope", self.deletion_fence.scope())
            .field("has_inner", &self.inner.is_some())
            .finish()
    }
}

impl crate::provider::ProviderDispatchGuard for PromptDeletionDispatchGuard {
    fn before_dispatch(&self) -> anyhow::Result<()> {
        #[cfg(test)]
        self.runtime_db
            .run_transport_before_dispatch_hook_for_tests();
        verify_prompt_deletion_fence_for_dispatch(&self.runtime_db, &self.deletion_fence)?;
        if let Some(inner) = self.inner.as_ref() {
            inner.before_dispatch()?;
        }
        Ok(())
    }

    fn before_auxiliary_dispatch(&self) -> anyhow::Result<bool> {
        #[cfg(test)]
        self.runtime_db
            .run_transport_before_dispatch_hook_for_tests();
        verify_prompt_deletion_fence_for_dispatch(&self.runtime_db, &self.deletion_fence)?;
        match self.inner.as_ref() {
            Some(inner) => inner.before_auxiliary_dispatch(),
            None => Ok(true),
        }
    }

    fn declare_adapter_correctable_dispatch(&self) {
        if let Some(inner) = self.inner.as_ref() {
            inner.declare_adapter_correctable_dispatch();
        }
    }

    fn declare_auth_refreshable_dispatch(&self) {
        if let Some(inner) = self.inner.as_ref() {
            inner.declare_auth_refreshable_dispatch();
        }
    }

    fn after_request(
        &self,
        result: std::result::Result<Option<&ProviderTurnResponse>, &anyhow::Error>,
    ) -> anyhow::Result<()> {
        match self.inner.as_ref() {
            Some(inner) => inner.after_request(result),
            None => Ok(()),
        }
    }

    fn allows_auxiliary_dispatch(&self) -> anyhow::Result<bool> {
        verify_prompt_deletion_fence_for_dispatch(&self.runtime_db, &self.deletion_fence)?;
        match self.inner.as_ref() {
            Some(inner) => inner.allows_auxiliary_dispatch(),
            None => Ok(true),
        }
    }

    fn manages_shared_recovery(&self) -> bool {
        self.inner
            .as_ref()
            .is_some_and(|inner| inner.manages_shared_recovery())
    }

    fn after_response(&self, result: &anyhow::Result<ProviderTurnResponse>) -> anyhow::Result<()> {
        match self.inner.as_ref() {
            Some(inner) => inner.after_response(result),
            None => Ok(()),
        }
    }
}

fn verify_prompt_deletion_fence_for_dispatch(
    runtime_db: &crate::runtime_db::RuntimeDb,
    deletion_fence: &crate::runtime_db::cached_scoped_evidence_reader::PreviewDeletionFence,
) -> Result<()> {
    use crate::runtime_db::cached_scoped_evidence_reader::{
        PreviewAgentDeletingOrRetiredError, PreviewDeletionVerdict,
        PromptInvalidatedBeforeProviderDispatchError,
    };

    match deletion_fence.verify_before_return(runtime_db, true)? {
        PreviewDeletionVerdict::Valid => Ok(()),
        PreviewDeletionVerdict::AgentDeletingOrRetired {
            status,
            deleting_in_progress,
        } => Err(PreviewAgentDeletingOrRetiredError {
            scope: deletion_fence.scope().clone(),
            status,
            deleting_in_progress,
        }
        .into()),
        PreviewDeletionVerdict::TurnOrEvidenceDeletedConcurrently => {
            Err(PromptInvalidatedBeforeProviderDispatchError {
                scope: deletion_fence.scope().clone(),
            }
            .into())
        }
    }
}

fn is_prompt_deletion_fence_rejected(error: &anyhow::Error) -> bool {
    use crate::runtime_db::cached_scoped_evidence_reader::{
        PreviewAgentDeletingOrRetiredError, PromptInvalidatedBeforeProviderDispatchError,
    };

    error.chain().any(|cause| {
        cause
            .downcast_ref::<PreviewAgentDeletingOrRetiredError>()
            .is_some()
            || cause
                .downcast_ref::<PromptInvalidatedBeforeProviderDispatchError>()
                .is_some()
    })
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
