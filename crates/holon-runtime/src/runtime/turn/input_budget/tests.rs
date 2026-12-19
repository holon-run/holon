use super::*;
use holon_provider::provider::{AttemptTokenUsage, ProviderPromptFrame};

#[test]
fn input_budget_counts_cache_once_and_scopes_sample_to_route_template_and_epoch() {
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
        0,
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
            0,
            estimate,
            &response,
            None,
        )
        .expect("comparable usage");
        let comparable = sample.for_request("mock/a", Some("chat"), template, 0);
        assert_eq!(
            estimate.estimate(comparable),
            (8_000, "previous_actual_input")
        );
        assert!(sample
            .for_request("mock/b", Some("chat"), template, 0)
            .is_none());
        assert!(sample
            .for_request("mock/a", Some("responses"), template, 0)
            .is_none());
        let changed = fingerprint(&ProviderPromptFrame::plain("changed"), &[]);
        assert!(sample
            .for_request("mock/a", Some("chat"), changed, 0)
            .is_none());
        // Advancing compaction epoch invalidates the previous epoch's sample.
        assert!(sample
            .for_request("mock/a", Some("chat"), template, 1)
            .is_none());

        // Anchoring a new sample on epoch 1 restores `previous_actual_input`
        // for subsequent append-only rounds within epoch 1.
        let epoch1_sample = InputBudgetSample::observe(
            "mock/a",
            Some("chat"),
            template,
            1,
            estimate,
            &response,
            None,
        )
        .expect("epoch 1 comparable usage");
        assert!(epoch1_sample
            .for_request("mock/a", Some("chat"), template, 0)
            .is_none());
        assert_eq!(
            estimate.estimate(epoch1_sample.for_request("mock/a", Some("chat"), template, 1)),
            (8_000, "previous_actual_input")
        );
        assert!(epoch1_sample
            .for_request("mock/a", Some("chat"), template, 2)
            .is_none());
    }
}
