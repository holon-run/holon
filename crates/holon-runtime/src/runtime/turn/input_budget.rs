use holon_context::turn_local_projection::{ProjectionInputEstimate, TurnInputCalibration};
use sha2::{Digest, Sha256};

use crate::provider::{ProviderAttemptTimeline, ProviderTurnRequest, ProviderTurnResponse};
use holon_provider::provider::ContextRetryPreview;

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
        compacted: bool,
    ) -> Option<TurnInputCalibration> {
        (!compacted
            && self.model_ref == model_ref
            && self.transport.as_deref() == transport
            && self.template == template)
            .then_some(self.input)
    }

    pub(super) fn observe(
        model_ref: &str,
        transport: Option<&str>,
        template: [u8; 32],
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
mod tests {
    use super::*;
    use holon_provider::provider::{AttemptTokenUsage, ProviderPromptFrame};

    #[test]
    fn input_budget_counts_cache_once_and_scopes_sample_to_route_and_template() {
        let frame = ProviderPromptFrame::plain("baseline");
        let template = fingerprint(&frame, &[]);
        let estimate = ProjectionInputEstimate::new(&frame, &[], &[]);
        let usage = [
            AttemptTokenUsage::from_exclusive_input(500, 7_500, 0, 100, Some(50)),
            AttemptTokenUsage::from_inclusive_input(8_000, 7_500, 0, 100, Some(50)),
        ];
        let mut response = ProviderTurnResponse {
            blocks: Vec::new(),
            stop_reason: None,
            input_tokens: 500,
            output_tokens: 100,
            cache_usage: None,
            normalized_token_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        };
        assert!(InputBudgetSample::observe(
            "mock/a",
            Some("chat"),
            template,
            estimate,
            &response,
            None
        )
        .is_none());
        for normalized in usage {
            response.normalized_token_usage = Some(normalized);
            assert_eq!(observed_input(&response), Some(8_000));
            let sample = InputBudgetSample::observe(
                "mock/a",
                Some("chat"),
                template,
                estimate,
                &response,
                None,
            )
            .expect("comparable usage");
            let comparable = sample.for_request("mock/a", Some("chat"), template, false);
            assert_eq!(estimate.estimate(comparable).0, 8_000);
            assert!(sample
                .for_request("mock/b", Some("chat"), template, false)
                .is_none());
            assert!(sample
                .for_request("mock/a", Some("responses"), template, false)
                .is_none());
            let changed = fingerprint(&ProviderPromptFrame::plain("changed"), &[]);
            assert!(sample
                .for_request("mock/a", Some("chat"), changed, false)
                .is_none());
            assert!(sample
                .for_request("mock/a", Some("chat"), template, true)
                .is_none());
        }
    }
}
