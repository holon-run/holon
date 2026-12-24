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

#[test]
fn effective_projection_budgets_reserve_requested_output_tokens_when_window_is_known() {
    // Issue #5834 setup: 65,536 window, 62,259 prompt budget (95%), 52,920 trigger (85%), 8,192 max_tokens.
    assert_eq!(
        effective_projection_budgets(Some(65_536), 8_192, 62_259, 52_920),
        (57_344, 52_920)
    );
    // Larger max_tokens also clamps the trigger to preserve output headroom.
    assert_eq!(
        effective_projection_budgets(Some(65_536), 16_384, 62_259, 52_920),
        (49_152, 49_152)
    );
    // Large context windows where prompt_budget already leaves room for max_tokens are unchanged.
    assert_eq!(
        effective_projection_budgets(Some(200_000), 8_192, 190_000, 161_500),
        (190_000, 161_500)
    );
    // Unknown context window and degenerate max_tokens >= window preserve configured budgets.
    assert_eq!(
        effective_projection_budgets(None, 8_192, 128_000, 108_800),
        (128_000, 108_800)
    );
    assert_eq!(
        effective_projection_budgets(Some(8_192), 131_072, 7_782, 6_614),
        (7_782, 6_614)
    );
}

#[test]
fn pre_send_budget_catches_5834_incident_scenarios_under_tokenize_and_conservative_fallback() {
    use crate::provider::{
        ProviderInputTokenCount, ProviderInputTokenCountOutcome, ProviderInputTokenCountSource,
    };

    const WINDOW: usize = 65_536;
    const TRIGGER: usize = 52_920;
    const MAX_TOKENS: u32 = 8_192;

    for (label, holon_est, server_actual, expected_available, expected_deficit) in [
        (
            "turn_3623",
            51_159usize,
            60_855usize,
            4_681usize,
            3_511usize,
        ),
        (
            "turn_3624",
            52_316usize,
            61_918usize,
            3_618usize,
            4_574usize,
        ),
    ] {
        // 1. Authoritative llama.cpp /tokenize count available.
        let tokenized = ProviderInputTokenCountOutcome::counted(ProviderInputTokenCount {
            input_tokens: server_actual,
            source: ProviderInputTokenCountSource::LlamaCppTokenize,
            template_applied: true,
        });
        let eval = PreSendInputBudgetEvaluation::evaluate(
            Some(WINDOW),
            MAX_TOKENS,
            TRIGGER,
            holon_est,
            holon_est.saturating_add(holon_est.saturating_mul(3).div_ceil(10)),
            "unknown_tokenizer_text_margin",
            Some(holon_est + 2_500),
            &tokenized,
        );
        assert!(
            eval.output_headroom_insufficient,
            "{label}: tokenize must flag headroom"
        );
        assert!(
            eval.exceeds_compaction_trigger,
            "{label}: tokenize must exceed trigger"
        );
        assert_eq!(eval.effective_input_tokens, server_actual, "{label}");
        assert_eq!(eval.effective_input_source, "llamacpp_tokenize", "{label}");
        assert_eq!(eval.output_headroom_input_ceiling, Some(57_344), "{label}");
        assert_eq!(
            eval.available_output_tokens,
            Some(expected_available),
            "{label}"
        );
        assert_eq!(
            eval.output_headroom_deficit_tokens, expected_deficit,
            "{label}"
        );

        // 2. Provider counting timed out / unavailable -> conservative local fallback.
        let fallback_est = holon_est.saturating_add(holon_est.saturating_mul(3).div_ceil(10));
        let timed_out = ProviderInputTokenCountOutcome::fallback("timeout");
        let eval_fallback = PreSendInputBudgetEvaluation::evaluate(
            Some(WINDOW),
            MAX_TOKENS,
            TRIGGER,
            holon_est,
            fallback_est,
            "unknown_tokenizer_text_margin",
            Some(holon_est + 2_500),
            &timed_out,
        );
        assert!(
            eval_fallback.output_headroom_insufficient,
            "{label}: conservative fallback must flag insufficient output headroom"
        );
        assert!(
            eval_fallback.exceeds_compaction_trigger,
            "{label}: conservative fallback must cross trigger"
        );
        assert_eq!(eval_fallback.provider_counted_input_tokens, None, "{label}");
        assert_eq!(
            eval_fallback.provider_count_fallback_reason.as_deref(),
            Some("timeout"),
            "{label}"
        );
        assert_eq!(
            eval_fallback.effective_input_tokens, fallback_est,
            "{label}"
        );
        assert_eq!(
            eval_fallback.effective_input_source, "unknown_tokenizer_text_margin",
            "{label}"
        );
    }

    // 3. Control case: short request must NOT trigger compaction under either mode.
    let short_projection = 6_000usize;
    let short_fallback = short_projection + short_projection.saturating_mul(3).div_ceil(10);
    let short_tokenized = ProviderInputTokenCountOutcome::counted(ProviderInputTokenCount {
        input_tokens: 7_200,
        source: ProviderInputTokenCountSource::LlamaCppTokenize,
        template_applied: true,
    });
    let short_eval_tok = PreSendInputBudgetEvaluation::evaluate(
        Some(WINDOW),
        MAX_TOKENS,
        TRIGGER,
        short_projection,
        short_fallback,
        "unknown_tokenizer_text_margin",
        Some(6_600),
        &short_tokenized,
    );
    assert!(!short_eval_tok.output_headroom_insufficient);
    assert!(!short_eval_tok.exceeds_compaction_trigger);

    let short_eval_fallback = PreSendInputBudgetEvaluation::evaluate(
        Some(WINDOW),
        MAX_TOKENS,
        TRIGGER,
        short_projection,
        short_fallback,
        "unknown_tokenizer_text_margin",
        Some(6_600),
        &ProviderInputTokenCountOutcome::fallback("endpoint_unsupported"),
    );
    assert!(!short_eval_fallback.output_headroom_insufficient);
    assert!(!short_eval_fallback.exceeds_compaction_trigger);
}

#[test]
fn request_budget_diagnostics_compares_estimate_count_actual_and_decision_without_message_content()
{
    use crate::provider::{
        ProviderInputTokenCount, ProviderInputTokenCountOutcome, ProviderInputTokenCountSource,
    };

    let counted = ProviderInputTokenCountOutcome::counted(ProviderInputTokenCount {
        input_tokens: 41_200,
        source: ProviderInputTokenCountSource::LlamaCppTokenize,
        template_applied: true,
    });
    let evaluation = PreSendInputBudgetEvaluation::evaluate(
        Some(65_536),
        8_192,
        52_920,
        33_800,
        43_940,
        "unknown_tokenizer_text_margin",
        Some(36_100),
        &counted,
    );
    let diagnostics = request_budget_diagnostics(
        "turn_1:2:1",
        2,
        &evaluation,
        PreSendBudgetDecision::CompactedAndAllowed,
        Some(60_855),
        true,
        Some("estimated_tokens_exceeded_trigger"),
        Some(41_210),
        Some(ContextRetryPreview {
            previous_input_tokens: 36_100,
            candidate_input_tokens: 36_100,
            requested_output_tokens: 8_192,
            effective_output_tokens: 8_192,
            fits: true,
            smaller: false,
        }),
    );

    assert_eq!(diagnostics["projection_estimated_input_tokens"], 33_800);
    assert_eq!(diagnostics["provider_counted_input_tokens"], 41_200);
    assert_eq!(diagnostics["provider_count_source"], "llamacpp_tokenize");
    assert_eq!(diagnostics["provider_count_template_applied"], true);
    assert_eq!(diagnostics["effective_input_tokens"], 41_200);
    assert_eq!(diagnostics["effective_input_source"], "llamacpp_tokenize");
    assert_eq!(diagnostics["pre_send_decision"], "compacted_and_allowed");
    assert_eq!(
        diagnostics["pre_send_initial_effective_input_tokens"],
        60_855
    );
    assert_eq!(diagnostics["compaction_applied"], true);
    assert_eq!(
        diagnostics["compaction_trigger_reason"],
        "estimated_tokens_exceeded_trigger"
    );
    assert_eq!(diagnostics["actual_input_tokens"], 41_210);
    assert_eq!(diagnostics["estimation_delta_tokens"], 10);
    assert_eq!(diagnostics["projection_delta_tokens"], 7_410);
    assert_eq!(diagnostics["output_headroom_input_ceiling"], 57_344);
    assert_eq!(diagnostics["available_output_tokens"], 24_336);
    assert_eq!(diagnostics["output_headroom_deficit_tokens"], 0);
}

#[test]
fn synthetic_multiturn_tool_request_exposes_wire_serialization_overhead_over_raw_projection() {
    use holon_domain::ToolSpec;
    use holon_provider::budget::estimate_context_budget;
    use holon_provider::provider::{
        ConversationMessage, ModelBlock, ModelToolCallKind, ProviderTurnRequest, ToolResultBlock,
    };
    use serde_json::json;

    let tools: Vec<ToolSpec> = (0..12)
        .map(|idx| ToolSpec {
            name: format!("WorkspaceTool{idx}"),
            description: format!(
                "Inspect and manipulate structured workspace state for operation group {idx}."
            ),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "Absolute workspace file path."},
                    "query": {"type": "string", "description": "Structured filter query."},
                    "limit": {"type": "integer", "description": "Maximum items to return."}
                },
                "required": ["path"]
            }),
            freeform_grammar: None,
        })
        .collect();
    let mut conversation = vec![ConversationMessage::UserText(
        "Investigate the multi-round token estimation gap.".into(),
    )];
    for round in 0..8 {
        conversation.push(ConversationMessage::AssistantBlocks(vec![
            ModelBlock::Text {
                text: format!("Inspecting workspace module {round} before planning edits."),
            },
            ModelBlock::ToolUse {
                id: format!("call_{round}"),
                name: format!("WorkspaceTool{}", round % 12),
                input: json!({
                    "path": format!("/workspace/crates/module_{round}/src/lib.rs"),
                    "query": "token_estimate|compaction_trigger|max_tokens",
                    "limit": 50
                }),
                kind: ModelToolCallKind::Function,
                provider_data: None,
            },
        ]));
        conversation.push(ConversationMessage::UserToolResults(vec![ToolResultBlock {
            tool_use_id: format!("call_{round}"),
            content: json!({
                "status": "success",
                "matches": [
                    {"file": format!("module_{round}.rs"), "line": 42, "snippet": "estimate_input_tokens(&body)"}
                ]
            })
            .to_string(),
            is_error: false,
            error: None,
        }]));
    }
    let frame = ProviderPromptFrame::plain("You are a repository implementation agent.");
    let projection = ProjectionInputEstimate::new(&frame, &conversation, &tools);
    let (conservative_fallback, source) = projection.estimate(None);
    assert_eq!(source, "unknown_tokenizer_text_margin");

    let request = ProviderTurnRequest {
        dispatch_guard: None,
        continuation_scope_id: None,
        provider_session_id: None,
        prompt_frame: frame,
        conversation,
        tools,
        native_web_search: None,
        response_format: None,
    };
    let wire_body = holon_provider::provider::transports::build_chat_completion_request(
        "qwen4-35b-a3b",
        8_192,
        &request,
        crate::provider::ToolSchemaContract::Relaxed,
        false,
        None,
        "max_tokens",
    )
    .unwrap();
    let wire_budget =
        estimate_context_budget(Some(65_536), 8_192, &wire_body, &["max_tokens"]).unwrap();

    // Wire Chat Completions serialization (function wrappers, emitted schema
    // strictness fields, message envelopes, double-escaped tool arguments)
    // strictly exceeds raw projection estimation, and even exceeds the +30%
    // raw-projection text margin on tool-heavy conversations. Pre-send fallback
    // evaluation reconciles both by taking the conservative max, while still
    // keeping a short request well below compaction trigger.
    assert!(
        wire_budget.estimated_input_tokens > projection.original_tokens,
        "expected Chat Completions wire estimate ({}) > raw projection ({})",
        wire_budget.estimated_input_tokens,
        projection.original_tokens
    );
    let eval = PreSendInputBudgetEvaluation::evaluate(
        Some(65_536),
        8_192,
        52_920,
        projection.original_tokens,
        conservative_fallback,
        source,
        Some(wire_budget.estimated_input_tokens),
        &crate::provider::ProviderInputTokenCountOutcome::fallback("endpoint_unsupported"),
    );
    assert_eq!(
        eval.effective_input_tokens,
        conservative_fallback.max(wire_budget.estimated_input_tokens)
    );
    assert!(eval.effective_input_tokens >= wire_budget.estimated_input_tokens);
    assert!(!eval.output_headroom_insufficient);
    assert!(!eval.exceeds_compaction_trigger);
}
