use holon_context::turn_local_projection::{ProjectionInputEstimate, TurnInputCalibration};
use sha2::{Digest, Sha256};

use crate::provider::{
    ProviderAttemptTimeline, ProviderInputTokenCountOutcome, ProviderTurnRequest,
    ProviderTurnResponse,
};
use holon_provider::provider::ContextRetryPreview;

/// Bound `prompt_budget` and `compaction_trigger` by the remaining context
/// window after reserving `requested_output_tokens`, when the context window is
/// known and strictly larger than `requested_output_tokens`.
pub(super) fn effective_projection_budgets(
    context_window_tokens: Option<usize>,
    requested_output_tokens: u32,
    prompt_budget_estimated_tokens: usize,
    compaction_trigger_estimated_tokens: usize,
) -> (usize, usize) {
    let Some(window) = context_window_tokens else {
        return (
            prompt_budget_estimated_tokens,
            compaction_trigger_estimated_tokens,
        );
    };
    let requested_output = requested_output_tokens as usize;
    if requested_output >= window {
        return (
            prompt_budget_estimated_tokens,
            compaction_trigger_estimated_tokens,
        );
    }
    let output_headroom_ceiling = window.saturating_sub(requested_output);
    (
        prompt_budget_estimated_tokens.min(output_headroom_ceiling),
        compaction_trigger_estimated_tokens.min(output_headroom_ceiling),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PreSendBudgetDecision {
    Allowed,
    CompactedAndAllowed,
    BlockedInsufficientOutputHeadroom,
}

impl PreSendBudgetDecision {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::CompactedAndAllowed => "compacted_and_allowed",
            Self::BlockedInsufficientOutputHeadroom => "blocked_insufficient_output_headroom",
        }
    }
}

/// Content-free pre-send input budget evaluation combining local projection
/// estimates, wire JSON estimates, optional provider-native counts (such as
/// llama.cpp `/apply-template` + `/tokenize`), and output-headroom checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PreSendInputBudgetEvaluation {
    pub context_window_tokens: Option<usize>,
    pub requested_output_tokens: u32,
    pub compaction_trigger_estimated_tokens: usize,
    pub output_headroom_input_ceiling: Option<usize>,
    pub projection_original_tokens: usize,
    pub calibrated_projection_tokens: usize,
    pub calibration_source: &'static str,
    pub wire_estimated_input_tokens: Option<usize>,
    pub provider_counted_input_tokens: Option<usize>,
    pub provider_count_source: Option<&'static str>,
    pub provider_count_template_applied: Option<bool>,
    pub provider_count_fallback_reason: Option<String>,
    pub effective_input_tokens: usize,
    pub effective_input_source: &'static str,
    pub available_output_tokens: Option<usize>,
    pub output_headroom_deficit_tokens: usize,
    pub output_headroom_insufficient: bool,
    pub exceeds_compaction_trigger: bool,
}

impl PreSendInputBudgetEvaluation {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn evaluate(
        context_window_tokens: Option<usize>,
        requested_output_tokens: u32,
        compaction_trigger_estimated_tokens: usize,
        projection_original_tokens: usize,
        calibrated_projection_tokens: usize,
        calibration_source: &'static str,
        wire_estimated_input_tokens: Option<usize>,
        provider_count: &ProviderInputTokenCountOutcome,
    ) -> Self {
        let provider_counted_input_tokens = provider_count.count.map(|count| count.input_tokens);
        let provider_count_source = provider_count.count.map(|count| count.source.as_str());
        let provider_count_template_applied =
            provider_count.count.map(|count| count.template_applied);
        let provider_count_fallback_reason = provider_count.fallback_reason.clone();

        let (effective_input_tokens, effective_input_source) =
            if let Some(count) = provider_count.count {
                (count.input_tokens, count.source.as_str())
            } else if calibration_source == "previous_actual_input" {
                (calibrated_projection_tokens, "previous_actual_input")
            } else if wire_estimated_input_tokens
                .is_some_and(|wire| wire > calibrated_projection_tokens)
            {
                (
                    wire_estimated_input_tokens.unwrap_or(calibrated_projection_tokens),
                    "wire_json_conservative_fallback",
                )
            } else {
                (calibrated_projection_tokens, calibration_source)
            };

        let (
            output_headroom_input_ceiling,
            available_output_tokens,
            output_headroom_deficit_tokens,
            output_headroom_insufficient,
        ) = match context_window_tokens {
            Some(window) => {
                let requested_output = requested_output_tokens as usize;
                let ceiling =
                    (requested_output < window).then(|| window.saturating_sub(requested_output));
                let available = Some(window.saturating_sub(effective_input_tokens));
                let deficit = if requested_output < window {
                    effective_input_tokens
                        .saturating_add(requested_output)
                        .saturating_sub(window)
                } else {
                    effective_input_tokens.saturating_sub(window)
                };
                (ceiling, available, deficit, deficit > 0)
            }
            None => (None, None, 0, false),
        };

        let exceeds_compaction_trigger =
            effective_input_tokens > compaction_trigger_estimated_tokens;

        Self {
            context_window_tokens,
            requested_output_tokens,
            compaction_trigger_estimated_tokens,
            output_headroom_input_ceiling,
            projection_original_tokens,
            calibrated_projection_tokens,
            calibration_source,
            wire_estimated_input_tokens,
            provider_counted_input_tokens,
            provider_count_source,
            provider_count_template_applied,
            provider_count_fallback_reason,
            effective_input_tokens,
            effective_input_source,
            available_output_tokens,
            output_headroom_deficit_tokens,
            output_headroom_insufficient,
            exceeds_compaction_trigger,
        }
    }

    /// Reliable measured positive tokenizer delta (`actual_or_counted - projection_original`)
    /// for this single request, bounded by `projection_original_tokens` (at most 2x density)
    /// so extreme synthetic/outlier counts cannot zero out uncalibrated recap budgets before
    /// post-compaction re-tokenization. Never treats the uncalibrated +30% unknown-tokenizer
    /// text margin or uncounted wire JSON fallback as a measured delta.
    pub(super) fn reliable_positive_delta_tokens(&self) -> usize {
        let raw_delta = if let Some(counted) = self.provider_counted_input_tokens {
            counted.saturating_sub(self.projection_original_tokens)
        } else if self.calibration_source == "previous_actual_input" {
            self.calibrated_projection_tokens
                .saturating_sub(self.projection_original_tokens)
        } else {
            0
        };
        raw_delta.min(self.projection_original_tokens)
    }

    pub(super) fn has_measured_calibration(&self) -> bool {
        self.provider_counted_input_tokens.is_some()
            || self.calibration_source == "previous_actual_input"
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn request_budget_diagnostics(
    request_id: &str,
    round: usize,
    evaluation: &PreSendInputBudgetEvaluation,
    pre_send_decision: PreSendBudgetDecision,
    pre_send_initial_effective_input_tokens: Option<usize>,
    compaction_applied: bool,
    compaction_trigger_reason: Option<&str>,
    observed: Option<usize>,
    wire: Option<ContextRetryPreview>,
) -> serde_json::Value {
    let estimation_delta_tokens = observed
        .map(|actual| (actual as i128).saturating_sub(evaluation.effective_input_tokens as i128))
        .and_then(|delta| i64::try_from(delta).ok());
    let projection_delta_tokens = observed
        .map(|actual| {
            (actual as i128).saturating_sub(evaluation.projection_original_tokens as i128)
        })
        .and_then(|delta| i64::try_from(delta).ok());
    serde_json::json!({
        "request_id": request_id,
        "round": round,
        "projection_estimated_input_tokens": evaluation.projection_original_tokens,
        "calibrated_projection_estimated_input_tokens": evaluation.calibrated_projection_tokens,
        "send_estimated_input_tokens": wire.as_ref().map(|budget| budget.candidate_input_tokens),
        "calibration_source": evaluation.calibration_source,
        "provider_counted_input_tokens": evaluation.provider_counted_input_tokens,
        "provider_count_source": evaluation.provider_count_source,
        "provider_count_template_applied": evaluation.provider_count_template_applied,
        "provider_count_fallback_reason": evaluation.provider_count_fallback_reason,
        "effective_input_tokens": evaluation.effective_input_tokens,
        "effective_input_source": evaluation.effective_input_source,
        "context_window_tokens": evaluation.context_window_tokens,
        "compaction_trigger_estimated_tokens": evaluation.compaction_trigger_estimated_tokens,
        "output_headroom_input_ceiling": evaluation.output_headroom_input_ceiling,
        "available_output_tokens": evaluation.available_output_tokens,
        "output_headroom_deficit_tokens": evaluation.output_headroom_deficit_tokens,
        "output_headroom_insufficient": evaluation.output_headroom_insufficient,
        "pre_send_decision": pre_send_decision.as_str(),
        "pre_send_initial_effective_input_tokens": pre_send_initial_effective_input_tokens,
        "compaction_applied": compaction_applied,
        "compaction_trigger_reason": compaction_trigger_reason,
        "actual_input_tokens": observed,
        "estimation_delta_tokens": estimation_delta_tokens,
        "projection_delta_tokens": projection_delta_tokens,
        "requested_output_tokens": wire.as_ref()
            .map_or(evaluation.requested_output_tokens, |budget| budget.requested_output_tokens),
        "effective_output_tokens": wire.as_ref().map(|budget| budget.effective_output_tokens),
    })
}

pub(super) struct InputBudgetSample {
    model_ref: String,
    transport: Option<String>,
    template: [u8; 32],
    compaction_epoch: u64,
    input: TurnInputCalibration,
}

pub(super) fn template_fingerprint(request: &ProviderTurnRequest) -> [u8; 32] {
    fingerprint(&request.prompt_frame, &request.tools)
}

pub(super) fn fingerprint(
    frame: &crate::provider::ProviderPromptFrame,
    tools: &[holon_tools::ToolSpec],
) -> [u8; 32] {
    let template = serde_json::to_vec(&(&frame.system_prompt, &frame.system_blocks, tools))
        .expect("system prompt and tool schemas serialize to JSON");
    Sha256::digest(template).into()
}

impl InputBudgetSample {
    pub(super) fn for_request(
        &self,
        model_ref: &str,
        transport: Option<&str>,
        template: [u8; 32],
        current_epoch: u64,
    ) -> Option<TurnInputCalibration> {
        (self.compaction_epoch == current_epoch
            && self.model_ref == model_ref
            && self.transport.as_deref() == transport
            && self.template == template)
            .then_some(self.input)
    }

    pub(super) fn observe(
        model_ref: &str,
        transport: Option<&str>,
        template: [u8; 32],
        compaction_epoch: u64,
        estimate: ProjectionInputEstimate,
        response: &ProviderTurnResponse,
        timeline: Option<&ProviderAttemptTimeline>,
    ) -> Option<Self> {
        if timeline
            .and_then(|timeline| timeline.attempts.last())
            .is_some_and(|attempt| attempt.model_ref != model_ref || attempt.advanced_to_fallback)
            || response
                .request_diagnostics
                .as_ref()
                .is_some_and(|diagnostics| {
                    diagnostics
                        .incremental_continuation
                        .as_ref()
                        .is_some_and(|continuation| continuation.incremental_input_items.is_some())
                        || diagnostics
                            .openai_remote_compaction
                            .as_ref()
                            .is_some_and(|compaction| compaction.output_items.is_some())
                        || diagnostics.anthropic_context_management.is_some()
                })
        {
            return None;
        }
        let actual_input_tokens = observed_input(response)?;
        Some(Self {
            model_ref: model_ref.to_owned(),
            transport: transport.map(str::to_owned),
            template,
            compaction_epoch,
            input: TurnInputCalibration::new(estimate, actual_input_tokens),
        })
    }
}

pub(super) fn observed_input(response: &ProviderTurnResponse) -> Option<usize> {
    // The raw response input field is zero when usage is absent, and its cache
    // semantics vary by wire transport. Only the normalized input is comparable.
    let tokens = response.normalized_token_usage.as_ref()?.prompt_total();
    usize::try_from(tokens).ok().filter(|tokens| *tokens > 0)
}

#[cfg(test)]
#[cfg(holon_lib_test_shard = "a")]
mod tests;
