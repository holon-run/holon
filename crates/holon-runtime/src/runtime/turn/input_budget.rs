use holon_context::turn_local_projection::{ProjectionInputEstimate, TurnInputCalibration};
use sha2::{Digest, Sha256};

use crate::provider::{ProviderAttemptTimeline, ProviderTurnRequest, ProviderTurnResponse};
use holon_provider::provider::ContextRetryPreview;

#[allow(clippy::too_many_arguments)]
pub(super) fn request_budget_diagnostics(
    request_id: &str,
    round: usize,
    projected: usize,
    calibrated: usize,
    source: &str,
    observed: Option<usize>,
    requested_output_tokens: u32,
    wire: Option<ContextRetryPreview>,
) -> serde_json::Value {
    serde_json::json!({
        "request_id": request_id,
        "round": round,
        "projection_estimated_input_tokens": projected,
        "calibrated_projection_estimated_input_tokens": calibrated,
        "send_estimated_input_tokens": wire.as_ref().map(|budget| budget.candidate_input_tokens),
        "calibration_source": source,
        "actual_input_tokens": observed,
        "requested_output_tokens": wire.as_ref()
            .map_or(requested_output_tokens, |budget| budget.requested_output_tokens),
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
