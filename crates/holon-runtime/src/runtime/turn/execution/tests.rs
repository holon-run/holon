use super::{
    attach_carried_provider_attempts, context_length_exceeded_disposition,
    corrective_replay_blocks, is_empty_length_truncation, live_input_budget,
    merge_reselected_provider_attempts, provider_error_is_safe_for_context_recovery,
    provider_quota_incident_identities_to_resolve, report_tool_allowed,
    visible_assistant_text_blocks, ContextLengthExceededPhase, ContextLengthRecoveryState,
};
use crate::context::ContextConfig;
use crate::provider::{
    provider_turn_error, AttemptTokenUsage, ModelBlock, ModelToolCallKind, ProviderAttemptOutcome,
    ProviderAttemptRecord, ProviderAttemptTimeline, ProviderTransportDiagnostics,
    ProviderTransportTimeline,
};
use crate::runtime::tests::support::test_effective_prompt;
use crate::runtime::turn::TurnRoundRecord;
use crate::tool::names;
use crate::types::TokenUsage;
use anyhow::anyhow;
use chrono::Utc;
use holon_context::turn_local_projection::{
    build_round_estimated_tokens, TurnLocalCompactionConstraints,
};
use serde_json::json;

#[test]
fn visible_assistant_text_blocks_preserve_state_anchor_like_literal_text() {
    let blocks = vec![
        "<state_anchor>\nGoal: inspect runtime\n</state_anchor>\nI found the cause.".into(),
        "<state_anchor> </state_anchor>".into(),
        "The next step is to add a regression test.".into(),
        "The report continues <state_anchor>without a closing tag".into(),
    ];

    assert_eq!(
        visible_assistant_text_blocks(&blocks),
        vec![
            "<state_anchor>\nGoal: inspect runtime\n</state_anchor>\nI found the cause."
                .to_string(),
            "<state_anchor> </state_anchor>".to_string(),
            "The next step is to add a regression test.".to_string(),
            "The report continues <state_anchor>without a closing tag".to_string(),
        ]
    );
}

#[test]
fn corrective_replay_drops_unpaired_managed_tool_use() {
    let blocks = vec![
        ModelBlock::Text {
            text: "report text".to_string(),
        },
        ModelBlock::ToolUse {
            id: "call_1".to_string(),
            name: names::MEMORY_SEARCH.to_string(),
            input: json!({"query": "report"}),
            kind: ModelToolCallKind::Function,
            provider_data: None,
        },
    ];

    let replay = corrective_replay_blocks(&blocks);

    assert_eq!(replay.len(), 1);
    assert!(matches!(
        &replay[0],
        ModelBlock::Text { text } if text == "report text"
    ));
}

#[test]
fn report_tools_preserve_ordinary_tools_but_exclude_terminal_intents() {
    assert!(report_tool_allowed(names::MEMORY_SEARCH));
    assert!(report_tool_allowed(names::GET_WORK_ITEM));
    assert!(!report_tool_allowed(names::COMPLETE_WORK_ITEM));
    assert!(!report_tool_allowed(names::WAIT_FOR));
    assert!(!report_tool_allowed(names::PICK_WORK_ITEM));
    assert!(!report_tool_allowed(names::SLEEP));
    assert!(report_tool_allowed(names::EXEC_COMMAND));
    assert!(report_tool_allowed(names::EXEC_COMMAND_BATCH));
    assert!(report_tool_allowed(names::APPLY_PATCH));
    assert!(report_tool_allowed(names::REMOVE_WORKTREE));
    assert!(report_tool_allowed(names::SWITCH_WORKSPACE));
    assert!(report_tool_allowed(names::UPDATE_WORK_ITEM));
}

fn quota_attempt(
    model_ref: &str,
    outcome: ProviderAttemptOutcome,
    failure_kind: Option<&str>,
) -> ProviderAttemptRecord {
    ProviderAttemptRecord {
        provider: "test".into(),
        model_ref: model_ref.into(),
        attempt: 1,
        max_attempts: 1,
        started_at: None,
        completed_at: None,
        duration_ms: None,
        failure_kind: failure_kind.map(str::to_owned),
        disposition: None,
        outcome,
        advanced_to_fallback: false,
        backoff_ms: None,
        backoff_source: None,
        token_usage: None,
        cache_usage: None,
        normalized_token_usage: None,
        provider_message_id: None,
        provider_request_id: None,
        provider_http_trace_id: None,
        transport_diagnostics: None,
        transport_timeline: None,
        transport: None,
        served_service_tier: None,
    }
}

fn reselection_failure_timeline(model: &str, input: u64, output: u64) -> ProviderAttemptTimeline {
    let mut attempt = quota_attempt(
        model,
        ProviderAttemptOutcome::RetriesExhausted,
        Some("transport"),
    );
    attempt.token_usage = Some(TokenUsage::new(input, output));
    ProviderAttemptTimeline {
        attempts: vec![attempt],
        requested_model_ref: model.into(),
        active_model_ref: Some(model.into()),
        winning_model_ref: None,
        pending_fallback_model_ref: None,
        pending_fallback_disposition: None,
        aggregated_token_usage: Some(TokenUsage::new(input, output)),
    }
}

#[test]
fn reselection_merges_failure_usage_and_carried_attempts() {
    let previous = reselection_failure_timeline("primary/model", 7, 11);
    let current = reselection_failure_timeline("fallback/model", 3, 5);
    let error = provider_turn_error(
        "fallback failed",
        current,
        std::io::Error::new(std::io::ErrorKind::ConnectionReset, "transport source").into(),
    );
    let error = merge_reselected_provider_attempts(Some(&previous), Err(error)).unwrap_err();
    assert_eq!(
        error
            .chain()
            .find_map(|source| source.downcast_ref::<std::io::Error>())
            .unwrap()
            .kind(),
        std::io::ErrorKind::ConnectionReset,
        "case=merged_terminal_failure"
    );
    let timeline = crate::provider::provider_attempt_timeline(&error).unwrap();
    assert_eq!(timeline.requested_model_ref, "primary/model");
    assert_eq!(timeline.active_model_ref.as_deref(), Some("fallback/model"));
    assert!(timeline.winning_model_ref.is_none());
    assert_eq!(timeline.attempts.len(), 2);
    assert_eq!(timeline.attempts[0].model_ref, "primary/model");
    assert_eq!(timeline.attempts[1].model_ref, "fallback/model");
    assert_eq!(
        timeline.aggregated_token_usage,
        Some(TokenUsage::new(10, 16))
    );

    // A subsequent local rejection adds neither an HTTP attempt nor usage.
    let local_err =
        merge_reselected_provider_attempts(Some(timeline), Err(anyhow!("local rejection")))
            .unwrap_err();
    assert_eq!(
        crate::provider::provider_attempt_timeline(&local_err).unwrap(),
        timeline,
        "case=subsequent_local_rejection"
    );

    // Early break error attaches carried attempts only when present.
    let carried =
        attach_carried_provider_attempts(Some(&previous), anyhow!("interjection probe failed"));
    assert_eq!(
        crate::provider::provider_attempt_timeline(&carried),
        Some(&previous),
        "case=early_break_with_carried"
    );
    assert!(
        carried.to_string().contains("interjection probe failed"),
        "case=early_break_with_carried"
    );
    let uncarried = attach_carried_provider_attempts(None, anyhow!("no carried attempts"));
    assert_eq!(
        crate::provider::provider_attempt_timeline(&uncarried),
        None,
        "case=early_break_without_carried"
    );
}

#[test]
fn reselection_preserves_typed_errors_with_and_without_prior_attempts() {
    use crate::runtime_error::{describe_runtime_error, RuntimeError, RuntimeErrorDomain};

    let previous = reselection_failure_timeline("primary/model", 7, 11);

    // case=typed_runtime_error
    let expected = RuntimeError::new(
        RuntimeErrorDomain::Conflict,
        "provider_dispatch_rejected",
        "Local provider dispatch admission rejected this send before IO.",
    )
    .with_safe_context("stage", "before_dispatch")
    .with_safe_context("predicate", "stale_execution")
    .with_safe_context("recovery_disposition", "execution_reentry")
    .with_recovery_hint("Recheck the canonical execution.");
    let expected = anyhow!("dispatch guard rejected").context(expected);
    let descriptor = describe_runtime_error(&expected);
    let runtime_err =
        merge_reselected_provider_attempts(Some(&previous), Err(expected)).unwrap_err();
    assert!(
        runtime_err.downcast_ref::<RuntimeError>().is_some(),
        "case=typed_runtime_error"
    );
    let actual = describe_runtime_error(&runtime_err);
    assert_eq!(
        actual.domain,
        RuntimeErrorDomain::Conflict,
        "case=typed_runtime_error"
    );
    assert_eq!(
        actual.code, "provider_dispatch_rejected",
        "case=typed_runtime_error"
    );
    assert!(!actual.retryable, "case=typed_runtime_error");
    assert_eq!(
        actual.safe_context, descriptor.safe_context,
        "case=typed_runtime_error"
    );
    assert_eq!(
        actual.recovery_hint, descriptor.recovery_hint,
        "case=typed_runtime_error"
    );
    assert_eq!(
        crate::provider::provider_attempt_timeline(&runtime_err),
        Some(&previous),
        "case=typed_runtime_error"
    );

    // case=typed_run_abort
    let abort_err = merge_reselected_provider_attempts(
        Some(&previous),
        Err(super::CurrentRunAborted {
            run_id: "cancelled-run".into(),
            reason: "operator stopped".into(),
        }
        .into()),
    )
    .unwrap_err();
    let aborted = abort_err
        .downcast_ref::<super::CurrentRunAborted>()
        .expect("case=typed_run_abort");
    assert_eq!(aborted.run_id, "cancelled-run", "case=typed_run_abort");

    // case=no_prior_http_attempts
    let io_err = merge_reselected_provider_attempts(
        None,
        Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "local rejection").into()),
    )
    .unwrap_err();
    assert!(
        crate::provider::provider_attempt_timeline(&io_err).is_none(),
        "case=no_prior_http_attempts"
    );
    assert_eq!(
        io_err.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::PermissionDenied,
        "case=no_prior_http_attempts"
    );
}

#[test]
fn provider_quota_incident_resolution_by_winning_route_cases() {
    for (case, attempts, winning_model, expected_models) in [
        (
            "fallback_success_does_not_resolve_primary",
            vec![
                quota_attempt(
                    "primary/model",
                    ProviderAttemptOutcome::RetriesExhausted,
                    Some("rate_limited"),
                ),
                quota_attempt("fallback/model", ProviderAttemptOutcome::Succeeded, None),
            ],
            "fallback/model",
            vec![],
        ),
        (
            "winning_route_retry_then_success_resolves",
            vec![
                quota_attempt(
                    "primary/model",
                    ProviderAttemptOutcome::Retrying,
                    Some("rate_limited"),
                ),
                quota_attempt("primary/model", ProviderAttemptOutcome::Succeeded, None),
            ],
            "primary/model",
            vec!["primary/model", "primary/model"],
        ),
        (
            "clean_winning_route_success_resolves",
            vec![quota_attempt(
                "primary/model",
                ProviderAttemptOutcome::Succeeded,
                None,
            )],
            "primary/model",
            vec!["primary/model", "primary/model"],
        ),
    ] {
        let timeline = ProviderAttemptTimeline {
            attempts,
            requested_model_ref: "primary/model".into(),
            active_model_ref: Some(winning_model.into()),
            winning_model_ref: Some(winning_model.into()),
            pending_fallback_model_ref: None,
            pending_fallback_disposition: None,
            aggregated_token_usage: None,
        };
        let resolved = provider_quota_incident_identities_to_resolve(&timeline, "agent")
            .unwrap_or_else(|err| panic!("case={case}: identity resolution failed: {err}"));
        let actual_models: Vec<&str> = resolved.iter().map(|(_, m)| m.as_str()).collect();
        assert_eq!(actual_models, expected_models, "case={case}");
        if expected_models.len() == 2 {
            assert_ne!(resolved[0].0, resolved[1].0, "case={case}: distinct keys");
            let parsed_keys: Vec<serde_json::Value> = resolved
                .iter()
                .map(|(key, _)| {
                    serde_json::from_str(key)
                        .unwrap_or_else(|err| panic!("case={case}: invalid key: {err}"))
                })
                .collect();
            assert!(
                parsed_keys.iter().any(|key| {
                    key.get("version") == Some(&json!(2))
                        && key.get("model_ref") == Some(&json!("primary/model"))
                        && key
                            .get("identity")
                            .and_then(|identity| identity.get("confidence"))
                            == Some(&json!("coarse"))
                }),
                "case={case}: missing model-local v2 key"
            );
            assert!(
                parsed_keys.iter().any(|key| {
                    key.get("version").is_none()
                        && key.get("scope").is_some()
                        && key.get("confidence") == Some(&json!("coarse"))
                }),
                "case={case}: missing legacy key"
            );
        }
    }
}

#[test]
fn provider_quota_resolution_retires_legacy_and_model_local_coarse_keys() {
    let timeline = ProviderAttemptTimeline {
        attempts: vec![
            quota_attempt(
                "primary/model",
                ProviderAttemptOutcome::Retrying,
                Some("rate_limited"),
            ),
            quota_attempt("primary/model", ProviderAttemptOutcome::Succeeded, None),
        ],
        requested_model_ref: "primary/model".into(),
        active_model_ref: Some("primary/model".into()),
        winning_model_ref: Some("primary/model".into()),
        pending_fallback_model_ref: None,
        pending_fallback_disposition: None,
        aggregated_token_usage: None,
    };

    let resolved = provider_quota_incident_identities_to_resolve(&timeline, "agent").unwrap();
    assert_eq!(resolved.len(), 2);
    assert_eq!(
        resolved
            .iter()
            .map(|(_, model_ref)| model_ref.as_str())
            .collect::<Vec<_>>(),
        vec!["primary/model", "primary/model"]
    );
    assert_ne!(resolved[0].0, resolved[1].0);
    let parsed_keys: Vec<serde_json::Value> = resolved
        .iter()
        .map(|(key, _)| serde_json::from_str(key).unwrap())
        .collect();
    assert!(parsed_keys.iter().any(|key| {
        key.get("version") == Some(&json!(2))
            && key.get("model_ref") == Some(&json!("primary/model"))
            && key
                .get("identity")
                .and_then(|identity| identity.get("confidence"))
                == Some(&json!("coarse"))
    }));
    assert!(parsed_keys.iter().any(|key| {
        key.get("version").is_none()
            && key.get("scope").is_some()
            && key.get("confidence") == Some(&json!("coarse"))
    }));
}

fn context_error(provider_message_id: Option<&str>, streaming: bool) -> anyhow::Error {
    let now = Utc::now();
    let timeline = ProviderAttemptTimeline {
        attempts: vec![ProviderAttemptRecord {
            provider: "test".into(),
            model_ref: "test/model".into(),
            attempt: 1,
            max_attempts: 1,
            started_at: Some(now),
            completed_at: None,
            duration_ms: None,
            failure_kind: Some("context_length_exceeded".into()),
            disposition: None,
            outcome: ProviderAttemptOutcome::FailFastAborted,
            advanced_to_fallback: false,
            backoff_ms: None,
            backoff_source: None,
            token_usage: None,
            cache_usage: None,
            normalized_token_usage: None,
            provider_message_id: provider_message_id.map(str::to_owned),
            provider_request_id: None,
            provider_http_trace_id: None,
            transport_diagnostics: None,
            transport_timeline: Some(ProviderTransportTimeline {
                request_started_at: now,
                response_headers_at: now,
                response_body_completed_at: None,
                parse_completed_at: now,
                streaming,
            }),
            transport: None,
            served_service_tier: None,
        }],
        requested_model_ref: "test/model".into(),
        active_model_ref: None,
        winning_model_ref: None,
        pending_fallback_model_ref: None,
        pending_fallback_disposition: None,
        aggregated_token_usage: None,
    };
    provider_turn_error("context_length_exceeded", timeline, anyhow!("test source"))
}

fn streaming_route_context_error(
    status: Option<u16>,
    streaming: Option<bool>,
    response_stream_started: Option<bool>,
    provider_message_id: Option<&str>,
    token_usage: Option<TokenUsage>,
    normalized_token_usage: Option<AttemptTokenUsage>,
) -> anyhow::Error {
    let now = Utc::now();
    let timeline = ProviderAttemptTimeline {
        attempts: vec![ProviderAttemptRecord {
            provider: "anthropic".into(),
            model_ref: "anthropic@default/claude-sonnet-4-6".into(),
            attempt: 1,
            max_attempts: 1,
            started_at: Some(now),
            completed_at: Some(now),
            duration_ms: Some(1),
            failure_kind: Some("contract_error".into()),
            disposition: Some("fail_fast".into()),
            outcome: ProviderAttemptOutcome::FailFastAborted,
            advanced_to_fallback: false,
            backoff_ms: None,
            backoff_source: None,
            token_usage,
            cache_usage: None,
            normalized_token_usage,
            provider_message_id: provider_message_id.map(str::to_owned),
            provider_request_id: None,
            provider_http_trace_id: None,
            transport_diagnostics: Some(ProviderTransportDiagnostics {
                stage: "response_status".into(),
                streaming,
                response_stream_started,
                provider: Some("anthropic".into()),
                model_ref: Some("anthropic@default/claude-sonnet-4-6".into()),
                url: None,
                status,
                stream_read_error: None,
                stream_body_bytes_received: None,
                stream_chunk_count: None,
                sse_event_count: None,
                reqwest: None,
                context_budget: None,
                http_trace: None,
                quota_identity: None,
                retry_after_not_before: None,
                throttle: None,
                source_chain: Vec::new(),
            }),
            transport_timeline: None,
            transport: Some("anthropic_messages".into()),
            served_service_tier: None,
        }],
        requested_model_ref: "anthropic@default/claude-sonnet-4-6".into(),
        active_model_ref: None,
        winning_model_ref: None,
        pending_fallback_model_ref: None,
        pending_fallback_disposition: None,
        aggregated_token_usage: None,
    };
    provider_turn_error("context_length_exceeded", timeline, anyhow!("test source"))
}

#[test]
fn context_recovery_requires_a_pre_side_effect_provider_failure() {
    assert!(provider_error_is_safe_for_context_recovery(&context_error(
        None, false
    )));
    assert!(!provider_error_is_safe_for_context_recovery(
        &context_error(Some("message-1"), false)
    ));
    assert!(!provider_error_is_safe_for_context_recovery(
        &context_error(None, true)
    ));

    // Streaming route rejected pre-stream (HTTP 400/413): streaming=true, response_stream_started=false.
    assert!(
        provider_error_is_safe_for_context_recovery(&streaming_route_context_error(
            Some(400),
            Some(true),
            Some(false),
            None,
            None,
            None,
        )),
        "case=streaming_route_pre_stream_http_400"
    );
    assert!(
        provider_error_is_safe_for_context_recovery(&streaming_route_context_error(
            Some(413),
            Some(true),
            Some(false),
            None,
            None,
            None,
        )),
        "case=streaming_route_pre_stream_http_413"
    );

    // Mid-stream failure after 2xx SSE started stays fail-closed even with zero tokens.
    assert!(
        !provider_error_is_safe_for_context_recovery(&streaming_route_context_error(
            None,
            Some(true),
            Some(true),
            None,
            None,
            None,
        )),
        "case=streaming_route_after_stream_started"
    );

    // Unknown response_stream_started stays fail-closed.
    assert!(
        !provider_error_is_safe_for_context_recovery(&streaming_route_context_error(
            Some(400),
            Some(true),
            None,
            None,
            None,
            None,
        )),
        "case=streaming_route_unknown_stream_started"
    );

    // Non-zero output or reasoning tokens stay fail-closed.
    assert!(
        !provider_error_is_safe_for_context_recovery(&streaming_route_context_error(
            Some(400),
            Some(true),
            Some(false),
            None,
            Some(TokenUsage::new(100, 1)),
            None,
        )),
        "case=nonzero_output_tokens"
    );
    assert!(
        !provider_error_is_safe_for_context_recovery(&streaming_route_context_error(
            Some(400),
            Some(true),
            Some(false),
            None,
            None,
            Some(AttemptTokenUsage::from_inclusive_input(
                100,
                0,
                0,
                0,
                Some(5),
            )),
        )),
        "case=nonzero_reasoning_tokens"
    );

    let unknown_transport_timeline = {
        let now = Utc::now();
        let timeline = ProviderAttemptTimeline {
            attempts: vec![ProviderAttemptRecord {
                provider: "test".into(),
                model_ref: "test/model".into(),
                attempt: 1,
                max_attempts: 1,
                started_at: Some(now),
                completed_at: None,
                duration_ms: None,
                failure_kind: Some("context_length_exceeded".into()),
                disposition: None,
                outcome: ProviderAttemptOutcome::FailFastAborted,
                advanced_to_fallback: false,
                backoff_ms: None,
                backoff_source: None,
                token_usage: None,
                cache_usage: None,
                normalized_token_usage: None,
                provider_message_id: None,
                provider_request_id: None,
                provider_http_trace_id: None,
                transport_diagnostics: None,
                transport_timeline: None,
                transport: None,
                served_service_tier: None,
            }],
            requested_model_ref: "test/model".into(),
            active_model_ref: None,
            winning_model_ref: None,
            pending_fallback_model_ref: None,
            pending_fallback_disposition: None,
            aggregated_token_usage: None,
        };
        provider_turn_error("context_length_exceeded", timeline, anyhow!("test source"))
    };
    assert!(!provider_error_is_safe_for_context_recovery(
        &unknown_transport_timeline
    ));
    assert!(
        !provider_error_is_safe_for_context_recovery(&anyhow!("context_length_exceeded")),
        "case=missing_provider_timeline"
    );
}

#[test]
fn live_input_budget_uses_projected_baseline_after_compaction() {
    let prompt = test_effective_prompt();
    // 10 rounds * ~3,000 tokens each = ~30,000 raw tokens, well above prompt_budget (12,000).
    let rounds: Vec<TurnRoundRecord> = (1..=10)
        .map(|round| {
            let text = format!("round {round} {}", "analysis ".repeat(1_300));
            let assistant_blocks = vec![ModelBlock::Text { text: text.clone() }];
            TurnRoundRecord {
                round,
                inference_time: None,
                estimated_tokens: build_round_estimated_tokens(&assistant_blocks, &[], &[]),
                assistant_blocks,
                text_blocks: vec![text],
                tool_calls: Vec::new(),
                tool_results: Vec::new(),
                tool_result_envelopes: Vec::new(),
                follow_up_user_texts: Vec::new(),
                runtime_control_texts: Vec::new(),
                output_limit_recovery_continuation: false,
            }
        })
        .collect();
    let raw_round_tokens: usize = rounds.iter().map(|round| round.estimated_tokens).sum();
    let mut config = ContextConfig::default();
    config.prompt_budget_estimated_tokens = 12_000;
    config.compaction_trigger_estimated_tokens = 9_000;
    config.compaction_keep_recent_estimated_tokens = 3_500;
    assert!(
        raw_round_tokens > config.prompt_budget_estimated_tokens,
        "fixture raw rounds ({raw_round_tokens}) should exceed prompt budget ({})",
        config.prompt_budget_estimated_tokens
    );

    let budget = live_input_budget(
        &prompt,
        &rounds,
        &[],
        &config,
        2_500,
        &TurnLocalCompactionConstraints::default(),
        &holon_context::turn_local_projection::ActiveCompactionCut::default(),
    );
    assert!(
        budget.tokens > 0,
        "compacted long turn must still retain positive live_input_budget for P2 inputs, got 0"
    );
    assert!(
        budget.tokens < config.prompt_budget_estimated_tokens,
        "live_input_budget ({}) must deduct the projected baseline from prompt_budget ({})",
        budget.tokens,
        config.prompt_budget_estimated_tokens
    );
}

#[test]
fn context_length_exceeded_disposition_distinguishes_all_three_phases() {
    let pre_stream_413 =
        streaming_route_context_error(Some(413), Some(true), Some(false), None, None, None);
    let mid_stream_200 =
        streaming_route_context_error(Some(200), Some(true), Some(true), None, None, None);

    assert_eq!(
        context_length_exceeded_disposition(
            &mid_stream_200,
            false,
            ContextLengthRecoveryState::Unused,
        ),
        (
            ContextLengthExceededPhase::NotRetried,
            "the response stream had already started and cannot be safely replayed",
        )
    );
    assert_eq!(
        context_length_exceeded_disposition(
            &pre_stream_413,
            true,
            ContextLengthRecoveryState::InFlight,
        ),
        (
            ContextLengthExceededPhase::RecoveryRetryFailed,
            "the single recovery request was also rejected",
        )
    );
    assert_eq!(
        context_length_exceeded_disposition(
            &pre_stream_413,
            false,
            ContextLengthRecoveryState::SucceededEarlierRound { recovered_round: 2 },
        ),
        (
            ContextLengthExceededPhase::PostRecoveryOverflow,
            "context overflow recurred after the turn's single recovery had already succeeded",
        )
    );
}

#[test]
fn empty_length_truncation_only_matches_empty_agent_response_with_length() {
    use crate::types::AssistantRoundPurpose;

    for (case, purpose, stop_reason, has_visible_text, has_tool_calls, expected) in [
        (
            "empty_length_agent_response",
            AssistantRoundPurpose::AgentResponse,
            Some("length"),
            false,
            false,
            true,
        ),
        (
            "length_with_visible_text_is_not_empty",
            AssistantRoundPurpose::AgentResponse,
            Some("length"),
            true,
            false,
            false,
        ),
        (
            "length_with_tool_calls_is_not_empty",
            AssistantRoundPurpose::AgentResponse,
            Some("length"),
            false,
            true,
            false,
        ),
        (
            "length_with_text_and_tool_calls_is_not_empty",
            AssistantRoundPurpose::AgentResponse,
            Some("length"),
            true,
            true,
            false,
        ),
        (
            "stop_with_no_content_is_not_length_truncation",
            AssistantRoundPurpose::AgentResponse,
            Some("stop"),
            false,
            false,
            false,
        ),
        (
            "none_stop_reason_is_not_length_truncation",
            AssistantRoundPurpose::AgentResponse,
            None,
            false,
            false,
            false,
        ),
        (
            "runtime_checkpoint_purpose_is_excluded",
            AssistantRoundPurpose::RuntimeCheckpoint,
            Some("length"),
            false,
            false,
            false,
        ),
    ] {
        assert_eq!(
            is_empty_length_truncation(purpose, stop_reason, has_visible_text, has_tool_calls),
            expected,
            "case={case}"
        );
    }
}

fn tool_round_with_output_ref(
    round: usize,
    output_ref_chars: usize,
    stdout_repeats: usize,
) -> TurnRoundRecord {
    use crate::provider::ToolResultBlock;
    use crate::tool::spec::{ToolResultEnvelope, ToolResultStatus};
    use crate::tool::ToolCall;

    let call = ToolCall {
        id: format!("call_r{round}"),
        name: names::EXEC_COMMAND.to_string(),
        input: json!({ "cmd": format!("echo round-{round}") }),
    };
    let output_ref = format!("artifact://r{round}/{}", "p".repeat(output_ref_chars));
    let stdout_preview = "STDOUT_SEGMENT_".repeat(stdout_repeats);
    let envelope = ToolResultEnvelope {
        tool_name: names::EXEC_COMMAND.to_string(),
        status: ToolResultStatus::Success,
        summary_text: Some(format!("command round-{round} exited with status 0")),
        input_coercion: None,
        result: Some(json!({
            "outcome": "completed",
            "exit_status": 0,
            "truncated": true,
            "output_ref": output_ref,
            "stdout_preview": stdout_preview,
            "stderr_preview": "",
        })),
        error: None,
    };
    let rendered = serde_json::to_string(&envelope).unwrap();
    let assistant_blocks = vec![
        ModelBlock::Text {
            text: format!("Running round {round}"),
        },
        ModelBlock::ToolUse {
            id: call.id.clone(),
            name: call.name.clone(),
            input: call.input.clone(),
            kind: ModelToolCallKind::Function,
            provider_data: None,
        },
    ];
    let tool_results = vec![ToolResultBlock {
        tool_use_id: call.id.clone(),
        content: rendered,
        is_error: false,
        error: None,
    }];
    TurnRoundRecord {
        inference_time: None,
        round,
        estimated_tokens: build_round_estimated_tokens(&assistant_blocks, &tool_results, &[]),
        assistant_blocks,
        text_blocks: vec![format!("Running round {round}")],
        tool_calls: vec![call],
        tool_results,
        tool_result_envelopes: vec![envelope],
        follow_up_user_texts: Vec::new(),
        runtime_control_texts: Vec::new(),
        output_limit_recovery_continuation: false,
    }
}

async fn build_prompt_with_reducible_recent_turns(
    provider: std::sync::Arc<dyn crate::provider::AgentProvider>,
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    crate::runtime::RuntimeHandle,
    crate::prompt::EffectivePrompt,
    Vec<holon_tools::ToolSpec>,
) {
    use crate::runtime::tests::support::context_config;
    use crate::runtime::tests::turns::publish_committed_history_fixture;
    use crate::runtime::RuntimeHandle;
    use crate::types::AuthorityClass;

    let dir = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider,
        "default".into(),
        ContextConfig {
            prompt_budget_estimated_tokens: 128_000,
            turn_projection_budget_ratio: 1.0,
            turn_projection_min_budget: 0,
            turn_projection_max_budget: 6_000,
            recent_messages: 30,
            callback_base_url: String::new(),
            ..context_config()
        },
    )
    .unwrap();
    let (_, available_tools, _, _, _) = runtime.provider_tool_selection().await.unwrap();
    for index in 1..=28 {
        publish_committed_history_fixture(
            &runtime,
            &format!("turn-stage3-history-{index}"),
            index,
            None,
            format!(
                "historical context {index} {}",
                "stage3-history-token ".repeat(600)
            ),
        )
        .await;
    }
    let prompt = runtime
        .preview_prompt(
            "continue after large history".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();
    (dir, workspace, runtime, prompt, available_tools)
}

#[tokio::test]
async fn pre_send_stage2_composes_valid_512_cap_with_stage3_and_falls_back_when_all_unfit() {
    use super::super::input_budget::PreSendInputBudgetEvaluation;
    use super::{
        build_continuation_request, build_provider_prompt_frame,
        prepare_pre_send_continuation_compaction,
    };
    use crate::provider::{
        ContinuationScopeId, ProviderInputTokenCount, ProviderInputTokenCountOutcome,
        ProviderInputTokenCountSource, ProviderSessionId,
    };
    use crate::runtime::tests::support::StubProvider;
    use holon_context::turn_local_projection::{
        build_turn_local_projection_with_hysteresis, recovery_tool_output_budget_ladder,
        ActiveCompactionCut, ProjectionInputEstimate, TurnLocalProjectionOptions,
        TurnLocalProjectionOutcome,
    };

    let (_dir, _ws, _runtime, prompt, tools) =
        build_prompt_with_reducible_recent_turns(std::sync::Arc::new(StubProvider::new("unused")))
            .await;
    let reduced_zero = prompt
        .reproject_recent_turns(0, &tools)
        .expect("fixture must have removable recent_turns");
    let session_id = ProviderSessionId::from_runtime_identity("test-rt", "default", 1);
    let inference_time = "Current time: 2026-12-25T05:00:00Z (UTC)";
    let effective_prompt_budget = 57_344usize;
    let effective_trigger_budget = 44_000usize;
    let keep_recent_budget = 16_720usize;
    let default_tool_budget = 2_500usize;

    // Subcase A: 512 fits minimum receipt while 256/128/64 fail structural projection;
    // neither 512 alone nor recent_turns=0 alone clears headroom ceiling, only combined passes.
    {
        let r1 = tool_round_with_output_ref(1, 40, 60);
        let r2 = tool_round_with_output_ref(2, 1_280, 560);
        let rounds = vec![r1, r2];
        let mut base_constraints = TurnLocalCompactionConstraints::default();
        base_constraints.min_compacted_rounds = 1;
        base_constraints.max_exact_tail_rounds = Some(1);
        let ladder =
            recovery_tool_output_budget_ladder(&rounds, 1, default_tool_budget, &base_constraints);
        assert_eq!(ladder, vec![512, 256, 128, 64]);

        let project_tokens = |p: &crate::prompt::EffectivePrompt,
                              c: &TurnLocalCompactionConstraints|
         -> Option<usize> {
            let frame = build_provider_prompt_frame(p);
            let mut cut = ActiveCompactionCut::default();
            let TurnLocalProjectionOutcome::Projection(proj) =
                build_turn_local_projection_with_hysteresis(
                    &frame,
                    &rounds,
                    &tools,
                    TurnLocalProjectionOptions {
                        request_prompt_budget: effective_prompt_budget,
                        compaction_trigger_budget: effective_trigger_budget,
                        keep_recent_budget,
                        tool_output_budget: default_tool_budget,
                        output_headroom_input_ceiling: None,
                        calibrated_positive_delta_tokens: 0,
                        active_tail_tool_output_trigger: Some(usize::MAX),
                        remote_window_effective_tokens: None,
                    },
                    None,
                    Some(inference_time),
                    c,
                    &mut cut,
                    |est, _| est.original_tokens,
                )
            else {
                return None;
            };
            let req = build_continuation_request(
                ContinuationScopeId::new("default"),
                Some(session_id.clone()),
                frame,
                proj.conversation,
                tools.clone(),
                None,
            );
            Some(
                ProjectionInputEstimate::new(&req.prompt_frame, &req.conversation, &req.tools)
                    .original_tokens,
            )
        };

        let initial_orig = project_tokens(&prompt, &base_constraints).expect("initial projection");
        let mut cap_512 = base_constraints.clone();
        cap_512.round_tool_output_budgets.insert(2, 512);
        let orig_512_only = project_tokens(&prompt, &cap_512).expect("512 must be projectable");
        for tight in [256usize, 128, 64] {
            let mut tight_c = base_constraints.clone();
            tight_c.round_tool_output_budgets.insert(2, tight);
            assert!(
                project_tokens(&prompt, &tight_c).is_none(),
                "tool_budget={tight} must fail minimum_compact_tool_receipt_unfit"
            );
        }
        let orig_hist_only =
            project_tokens(&reduced_zero, &base_constraints).expect("history-only projection");
        let orig_combined =
            project_tokens(&reduced_zero, &cap_512).expect("combined 512 + history=0 projection");

        let savings_512 = initial_orig.checked_sub(orig_512_only).unwrap();
        let savings_hist = initial_orig.checked_sub(orig_hist_only).unwrap();
        let savings_combined = initial_orig.checked_sub(orig_combined).unwrap();
        assert!(
            savings_512 > 500,
            "512 cap must yield real savings: {savings_512}"
        );
        assert!(
            savings_hist > 500,
            "history=0 must yield real savings: {savings_hist}"
        );
        let single_max = savings_512.max(savings_hist);
        assert!(
            savings_combined > single_max + 400,
            "combined savings ({savings_combined}) must exceed single-stage max ({single_max})"
        );

        let deficit = single_max + 200;
        let server_counted = effective_prompt_budget + deficit;
        let initial_frame = build_provider_prompt_frame(&prompt);
        let mut initial_cut = ActiveCompactionCut::default();
        let TurnLocalProjectionOutcome::Projection(initial_proj) =
            build_turn_local_projection_with_hysteresis(
                &initial_frame,
                &rounds,
                &tools,
                TurnLocalProjectionOptions {
                    request_prompt_budget: effective_prompt_budget,
                    compaction_trigger_budget: effective_trigger_budget,
                    keep_recent_budget,
                    tool_output_budget: default_tool_budget,
                    output_headroom_input_ceiling: None,
                    calibrated_positive_delta_tokens: 0,
                    active_tail_tool_output_trigger: Some(usize::MAX),
                    remote_window_effective_tokens: None,
                },
                None,
                Some(inference_time),
                &base_constraints,
                &mut initial_cut,
                |est, _| est.original_tokens,
            )
        else {
            panic!("initial projection must succeed");
        };
        let initial_req = build_continuation_request(
            ContinuationScopeId::new("default"),
            Some(session_id.clone()),
            initial_frame,
            initial_proj.conversation,
            tools.clone(),
            None,
        );
        let initial_est = ProjectionInputEstimate::new(
            &initial_req.prompt_frame,
            &initial_req.conversation,
            &initial_req.tools,
        );
        let tokenized = ProviderInputTokenCountOutcome::counted(ProviderInputTokenCount {
            input_tokens: server_counted,
            source: ProviderInputTokenCountSource::LlamaCppTokenize,
            template_applied: true,
        });
        let eval = PreSendInputBudgetEvaluation::evaluate(
            Some(65_536),
            8_192,
            effective_trigger_budget,
            initial_est.original_tokens,
            initial_est.estimate(None).0,
            "unknown_tokenizer_text_margin",
            None,
            &tokenized,
        );
        assert!(eval.output_headroom_insufficient);

        let compacted = prepare_pre_send_continuation_compaction(
            "default",
            &prompt,
            &rounds,
            &tools,
            None,
            &session_id,
            None,
            inference_time,
            effective_prompt_budget,
            effective_trigger_budget,
            keep_recent_budget,
            default_tool_budget,
            &base_constraints,
            &ActiveCompactionCut::default(),
            initial_est,
            &eval,
        )
        .expect("combined Stage 2 (512) + Stage 3 (recent_turns) must recover");

        assert!(
            compacted.recent_turns_reprojected.is_some(),
            "Stage 3 recent_turns reprojection must run and compose with Stage 2"
        );
        assert_eq!(
            compacted
                .committed_constraints
                .round_tool_output_budgets
                .get(&2),
            Some(&512),
            "Stage 2 valid 512 cap must not be overwritten by failing 256/128/64 steps"
        );
        let anchor = holon_context::turn_local_projection::TurnInputCalibration::new(
            initial_est,
            eval.effective_input_tokens,
        );
        let final_est = ProjectionInputEstimate::new(
            &compacted.request.prompt_frame,
            &compacted.request.conversation,
            &compacted.request.tools,
        )
        .estimate(Some(anchor))
        .0;
        assert!(
            final_est <= effective_prompt_budget,
            "combined candidate ({final_est}) must clear headroom ceiling ({effective_prompt_budget})"
        );
    }

    // Subcase B: No valid Stage 2 ladder step (even 512 fails minimum receipt) falls back
    // to baseline constraints without per-round tool caps so Stage 3 still recovers.
    {
        let r1 = tool_round_with_output_ref(1, 40, 60);
        let r2 = tool_round_with_output_ref(2, 2_250, 560);
        let rounds = vec![r1, r2];
        let mut base_constraints = TurnLocalCompactionConstraints::default();
        base_constraints.min_compacted_rounds = 1;
        base_constraints.max_exact_tail_rounds = Some(1);

        let initial_frame = build_provider_prompt_frame(&prompt);
        let mut initial_cut = ActiveCompactionCut::default();
        let TurnLocalProjectionOutcome::Projection(initial_proj) =
            build_turn_local_projection_with_hysteresis(
                &initial_frame,
                &rounds,
                &tools,
                TurnLocalProjectionOptions {
                    request_prompt_budget: effective_prompt_budget,
                    compaction_trigger_budget: effective_trigger_budget,
                    keep_recent_budget,
                    tool_output_budget: default_tool_budget,
                    output_headroom_input_ceiling: None,
                    calibrated_positive_delta_tokens: 0,
                    active_tail_tool_output_trigger: Some(usize::MAX),
                    remote_window_effective_tokens: None,
                },
                None,
                Some(inference_time),
                &base_constraints,
                &mut initial_cut,
                |est, _| est.original_tokens,
            )
        else {
            panic!("initial projection must succeed");
        };
        let initial_req = build_continuation_request(
            ContinuationScopeId::new("default"),
            Some(session_id.clone()),
            initial_frame,
            initial_proj.conversation,
            tools.clone(),
            None,
        );
        let initial_est = ProjectionInputEstimate::new(
            &initial_req.prompt_frame,
            &initial_req.conversation,
            &initial_req.tools,
        );
        let tokenized = ProviderInputTokenCountOutcome::counted(ProviderInputTokenCount {
            input_tokens: effective_prompt_budget + 500,
            source: ProviderInputTokenCountSource::LlamaCppTokenize,
            template_applied: true,
        });
        let eval = PreSendInputBudgetEvaluation::evaluate(
            Some(65_536),
            8_192,
            effective_trigger_budget,
            initial_est.original_tokens,
            initial_est.estimate(None).0,
            "unknown_tokenizer_text_margin",
            None,
            &tokenized,
        );
        let compacted = prepare_pre_send_continuation_compaction(
            "default",
            &prompt,
            &rounds,
            &tools,
            None,
            &session_id,
            None,
            inference_time,
            effective_prompt_budget,
            effective_trigger_budget,
            keep_recent_budget,
            default_tool_budget,
            &base_constraints,
            &ActiveCompactionCut::default(),
            initial_est,
            &eval,
        )
        .expect(
            "Stage 3 must fall back to unpoisoned baseline constraints when all Stage 2 steps fail",
        );
        assert!(compacted.recent_turns_reprojected.is_some());
        assert!(
            compacted
                .committed_constraints
                .round_tool_output_budgets
                .is_empty(),
            "no invalid Stage 2 tool cap may leak when all ladder steps fail"
        );
    }
}

#[tokio::test]
async fn reactive_context_retry_stage2_composes_with_stage3_and_rejects_unverified_preview_with_zero_retries(
) {
    use super::{
        build_continuation_request, build_provider_prompt_frame,
        prepare_continuation_context_recovery_candidate, ContextRetryPath, LoopControlOptions,
    };
    use crate::provider::{
        AgentProvider, ContinuationScopeId, ProviderSessionId, ProviderTurnRequest,
        ProviderTurnResponse,
    };
    use crate::types::{AuthorityClass, TurnTerminalKind};
    use async_trait::async_trait;
    use holon_context::turn_local_projection::{
        build_turn_local_projection_with_hysteresis, ActiveCompactionCut, ProjectionInputEstimate,
        TurnLocalProjectionOptions, TurnLocalProjectionOutcome,
    };
    use holon_provider::provider::ContextRetryPreview;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;

    struct WireCeilingPreviewProvider {
        ceiling: AtomicUsize,
        mismatch_previous_wire: AtomicBool,
    }

    impl WireCeilingPreviewProvider {
        fn estimate(req: &ProviderTurnRequest) -> usize {
            ProjectionInputEstimate::new(&req.prompt_frame, &req.conversation, &req.tools)
                .original_tokens
        }
    }

    #[async_trait]
    impl AgentProvider for WireCeilingPreviewProvider {
        fn preview_context_retry(
            &self,
            previous: &ProviderTurnRequest,
            candidate: &ProviderTurnRequest,
        ) -> Option<ContextRetryPreview> {
            let prev = Self::estimate(previous);
            let cand = Self::estimate(candidate);
            let reported_prev = if self.mismatch_previous_wire.load(Ordering::SeqCst) {
                prev + 77
            } else {
                prev
            };
            let ceiling = self.ceiling.load(Ordering::SeqCst);
            Some(ContextRetryPreview {
                previous_input_tokens: reported_prev,
                candidate_input_tokens: cand,
                requested_output_tokens: 1_024,
                effective_output_tokens: 1_024,
                fits: cand <= ceiling,
                smaller: cand < prev,
            })
        }

        async fn complete_turn(
            &self,
            _request: ProviderTurnRequest,
        ) -> anyhow::Result<ProviderTurnResponse> {
            unreachable!("direct helper test does not invoke complete_turn")
        }
    }

    let preview_provider = Arc::new(WireCeilingPreviewProvider {
        ceiling: AtomicUsize::new(0),
        mismatch_previous_wire: AtomicBool::new(false),
    });
    let (_dir, _ws, runtime, prompt, tools) =
        build_prompt_with_reducible_recent_turns(preview_provider.clone()).await;
    let reduced_zero = prompt.reproject_recent_turns(0, &tools).unwrap();
    let cfg = runtime.current_context_config().await;
    let session_id = ProviderSessionId::from_runtime_identity("reactive-rt", "default", 1);
    let inference_time = "Current time: 2026-12-25T05:00:00Z (UTC)";
    let default_tool_budget = 2_500usize;

    // Subcase A: 512 is structurally projectable (smaller, but preview.fits=false alone),
    // 256/128/64 fail structural projection, history=0 alone also has preview.fits=false,
    // and combined 512 + Stage 3 recent_turns passes preview verification.
    {
        let rounds = vec![
            tool_round_with_output_ref(1, 40, 60),
            tool_round_with_output_ref(2, 1_280, 560),
        ];
        let project_req = |p: &crate::prompt::EffectivePrompt,
                           c: &TurnLocalCompactionConstraints| {
            let frame = build_provider_prompt_frame(p);
            let mut cut = ActiveCompactionCut::default();
            let TurnLocalProjectionOutcome::Projection(proj) =
                build_turn_local_projection_with_hysteresis(
                    &frame,
                    &rounds,
                    &tools,
                    TurnLocalProjectionOptions {
                        request_prompt_budget: cfg.prompt_budget_estimated_tokens,
                        compaction_trigger_budget: cfg.compaction_trigger_estimated_tokens,
                        keep_recent_budget: cfg.compaction_keep_recent_estimated_tokens,
                        tool_output_budget: default_tool_budget,
                        output_headroom_input_ceiling: None,
                        calibrated_positive_delta_tokens: 0,
                        active_tail_tool_output_trigger: Some(usize::MAX),
                        remote_window_effective_tokens: None,
                    },
                    None,
                    Some(inference_time),
                    c,
                    &mut cut,
                    |est, _| est.original_tokens,
                )
            else {
                panic!("expected projectable fixture");
            };
            build_continuation_request(
                ContinuationScopeId::new("default"),
                Some(session_id.clone()),
                frame,
                proj.conversation,
                tools.clone(),
                None,
            )
        };

        let previous_req = project_req(&prompt, &TurnLocalCompactionConstraints::default());
        let prev_wire = WireCeilingPreviewProvider::estimate(&previous_req);

        let mut strict_no_tool = TurnLocalCompactionConstraints::default();
        strict_no_tool.min_compacted_rounds = 1;
        strict_no_tool.max_exact_tail_rounds = Some(1);
        let mut strict_512 = strict_no_tool.clone();
        strict_512.round_tool_output_budgets.insert(2, 512);

        let wire_512_only =
            WireCeilingPreviewProvider::estimate(&project_req(&prompt, &strict_512));
        let wire_hist_only =
            WireCeilingPreviewProvider::estimate(&project_req(&reduced_zero, &strict_no_tool));
        let wire_combined =
            WireCeilingPreviewProvider::estimate(&project_req(&reduced_zero, &strict_512));
        let single_best_wire = wire_512_only.min(wire_hist_only);
        assert!(
            wire_combined + 400 < single_best_wire,
            "combined wire ({wire_combined}) must sit well below best single-stage wire ({single_best_wire})"
        );

        // Set ceiling strictly below both single-stage candidates, above combined.
        let ceiling = single_best_wire - 200;
        assert!(wire_combined <= ceiling);
        preview_provider.ceiling.store(ceiling, Ordering::SeqCst);
        preview_provider
            .mismatch_previous_wire
            .store(false, Ordering::SeqCst);

        let (reprojected, retry) = prepare_continuation_context_recovery_candidate(
            "default",
            preview_provider.as_ref(),
            &prompt,
            &rounds,
            &tools,
            None,
            &session_id,
            None,
            inference_time,
            &cfg,
            default_tool_budget,
            &TurnLocalCompactionConstraints::default(),
            &ActiveCompactionCut::default(),
            &previous_req,
            prev_wire,
            Some(prev_wire),
            anyhow!("context_length_exceeded"),
        )
        .expect("reactive Stage 2 (512) + Stage 3 (recent_turns) must compose and verify");

        assert!(matches!(retry.path, ContextRetryPath::RecentTurns { .. }));
        assert_eq!(
            retry
                .committed_constraints
                .round_tool_output_budgets
                .get(&2),
            Some(&512),
            "reactive Stage 2 must pass structurally projectable 512 cap to Stage 3"
        );
        assert!(retry.preview.fits && retry.preview.smaller);
        assert!(reprojected.recent_turns_initial_budget() < prompt.recent_turns_initial_budget());

        // Subcase C1: When preview mismatches previous wire (or does not fit), candidate is rejected.
        preview_provider
            .mismatch_previous_wire
            .store(true, Ordering::SeqCst);
        let Err((_, err_reason)) = prepare_continuation_context_recovery_candidate(
            "default",
            preview_provider.as_ref(),
            &prompt,
            &rounds,
            &tools,
            None,
            &session_id,
            None,
            inference_time,
            &cfg,
            default_tool_budget,
            &TurnLocalCompactionConstraints::default(),
            &ActiveCompactionCut::default(),
            &previous_req,
            prev_wire,
            Some(prev_wire),
            anyhow!("context_length_exceeded"),
        ) else {
            panic!("mismatched previous_wire_input_tokens must fail preview verification");
        };
        assert_eq!(err_reason, "no smaller request could be verified to fit");
    }

    // Subcase B: No valid Stage 2 ladder step (output_ref > 512 tokens) falls back to
    // unpoisoned baseline constraints so Stage 3 recent_turns recovery still succeeds.
    {
        let rounds = vec![
            tool_round_with_output_ref(1, 40, 60),
            tool_round_with_output_ref(2, 2_250, 560),
        ];
        let frame = build_provider_prompt_frame(&prompt);
        let mut cut = ActiveCompactionCut::default();
        let TurnLocalProjectionOutcome::Projection(proj) =
            build_turn_local_projection_with_hysteresis(
                &frame,
                &rounds,
                &tools,
                TurnLocalProjectionOptions {
                    request_prompt_budget: cfg.prompt_budget_estimated_tokens,
                    compaction_trigger_budget: cfg.compaction_trigger_estimated_tokens,
                    keep_recent_budget: cfg.compaction_keep_recent_estimated_tokens,
                    tool_output_budget: default_tool_budget,
                    output_headroom_input_ceiling: None,
                    calibrated_positive_delta_tokens: 0,
                    active_tail_tool_output_trigger: Some(usize::MAX),
                    remote_window_effective_tokens: None,
                },
                None,
                Some(inference_time),
                &TurnLocalCompactionConstraints::default(),
                &mut cut,
                |est, _| est.original_tokens,
            )
        else {
            panic!("initial projection");
        };
        let previous_req = build_continuation_request(
            ContinuationScopeId::new("default"),
            Some(session_id.clone()),
            frame,
            proj.conversation,
            tools.clone(),
            None,
        );
        let prev_wire = WireCeilingPreviewProvider::estimate(&previous_req);

        // Allow history=0 + strict fold (without tool cap) to fit, while Stage 1 alone does not.
        let mut strict_no_tool = TurnLocalCompactionConstraints::default();
        strict_no_tool.min_compacted_rounds = 1;
        strict_no_tool.max_exact_tail_rounds = Some(1);
        let frame_s1 = build_provider_prompt_frame(&prompt);
        let mut cut_s1 = ActiveCompactionCut::default();
        let TurnLocalProjectionOutcome::Projection(proj_s1) =
            build_turn_local_projection_with_hysteresis(
                &frame_s1,
                &rounds,
                &tools,
                TurnLocalProjectionOptions {
                    request_prompt_budget: cfg.prompt_budget_estimated_tokens,
                    compaction_trigger_budget: cfg.compaction_trigger_estimated_tokens,
                    keep_recent_budget: cfg.compaction_keep_recent_estimated_tokens,
                    tool_output_budget: default_tool_budget,
                    output_headroom_input_ceiling: None,
                    calibrated_positive_delta_tokens: 0,
                    active_tail_tool_output_trigger: Some(usize::MAX),
                    remote_window_effective_tokens: None,
                },
                None,
                Some(inference_time),
                &strict_no_tool,
                &mut cut_s1,
                |est, _| est.original_tokens,
            )
        else {
            panic!("stage1 projection");
        };
        let s1_wire = WireCeilingPreviewProvider::estimate(&build_continuation_request(
            ContinuationScopeId::new("default"),
            Some(session_id.clone()),
            frame_s1,
            proj_s1.conversation,
            tools.clone(),
            None,
        ));
        preview_provider
            .ceiling
            .store(s1_wire - 400, Ordering::SeqCst);
        preview_provider
            .mismatch_previous_wire
            .store(false, Ordering::SeqCst);

        let (_reprojected, retry) = prepare_continuation_context_recovery_candidate(
            "default",
            preview_provider.as_ref(),
            &prompt,
            &rounds,
            &tools,
            None,
            &session_id,
            None,
            inference_time,
            &cfg,
            default_tool_budget,
            &TurnLocalCompactionConstraints::default(),
            &ActiveCompactionCut::default(),
            &previous_req,
            prev_wire,
            Some(prev_wire),
            anyhow!("context_length_exceeded"),
        )
        .expect("Stage 3 must recover when all Stage 2 steps fail structural projection");
        assert!(matches!(retry.path, ContextRetryPath::RecentTurns { .. }));
        assert!(retry
            .committed_constraints
            .round_tool_output_budgets
            .is_empty());
    }

    // Subcase C2: End-to-end run_agent_loop zero-retry guarantee when preview does not fit.
    {
        struct UnfitPreviewOverflowProvider {
            calls: AtomicUsize,
        }

        #[async_trait]
        impl AgentProvider for UnfitPreviewOverflowProvider {
            fn preview_context_retry(
                &self,
                previous: &ProviderTurnRequest,
                candidate: &ProviderTurnRequest,
            ) -> Option<ContextRetryPreview> {
                let prev = WireCeilingPreviewProvider::estimate(previous);
                let cand = WireCeilingPreviewProvider::estimate(candidate);
                Some(ContextRetryPreview {
                    previous_input_tokens: prev,
                    candidate_input_tokens: cand,
                    requested_output_tokens: 1_024,
                    effective_output_tokens: 1_024,
                    fits: false,
                    smaller: cand < prev,
                })
            }

            async fn complete_turn(
                &self,
                _request: ProviderTurnRequest,
            ) -> anyhow::Result<ProviderTurnResponse> {
                let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
                if call == 1 {
                    Ok(ProviderTurnResponse {
                        normalized_token_usage: None,
                        blocks: vec![ModelBlock::ToolUse {
                            id: "call_1".into(),
                            name: names::MEMORY_SEARCH.into(),
                            input: json!({ "query": "overflow test" }),
                            kind: ModelToolCallKind::Function,
                            provider_data: None,
                        }],
                        stop_reason: Some("tool_calls".into()),
                        input_tokens: 1_000,
                        output_tokens: 32,
                        cache_usage: None,
                        provider_message_id: None,
                        provider_request_id: None,
                        request_diagnostics: None,
                    })
                } else {
                    use holon_provider::provider::{
                        provider_transport_error_with_code, ProviderFailureClassification,
                        ProviderFailureKind, RetryDisposition,
                    };
                    let now = Utc::now();
                    let diagnostics = ProviderTransportDiagnostics {
                        stage: "response_status".into(),
                        streaming: Some(false),
                        response_stream_started: Some(false),
                        provider: Some("test".into()),
                        model_ref: Some("test/model".into()),
                        url: None,
                        status: Some(400),
                        stream_read_error: None,
                        stream_body_bytes_received: None,
                        stream_chunk_count: None,
                        sse_event_count: None,
                        reqwest: None,
                        context_budget: None,
                        http_trace: None,
                        quota_identity: None,
                        retry_after_not_before: None,
                        throttle: None,
                        source_chain: Vec::new(),
                    };
                    Err(provider_turn_error(
                        "context_length_exceeded",
                        ProviderAttemptTimeline {
                            attempts: vec![ProviderAttemptRecord {
                                provider: "test".into(),
                                model_ref: "test/model".into(),
                                attempt: 1,
                                max_attempts: 1,
                                started_at: Some(now),
                                completed_at: Some(now),
                                duration_ms: Some(1),
                                failure_kind: Some("context_length_exceeded".into()),
                                disposition: Some("fail_fast".into()),
                                outcome: ProviderAttemptOutcome::FailFastAborted,
                                advanced_to_fallback: false,
                                backoff_ms: None,
                                backoff_source: None,
                                token_usage: None,
                                cache_usage: None,
                                normalized_token_usage: None,
                                provider_message_id: None,
                                provider_request_id: None,
                                provider_http_trace_id: None,
                                transport_timeline: Some(ProviderTransportTimeline {
                                    request_started_at: now,
                                    response_headers_at: now,
                                    response_body_completed_at: Some(now),
                                    parse_completed_at: now,
                                    streaming: false,
                                }),
                                transport_diagnostics: Some(diagnostics.clone()),
                                transport: None,
                                served_service_tier: None,
                            }],
                            requested_model_ref: "test/model".into(),
                            active_model_ref: None,
                            winning_model_ref: None,
                            pending_fallback_model_ref: None,
                            pending_fallback_disposition: None,
                            aggregated_token_usage: None,
                        },
                        provider_transport_error_with_code(
                            ProviderFailureClassification {
                                kind: ProviderFailureKind::ContractError,
                                disposition: RetryDisposition::FailFast,
                            },
                            Some("context_length_exceeded"),
                            Some(400),
                            Some(diagnostics),
                            "context_length_exceeded",
                        ),
                    ))
                }
            }
        }

        let provider = Arc::new(UnfitPreviewOverflowProvider {
            calls: AtomicUsize::new(0),
        });
        let (_d2, _w2, loop_runtime, loop_prompt, _) =
            build_prompt_with_reducible_recent_turns(provider.clone()).await;
        let outcome = loop_runtime
            .run_agent_loop(
                "default",
                AuthorityClass::OperatorInstruction,
                loop_prompt,
                LoopControlOptions {
                    max_tool_rounds: None,
                },
            )
            .await
            .unwrap();

        assert_eq!(
            provider.calls.load(Ordering::SeqCst),
            2,
            "failed preview verification must dispatch zero retry requests on the overflowing round"
        );
        assert_eq!(outcome.terminal_kind, TurnTerminalKind::Aborted);
        let events = loop_runtime.storage().read_recent_events(100).unwrap();
        assert!(
            !events
                .iter()
                .any(|event| event.kind == "turn_context_length_recovery"),
            "unverified preview must not record or commit a context retry"
        );
        let exceeded = events
            .iter()
            .find(|event| event.kind == "turn_context_length_exceeded")
            .expect("must emit turn_context_length_exceeded");
        assert_eq!(exceeded.data["recovery_phase"], "not_retried");
        assert_eq!(
            exceeded.data["reason"],
            "no smaller request could be verified to fit"
        );
    }
}

#[tokio::test]
async fn output_recovery_counter_resets_after_normal_tool_execution_and_exhausts_when_consecutive()
{
    use super::LoopControlOptions;
    use crate::provider::{AgentProvider, ProviderTurnRequest, ProviderTurnResponse};
    use crate::runtime::tests::support::context_config;
    use crate::runtime::RuntimeHandle;
    use crate::types::{AuthorityClass, BriefKind, TurnTerminalKind};
    use async_trait::async_trait;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    struct ScriptedRecoveryProvider {
        responses: Mutex<std::collections::VecDeque<ProviderTurnResponse>>,
    }

    #[async_trait]
    impl AgentProvider for ScriptedRecoveryProvider {
        async fn complete_turn(
            &self,
            _request: ProviderTurnRequest,
        ) -> anyhow::Result<ProviderTurnResponse> {
            self.responses
                .lock()
                .await
                .pop_front()
                .ok_or_else(|| anyhow!("unexpected extra provider round"))
        }
    }

    let empty_length_round = || ProviderTurnResponse {
        normalized_token_usage: None,
        blocks: vec![ModelBlock::ReasoningText {
            text: "thinking without visible output".into(),
        }],
        stop_reason: Some("length".into()),
        input_tokens: 4_000,
        output_tokens: 8_192,
        cache_usage: None,
        provider_message_id: None,
        provider_request_id: None,
        request_diagnostics: None,
    };
    let normal_tool_round = |id: &str| ProviderTurnResponse {
        normalized_token_usage: None,
        blocks: vec![ModelBlock::ToolUse {
            id: id.into(),
            name: names::MEMORY_SEARCH.into(),
            input: json!({ "query": "inbox ledger" }),
            kind: ModelToolCallKind::Function,
            provider_data: None,
        }],
        stop_reason: Some("tool_calls".into()),
        input_tokens: 4_100,
        output_tokens: 64,
        cache_usage: None,
        provider_message_id: None,
        provider_request_id: None,
        request_diagnostics: None,
    };
    let truncated_mutation_round = || ProviderTurnResponse {
        normalized_token_usage: None,
        blocks: vec![ModelBlock::ToolUse {
            id: "call_trunc_patch".into(),
            name: names::APPLY_PATCH.into(),
            input: json!({ "patch": "*** Begin Patch\n" }),
            kind: ModelToolCallKind::Function,
            provider_data: None,
        }],
        stop_reason: Some("max_tokens".into()),
        input_tokens: 4_100,
        output_tokens: 8_192,
        cache_usage: None,
        provider_message_id: None,
        provider_request_id: None,
        request_diagnostics: None,
    };
    let visible_final_round = |text: &str| ProviderTurnResponse {
        normalized_token_usage: None,
        blocks: vec![ModelBlock::Text { text: text.into() }],
        stop_reason: Some("stop".into()),
        input_tokens: 4_200,
        output_tokens: 48,
        cache_usage: None,
        provider_message_id: None,
        provider_request_id: None,
        request_diagnostics: None,
    };

    // Case 1: empty x2 -> normal tool execution -> empty x2 -> visible text succeeds.
    {
        let dir = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let provider = Arc::new(ScriptedRecoveryProvider {
            responses: Mutex::new(std::collections::VecDeque::from(vec![
                empty_length_round(),
                empty_length_round(),
                normal_tool_round("call_ok_1"),
                empty_length_round(),
                empty_length_round(),
                visible_final_round("Delivered after tool progress reset"),
            ])),
        });
        let runtime = RuntimeHandle::new(
            "default",
            dir.path().to_path_buf(),
            ws.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            provider,
            "default".into(),
            context_config(),
        )
        .unwrap();

        let outcome = runtime
            .run_agent_loop(
                "default",
                AuthorityClass::OperatorInstruction,
                test_effective_prompt(),
                LoopControlOptions {
                    max_tool_rounds: None,
                },
            )
            .await
            .unwrap();

        assert_eq!(outcome.terminal_kind, TurnTerminalKind::Completed);
        assert_eq!(outcome.final_text, "Delivered after tool progress reset");
        let events = runtime.storage().read_recent_events(200).unwrap();
        let attempts: Vec<u64> = events
            .iter()
            .filter(|event| event.kind == "max_output_tokens_recovery")
            .filter_map(|event| event.data["attempt"].as_u64())
            .collect();
        assert_eq!(
            attempts,
            vec![1, 2, 1, 2],
            "normal tool execution must reset consecutive output recovery counter back to 0"
        );
        assert!(!events
            .iter()
            .any(|event| event.kind == "max_output_tokens_recovery_exhausted"));
    }

    // Case 2: empty x2 -> rejected truncated mutation tool call (not executed) -> empty exhausts.
    {
        let dir = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let provider = Arc::new(ScriptedRecoveryProvider {
            responses: Mutex::new(std::collections::VecDeque::from(vec![
                empty_length_round(),
                empty_length_round(),
                truncated_mutation_round(),
                empty_length_round(),
            ])),
        });
        let runtime = RuntimeHandle::new(
            "default",
            dir.path().to_path_buf(),
            ws.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            provider,
            "default".into(),
            context_config(),
        )
        .unwrap();

        let outcome = runtime
            .run_agent_loop(
                "default",
                AuthorityClass::OperatorInstruction,
                test_effective_prompt(),
                LoopControlOptions {
                    max_tool_rounds: None,
                },
            )
            .await
            .unwrap();

        assert_eq!(outcome.terminal_kind, TurnTerminalKind::Aborted);
        let events = runtime.storage().read_recent_events(200).unwrap();
        assert!(events
            .iter()
            .any(|event| event.kind == "truncated_mutation_tool_call_rejected"));
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "max_output_tokens_recovery_exhausted")
                .count(),
            1,
            "rejected truncated mutation tool call must not reset output recovery counter"
        );
    }

    // Case 3: empty x2 -> normal tool execution -> consecutive empty x3 still exhausts cleanly.
    {
        let dir = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let provider = Arc::new(ScriptedRecoveryProvider {
            responses: Mutex::new(std::collections::VecDeque::from(vec![
                empty_length_round(),
                empty_length_round(),
                normal_tool_round("call_ok_2"),
                empty_length_round(),
                empty_length_round(),
                empty_length_round(),
            ])),
        });
        let runtime = RuntimeHandle::new(
            "default",
            dir.path().to_path_buf(),
            ws.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            provider,
            "default".into(),
            context_config(),
        )
        .unwrap();

        let outcome = runtime
            .run_agent_loop(
                "default",
                AuthorityClass::OperatorInstruction,
                test_effective_prompt(),
                LoopControlOptions {
                    max_tool_rounds: None,
                },
            )
            .await
            .unwrap();

        assert_eq!(outcome.terminal_kind, TurnTerminalKind::Aborted);
        let briefs = runtime.storage().read_recent_briefs(10).unwrap();
        assert_eq!(briefs[0].kind, BriefKind::Failure);
        let events = runtime.storage().read_recent_events(200).unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "max_output_tokens_recovery")
                .count(),
            4
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "max_output_tokens_recovery_exhausted")
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn pre_send_compaction_isolates_temporary_tail_cap_preserves_reactive_cap_and_blocks_real_hard_overflow(
) {
    use super::{
        build_continuation_request, build_provider_prompt_frame,
        prepare_pre_send_continuation_compaction, LoopControlOptions, PreSendInputBudgetEvaluation,
    };
    use crate::model_catalog::ModelRuntimeOverride;
    use crate::provider::{
        AgentProvider, ContinuationScopeId, ProviderAttemptOutcome, ProviderAttemptRecord,
        ProviderAttemptTimeline, ProviderInputTokenCount, ProviderInputTokenCountOutcome,
        ProviderInputTokenCountSource, ProviderSessionId, ProviderTransportDiagnostics,
        ProviderTransportTimeline, ProviderTurnRequest, ProviderTurnResponse,
    };
    use crate::runtime::tests::support::context_config;
    use crate::runtime::RuntimeHandle;
    use crate::types::{AuthorityClass, TurnTerminalKind};
    use async_trait::async_trait;
    use chrono::Utc;
    use holon_context::turn_local_projection::{
        build_turn_local_projection_with_hysteresis, ActiveCompactionCut, ProjectionInputEstimate,
        TurnLocalProjectionOptions, TurnLocalProjectionOutcome,
    };
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use tokio::sync::Mutex;

    // 1. Calibration guard: uncalibrated +30% `unknown_tokenizer_text_margin` must NEVER
    //    be treated as a measured positive delta, whereas `LlamaCppTokenize` and same-epoch
    //    `previous_actual_input` report their exact positive delta once.
    {
        let uncal_eval = PreSendInputBudgetEvaluation::evaluate(
            Some(65_536),
            8_192,
            44_000,
            30_000,
            39_000,
            "unknown_tokenizer_text_margin",
            None,
            &ProviderInputTokenCountOutcome::fallback("provider_count_unsupported"),
        );
        assert!(!uncal_eval.has_measured_calibration());
        assert_eq!(uncal_eval.reliable_positive_delta_tokens(), 0);

        let same_epoch_eval = PreSendInputBudgetEvaluation::evaluate(
            Some(65_536),
            8_192,
            44_000,
            30_000,
            34_500,
            "previous_actual_input",
            None,
            &ProviderInputTokenCountOutcome::fallback("provider_count_unsupported"),
        );
        assert!(same_epoch_eval.has_measured_calibration());
        assert_eq!(same_epoch_eval.reliable_positive_delta_tokens(), 4_500);

        let counted_eval = PreSendInputBudgetEvaluation::evaluate(
            Some(65_536),
            8_192,
            44_000,
            30_000,
            39_000,
            "unknown_tokenizer_text_margin",
            None,
            &ProviderInputTokenCountOutcome::counted(ProviderInputTokenCount {
                input_tokens: 36_200,
                source: ProviderInputTokenCountSource::LlamaCppTokenize,
                template_applied: true,
            }),
        );
        assert!(counted_eval.has_measured_calibration());
        assert_eq!(counted_eval.reliable_positive_delta_tokens(), 6_200);

        let extreme_mock_eval = PreSendInputBudgetEvaluation::evaluate(
            Some(65_536),
            8_192,
            44_000,
            6_500,
            8_450,
            "unknown_tokenizer_text_margin",
            None,
            &ProviderInputTokenCountOutcome::counted(ProviderInputTokenCount {
                input_tokens: 60_855,
                source: ProviderInputTokenCountSource::LlamaCppTokenize,
                template_applied: true,
            }),
        );
        assert_eq!(extreme_mock_eval.reliable_positive_delta_tokens(), 6_500);
    }

    // 2. Direct pre-send Stage 2 (`strict_constraints` temporary `Some(1)`):
    //    - When `current_constraints.max_exact_tail_rounds == None`, committed constraints
    //      must keep `max_exact_tail_rounds == None` (no `Some(1)` leak!) while retaining
    //      `min_compacted_rounds` and tightened `round_tool_output_budgets`, so the next
    //      round grows its exact tail inside the same frozen epoch.
    //    - When `current_constraints.max_exact_tail_rounds == Some(2)` (existing reactive cap),
    //      committed constraints must preserve `Some(2)` (neither leaking `Some(1)` nor clearing `Some(2)`).
    {
        let (_dir, _ws, _rt, prompt, tools) = build_prompt_with_reducible_recent_turns(Arc::new(
            crate::runtime::tests::support::StubProvider::new("unused"),
        ))
        .await;
        let session_id = ProviderSessionId::from_runtime_identity("presend-cap", "default", 1);
        let inference_time = "Current time: 2026-12-25T06:00:00Z (UTC)";
        let effective_prompt_budget = 57_344usize;
        let effective_trigger_budget = 44_000usize;
        let keep_recent_budget = 16_720usize;
        let default_tool_budget = 2_500usize;

        let rounds = vec![
            tool_round_with_output_ref(1, 40, 120),
            tool_round_with_output_ref(2, 40, 120),
            tool_round_with_output_ref(3, 1_280, 560),
        ];
        let initial_frame = build_provider_prompt_frame(&prompt);
        let mut initial_cut = ActiveCompactionCut::default();
        let TurnLocalProjectionOutcome::Projection(initial_proj) =
            build_turn_local_projection_with_hysteresis(
                &initial_frame,
                &rounds,
                &tools,
                TurnLocalProjectionOptions {
                    request_prompt_budget: effective_prompt_budget,
                    compaction_trigger_budget: effective_trigger_budget,
                    keep_recent_budget,
                    tool_output_budget: default_tool_budget,
                    output_headroom_input_ceiling: Some(effective_prompt_budget),
                    calibrated_positive_delta_tokens: 0,
                    active_tail_tool_output_trigger: Some(usize::MAX),
                    remote_window_effective_tokens: None,
                },
                None,
                Some(inference_time),
                &TurnLocalCompactionConstraints::default(),
                &mut initial_cut,
                |est, _| est.original_tokens,
            )
        else {
            panic!("initial projection");
        };
        let initial_req = build_continuation_request(
            ContinuationScopeId::new("default"),
            Some(session_id.clone()),
            initial_frame,
            initial_proj.conversation,
            tools.clone(),
            None,
        );
        let initial_est = ProjectionInputEstimate::new(
            &initial_req.prompt_frame,
            &initial_req.conversation,
            &initial_req.tools,
        );
        // Trigger Stage 2 (512 tool cap needed to clear ceiling).
        let tokenized = ProviderInputTokenCountOutcome::counted(ProviderInputTokenCount {
            input_tokens: effective_prompt_budget + 1_200,
            source: ProviderInputTokenCountSource::LlamaCppTokenize,
            template_applied: true,
        });
        let eval = PreSendInputBudgetEvaluation::evaluate(
            Some(65_536),
            8_192,
            effective_trigger_budget,
            initial_est.original_tokens,
            initial_est.estimate(None).0,
            "unknown_tokenizer_text_margin",
            None,
            &tokenized,
        );

        let compacted_no_cap = prepare_pre_send_continuation_compaction(
            "default",
            &prompt,
            &rounds,
            &tools,
            None,
            &session_id,
            None,
            inference_time,
            effective_prompt_budget,
            effective_trigger_budget,
            keep_recent_budget,
            default_tool_budget,
            &TurnLocalCompactionConstraints::default(),
            &ActiveCompactionCut::default(),
            initial_est,
            &eval,
        )
        .expect("pre-send compaction must succeed");
        assert_eq!(
            compacted_no_cap.committed_constraints.max_exact_tail_rounds, None,
            "pre-send temporary Stage-2 tail cap must NOT leak Some(1) into committed constraints"
        );
        assert!(
            compacted_no_cap.committed_constraints.min_compacted_rounds >= 2,
            "committed min_compacted_rounds must preserve folded prefix"
        );

        // Appending Round 4 on the next round must keep the same epoch and grow exact tail to 2 rounds.
        let mut next_rounds = rounds.clone();
        next_rounds.push(tool_round_with_output_ref(4, 30, 20));
        let next_frame = build_provider_prompt_frame(&compacted_no_cap.effective_prompt);
        let mut next_cut = compacted_no_cap.candidate_cut.clone();
        let prev_epoch = next_cut.epoch;
        let prev_recap = next_cut.frozen_recap.clone();
        let TurnLocalProjectionOutcome::Projection(next_proj) =
            build_turn_local_projection_with_hysteresis(
                &next_frame,
                &next_rounds,
                &tools,
                TurnLocalProjectionOptions {
                    request_prompt_budget: effective_prompt_budget,
                    compaction_trigger_budget: effective_trigger_budget,
                    keep_recent_budget,
                    tool_output_budget: default_tool_budget,
                    output_headroom_input_ceiling: Some(effective_prompt_budget),
                    calibrated_positive_delta_tokens: 0,
                    active_tail_tool_output_trigger: Some(usize::MAX),
                    remote_window_effective_tokens: None,
                },
                None,
                Some(inference_time),
                &compacted_no_cap.committed_constraints,
                &mut next_cut,
                |est, _| est.original_tokens,
            )
        else {
            panic!("next round projection must succeed");
        };
        assert!(
            !next_proj.cut_advanced && next_cut.epoch == prev_epoch,
            "next round must not re-trigger recovery_constraint_tail_cap"
        );
        assert_eq!(next_cut.frozen_recap, prev_recap);
        assert_eq!(
            next_rounds.len() - next_cut.cut_round,
            2,
            "exact tail must grow to 2 rounds after pre-send compaction"
        );

        // With an already-active reactive cap `Some(2)`, pre-send Stage 2 must preserve `Some(2)`.
        let reactive_constraints = TurnLocalCompactionConstraints {
            min_compacted_rounds: 1,
            max_exact_tail_rounds: Some(2),
            ..Default::default()
        };
        let compacted_with_reactive = prepare_pre_send_continuation_compaction(
            "default",
            &prompt,
            &rounds,
            &tools,
            None,
            &session_id,
            None,
            inference_time,
            effective_prompt_budget,
            effective_trigger_budget,
            keep_recent_budget,
            default_tool_budget,
            &reactive_constraints,
            &ActiveCompactionCut::default(),
            initial_est,
            &eval,
        )
        .expect("pre-send compaction under reactive cap must succeed");
        assert_eq!(
            compacted_with_reactive
                .committed_constraints
                .max_exact_tail_rounds,
            Some(2),
            "pre-send compaction must neither overwrite reactive Some(2) with Some(1) nor clear it"
        );
    }

    // 3. End-to-end 65,536-window / 8,192-output `run_agent_loop`:
    //    - Genuine hard-ceiling overflow (counted input > 57,344 even after maximum compaction)
    //      must be blocked before dispatch (`blocked_insufficient_output_headroom`, zero over-limit sends).
    //    - Reactive HTTP 400 `context_length_exceeded` recovery still retains its turn-scoped
    //      `max_exact_tail_rounds` cap across subsequent tool rounds per RFC §8 / §17.1.
    {
        struct HardOverflowCountProvider {
            dispatched_calls: AtomicUsize,
        }

        #[async_trait]
        impl AgentProvider for HardOverflowCountProvider {
            async fn count_request_input_tokens(
                &self,
                request: &ProviderTurnRequest,
            ) -> ProviderInputTokenCountOutcome {
                // Round 1 (no tool results yet) fits; Round 2 continuation genuinely exceeds 57,344
                // even after compaction (simulating an unshrinkable 60,500-token tokenized input).
                let has_tool_results = request.conversation.iter().any(|m| {
                    matches!(
                        m,
                        holon_provider::provider::ConversationMessage::UserToolResults(_)
                    )
                });
                let tokens = if has_tool_results { 60_500 } else { 12_000 };
                ProviderInputTokenCountOutcome::counted(ProviderInputTokenCount {
                    input_tokens: tokens,
                    source: ProviderInputTokenCountSource::LlamaCppTokenize,
                    template_applied: true,
                })
            }

            async fn complete_turn(
                &self,
                _request: ProviderTurnRequest,
            ) -> anyhow::Result<ProviderTurnResponse> {
                let call = self.dispatched_calls.fetch_add(1, Ordering::SeqCst) + 1;
                assert_eq!(
                    call, 1,
                    "genuinely over-ceiling continuation must never be dispatched to complete_turn"
                );
                Ok(ProviderTurnResponse {
                    normalized_token_usage: None,
                    blocks: vec![ModelBlock::ToolUse {
                        id: "call_1".into(),
                        name: names::MEMORY_SEARCH.into(),
                        input: json!({ "query": "hard overflow guard" }),
                        kind: ModelToolCallKind::Function,
                        provider_data: None,
                    }],
                    stop_reason: Some("tool_calls".into()),
                    input_tokens: 12_000,
                    output_tokens: 48,
                    cache_usage: None,
                    provider_message_id: None,
                    provider_request_id: None,
                    request_diagnostics: None,
                })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let provider = Arc::new(HardOverflowCountProvider {
            dispatched_calls: AtomicUsize::new(0),
        });
        let runtime = RuntimeHandle::new(
            "default",
            dir.path().to_path_buf(),
            ws.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            provider.clone(),
            "default".into(),
            context_config(),
        )
        .unwrap();
        {
            let mut snap = (*runtime.inner.config_snapshot.load_full()).clone();
            let default_route = snap.model_catalog.default_model.clone();
            snap.model_catalog.configured_runtime_max_output_tokens = 8_192;
            snap.model_catalog.model_overrides.insert(
                default_route.model_ref(),
                ModelRuntimeOverride {
                    context_window_tokens: Some(65_536),
                    ..Default::default()
                },
            );
            runtime.inner.config_snapshot.store(Arc::new(snap));
        }

        let outcome = runtime
            .run_agent_loop(
                "default",
                AuthorityClass::OperatorInstruction,
                test_effective_prompt(),
                LoopControlOptions {
                    max_tool_rounds: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(
            provider.dispatched_calls.load(Ordering::SeqCst),
            1,
            "over-limit Round 2 request must be blocked pre-send without dispatching"
        );
        assert_eq!(outcome.terminal_kind, TurnTerminalKind::BaselineOverBudget);
        let events = runtime.storage().read_recent_events(100).unwrap();
        assert!(
            events
                .iter()
                .any(|event| event.kind == "turn_local_pre_send_budget_blocked"
                    && event.data["request_input_budget"]["pre_send_decision"]
                        == "blocked_insufficient_output_headroom"),
            "must record blocked_insufficient_output_headroom audit diagnostics"
        );
    }

    // 4. End-to-end reactive HTTP 400 recovery retains `max_exact_tail_rounds` across
    //    later tool rounds in the same turn (RFC §8 / §17.1 unchanged).
    {
        struct ReactiveCapRetentionProvider {
            calls: AtomicUsize,
            requests: Mutex<Vec<ProviderTurnRequest>>,
        }

        #[async_trait]
        impl AgentProvider for ReactiveCapRetentionProvider {
            fn preview_context_retry(
                &self,
                previous: &ProviderTurnRequest,
                candidate: &ProviderTurnRequest,
            ) -> Option<holon_provider::provider::ContextRetryPreview> {
                let estimate = |req: &ProviderTurnRequest| {
                    ProjectionInputEstimate::new(&req.prompt_frame, &req.conversation, &req.tools)
                        .original_tokens
                };
                let prev = estimate(previous);
                let cand = estimate(candidate);
                Some(holon_provider::provider::ContextRetryPreview {
                    previous_input_tokens: prev,
                    candidate_input_tokens: cand,
                    requested_output_tokens: 1_024,
                    effective_output_tokens: 1_024,
                    fits: cand < prev,
                    smaller: cand < prev,
                })
            }

            async fn complete_turn(
                &self,
                request: ProviderTurnRequest,
            ) -> anyhow::Result<ProviderTurnResponse> {
                self.requests.lock().await.push(request);
                let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
                match call {
                    1 | 2 => Ok(ProviderTurnResponse {
                        normalized_token_usage: None,
                        blocks: vec![
                            ModelBlock::Text {
                                text: format!("round-{call}-payload-{}", "segment ".repeat(350)),
                            },
                            ModelBlock::ToolUse {
                                id: format!("call_{call}"),
                                name: names::MEMORY_SEARCH.into(),
                                input: json!({ "query": format!("step {call}") }),
                                kind: ModelToolCallKind::Function,
                                provider_data: None,
                            },
                        ],
                        stop_reason: Some("tool_calls".into()),
                        input_tokens: 2_000,
                        output_tokens: 64,
                        cache_usage: None,
                        provider_message_id: None,
                        provider_request_id: None,
                        request_diagnostics: None,
                    }),
                    3 => {
                        // Round 3 initial dispatch hits pre-stream HTTP 400 context_length_exceeded!
                        use holon_provider::provider::{
                            provider_transport_error_with_code, ProviderFailureClassification,
                            ProviderFailureKind, RetryDisposition,
                        };
                        let now = Utc::now();
                        let diagnostics = ProviderTransportDiagnostics {
                            stage: "response_status".into(),
                            streaming: Some(false),
                            response_stream_started: Some(false),
                            provider: Some("test".into()),
                            model_ref: Some("test/model".into()),
                            url: None,
                            status: Some(400),
                            stream_read_error: None,
                            stream_body_bytes_received: None,
                            stream_chunk_count: None,
                            sse_event_count: None,
                            reqwest: None,
                            context_budget: None,
                            http_trace: None,
                            quota_identity: None,
                            retry_after_not_before: None,
                            throttle: None,
                            source_chain: Vec::new(),
                        };
                        Err(provider_turn_error(
                            "context_length_exceeded",
                            ProviderAttemptTimeline {
                                attempts: vec![ProviderAttemptRecord {
                                    provider: "test".into(),
                                    model_ref: "test/model".into(),
                                    attempt: 1,
                                    max_attempts: 1,
                                    started_at: Some(now),
                                    completed_at: Some(now),
                                    duration_ms: Some(1),
                                    failure_kind: Some("context_length_exceeded".into()),
                                    disposition: Some("fail_fast".into()),
                                    outcome: ProviderAttemptOutcome::FailFastAborted,
                                    advanced_to_fallback: false,
                                    backoff_ms: None,
                                    backoff_source: None,
                                    token_usage: None,
                                    cache_usage: None,
                                    normalized_token_usage: None,
                                    provider_message_id: None,
                                    provider_request_id: None,
                                    provider_http_trace_id: None,
                                    transport_timeline: Some(ProviderTransportTimeline {
                                        request_started_at: now,
                                        response_headers_at: now,
                                        response_body_completed_at: Some(now),
                                        parse_completed_at: now,
                                        streaming: false,
                                    }),
                                    transport_diagnostics: Some(diagnostics.clone()),
                                    transport: None,
                                    served_service_tier: None,
                                }],
                                requested_model_ref: "test/model".into(),
                                active_model_ref: None,
                                winning_model_ref: None,
                                pending_fallback_model_ref: None,
                                pending_fallback_disposition: None,
                                aggregated_token_usage: None,
                            },
                            provider_transport_error_with_code(
                                ProviderFailureClassification {
                                    kind: ProviderFailureKind::ContractError,
                                    disposition: RetryDisposition::FailFast,
                                },
                                Some("context_length_exceeded"),
                                Some(400),
                                Some(diagnostics),
                                "context_length_exceeded",
                            ),
                        ))
                    }
                    4 => Ok(ProviderTurnResponse {
                        // Round 3 reactive retry succeeds and runs another tool call!
                        normalized_token_usage: None,
                        blocks: vec![
                            ModelBlock::Text {
                                text: "round-3-recovered-payload".into(),
                            },
                            ModelBlock::ToolUse {
                                id: "call_3".into(),
                                name: names::MEMORY_SEARCH.into(),
                                input: json!({ "query": "step 3" }),
                                kind: ModelToolCallKind::Function,
                                provider_data: None,
                            },
                        ],
                        stop_reason: Some("tool_calls".into()),
                        input_tokens: 1_500,
                        output_tokens: 64,
                        cache_usage: None,
                        provider_message_id: None,
                        provider_request_id: None,
                        request_diagnostics: None,
                    }),
                    5 => Ok(ProviderTurnResponse {
                        normalized_token_usage: None,
                        blocks: vec![ModelBlock::Text {
                            text: "Completed after reactive recovery.".into(),
                        }],
                        stop_reason: Some("stop".into()),
                        input_tokens: 1_600,
                        output_tokens: 32,
                        cache_usage: None,
                        provider_message_id: None,
                        provider_request_id: None,
                        request_diagnostics: None,
                    }),
                    other => panic!("unexpected call {other}"),
                }
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let provider = Arc::new(ReactiveCapRetentionProvider {
            calls: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
        });
        let runtime = RuntimeHandle::new(
            "default",
            dir.path().to_path_buf(),
            ws.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            provider.clone(),
            "default".into(),
            context_config(),
        )
        .unwrap();

        let outcome = runtime
            .run_agent_loop(
                "default",
                AuthorityClass::OperatorInstruction,
                test_effective_prompt(),
                LoopControlOptions {
                    max_tool_rounds: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(outcome.terminal_kind, TurnTerminalKind::Completed);
        let events = runtime.storage().read_recent_events(200).unwrap();
        assert!(
            events.iter().any(|event| {
                event.kind == "turn_local_compaction_applied"
                    && event.data["round"] == 4
                    && event.data["trigger_reason"] == "recovery_constraint_tail_cap"
                    && event.data["exact_tail_rounds"] == 1
            }),
            "reactive HTTP 400 recovery must retain max_exact_tail_rounds=1 onto Round 4"
        );
    }
}

#[tokio::test]
async fn pre_send_soft_trigger_stops_after_stage1_preserving_saturated_epoch_and_hard_bounds() {
    use super::super::input_budget::PreSendInputBudgetEvaluation;
    use super::{
        build_continuation_request, build_provider_prompt_frame,
        prepare_pre_send_continuation_compaction, LoopControlOptions,
    };
    use crate::model_catalog::ModelRuntimeOverride;
    use crate::provider::{
        AgentProvider, ContinuationScopeId, ModelBlock, ModelToolCallKind, ProviderInputTokenCount,
        ProviderInputTokenCountOutcome, ProviderInputTokenCountSource, ProviderSessionId,
        ProviderTurnRequest, ProviderTurnResponse,
    };
    use crate::runtime::RuntimeHandle;
    use crate::tool::names;
    use crate::types::{AuthorityClass, TurnTerminalKind};
    use async_trait::async_trait;
    use holon_context::turn_local_projection::{
        build_turn_local_projection_with_hysteresis, ActiveCompactionCut, ProjectionInputEstimate,
        TurnLocalProjectionOptions, TurnLocalProjectionOutcome,
    };
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use tokio::sync::Mutex;

    let session_id = ProviderSessionId::from_runtime_identity("presend-5959", "default", 1);
    let inference_time = "Current time: 2026-12-26T16:00:00Z (UTC)";
    let effective_prompt_budget = 57_344usize;
    let effective_trigger_budget = 44_000usize;
    let keep_recent_budget = 16_720usize;
    let default_tool_budget = 2_500usize;

    // Build a high-baseline (41,250 estimated baseline tokens) prompt saturating the 44k soft line
    // (`43,744 - 41,250 = 2,494 <= 13,344 / 3 = 4,448`) while leaving ~15.8k headroom below 57,088.
    let mut high_baseline_prompt = test_effective_prompt();
    high_baseline_prompt.rendered.rendered_system_prompt =
        "high-baseline-system-segment ".repeat(5_500);
    let tools = Vec::new();

    // 1a & 1c: High-baseline saturated soft line with 2 completed rounds:
    //   - When `/tokenize` reports 47,099 (> 44,000 soft trigger, <= 57,088 hard safety bound,
    //     `!output_headroom_insufficient`), Stage 1 suppresses the saturated soft line and
    //     `prepare_pre_send_continuation_compaction` MUST return `None` (never escalating to Stage 2).
    //   - When `/tokenize` reports 57,200 (still <= 57,344 so `!output_headroom_insufficient`,
    //     but > 57,088 projection hard safety bound so `!fits_hard_bounds`), Stage 1 itself MUST
    //     catch the hard-bound breach and fold older rounds cleanly.
    {
        let rounds = vec![
            tool_round_with_output_ref(1, 40, 320),
            tool_round_with_output_ref(2, 40, 320),
        ];
        let frame = build_provider_prompt_frame(&high_baseline_prompt);
        let mut initial_cut = ActiveCompactionCut::default();
        let TurnLocalProjectionOutcome::Projection(initial_proj) =
            build_turn_local_projection_with_hysteresis(
                &frame,
                &rounds,
                &tools,
                TurnLocalProjectionOptions {
                    request_prompt_budget: effective_prompt_budget,
                    compaction_trigger_budget: effective_trigger_budget,
                    keep_recent_budget,
                    tool_output_budget: default_tool_budget,
                    output_headroom_input_ceiling: Some(effective_prompt_budget),
                    calibrated_positive_delta_tokens: 0,
                    active_tail_tool_output_trigger: None,
                    remote_window_effective_tokens: None,
                },
                None,
                Some(inference_time),
                &TurnLocalCompactionConstraints::default(),
                &mut initial_cut,
                |est, _| est.original_tokens,
            )
        else {
            panic!("high-baseline initial projection must succeed");
        };
        assert!(
            initial_proj.compaction.is_none() && initial_cut.cut_round == 0,
            "initial projection must suppress saturated soft line while hard bounds hold"
        );
        let initial_req = build_continuation_request(
            ContinuationScopeId::new("default"),
            Some(session_id.clone()),
            frame,
            initial_proj.conversation,
            tools.clone(),
            None,
        );
        let initial_est = ProjectionInputEstimate::new(
            &initial_req.prompt_frame,
            &initial_req.conversation,
            &initial_req.tools,
        );

        // Safe count (47,099): exceeds 44k soft trigger, fits hard safety bound -> None!
        let safe_count = ProviderInputTokenCountOutcome::counted(ProviderInputTokenCount {
            input_tokens: 47_099,
            source: ProviderInputTokenCountSource::LlamaCppTokenize,
            template_applied: true,
        });
        let safe_eval = PreSendInputBudgetEvaluation::evaluate(
            Some(65_536),
            8_192,
            effective_trigger_budget,
            initial_est.original_tokens,
            initial_est.estimate(None).0,
            "unknown_tokenizer_text_margin",
            None,
            &safe_count,
        );
        assert!(safe_eval.exceeds_compaction_trigger);
        assert!(!safe_eval.output_headroom_insufficient);
        let none_outcome = prepare_pre_send_continuation_compaction(
            "default",
            &high_baseline_prompt,
            &rounds,
            &tools,
            None,
            &session_id,
            None,
            inference_time,
            effective_prompt_budget,
            effective_trigger_budget,
            keep_recent_budget,
            default_tool_budget,
            &TurnLocalCompactionConstraints::default(),
            &ActiveCompactionCut::default(),
            initial_est,
            &safe_eval,
        );
        assert!(
            none_outcome.is_none(),
            "saturated soft-trigger check within hard bounds must not fall through to Stage 2 tail=1"
        );

        // Near-ceiling count (57,200 <= 57,344): `!output_headroom_insufficient`, yet exceeds
        // projection's 256-token safety margin (57,088) -> Stage 1 MUST fold older rounds!
        let margin_breach_count =
            ProviderInputTokenCountOutcome::counted(ProviderInputTokenCount {
                input_tokens: 57_200,
                source: ProviderInputTokenCountSource::LlamaCppTokenize,
                template_applied: true,
            });
        let margin_breach_eval = PreSendInputBudgetEvaluation::evaluate(
            Some(65_536),
            8_192,
            effective_trigger_budget,
            initial_est.original_tokens,
            initial_est.estimate(None).0,
            "unknown_tokenizer_text_margin",
            None,
            &margin_breach_count,
        );
        assert!(!margin_breach_eval.output_headroom_insufficient);
        let stage1_hard_fold = prepare_pre_send_continuation_compaction(
            "default",
            &high_baseline_prompt,
            &rounds,
            &tools,
            None,
            &session_id,
            None,
            inference_time,
            effective_prompt_budget,
            effective_trigger_budget,
            keep_recent_budget,
            default_tool_budget,
            &TurnLocalCompactionConstraints::default(),
            &ActiveCompactionCut::default(),
            initial_est,
            &margin_breach_eval,
        )
        .expect("Stage 1 must still compact when /tokenize breaches projection hard safety margin");
        let stats = stage1_hard_fold
            .projection_compaction
            .as_ref()
            .expect("Stage 1 must emit compaction stats");
        assert_eq!(stats.trigger_reason, "estimated_tokens_exceeded_trigger");
        assert!(stage1_hard_fold.cut_advanced);
    }

    // 1b: Ordinary (non-saturated) soft trigger (~12k baseline, initial < 44k, /tokenize = 47,500):
    //     Stage 1 must still compact via normal hysteresis (`estimated_tokens_exceeded_trigger`).
    {
        let mut normal_prompt = test_effective_prompt();
        normal_prompt.rendered.rendered_system_prompt =
            "normal-baseline-system-segment ".repeat(1_500);
        let rounds = vec![
            tool_round_with_output_ref(1, 40, 350),
            tool_round_with_output_ref(2, 40, 350),
            tool_round_with_output_ref(3, 40, 350),
        ];
        let frame = build_provider_prompt_frame(&normal_prompt);
        let mut initial_cut = ActiveCompactionCut::default();
        let TurnLocalProjectionOutcome::Projection(initial_proj) =
            build_turn_local_projection_with_hysteresis(
                &frame,
                &rounds,
                &tools,
                TurnLocalProjectionOptions {
                    request_prompt_budget: effective_prompt_budget,
                    compaction_trigger_budget: effective_trigger_budget,
                    keep_recent_budget,
                    tool_output_budget: default_tool_budget,
                    output_headroom_input_ceiling: Some(effective_prompt_budget),
                    calibrated_positive_delta_tokens: 0,
                    active_tail_tool_output_trigger: None,
                    remote_window_effective_tokens: None,
                },
                None,
                Some(inference_time),
                &TurnLocalCompactionConstraints::default(),
                &mut initial_cut,
                |est, _| est.original_tokens,
            )
        else {
            panic!("normal baseline initial projection must succeed");
        };
        assert!(initial_proj.compaction.is_none());
        let initial_req = build_continuation_request(
            ContinuationScopeId::new("default"),
            Some(session_id.clone()),
            frame,
            initial_proj.conversation,
            tools.clone(),
            None,
        );
        let initial_est = ProjectionInputEstimate::new(
            &initial_req.prompt_frame,
            &initial_req.conversation,
            &initial_req.tools,
        );
        let soft_count = ProviderInputTokenCountOutcome::counted(ProviderInputTokenCount {
            input_tokens: 47_500,
            source: ProviderInputTokenCountSource::LlamaCppTokenize,
            template_applied: true,
        });
        let soft_eval = PreSendInputBudgetEvaluation::evaluate(
            Some(65_536),
            8_192,
            effective_trigger_budget,
            initial_est.original_tokens,
            initial_est.estimate(None).0,
            "unknown_tokenizer_text_margin",
            None,
            &soft_count,
        );
        assert!(soft_eval.exceeds_compaction_trigger && !soft_eval.output_headroom_insufficient);
        let soft_compacted = prepare_pre_send_continuation_compaction(
            "default",
            &normal_prompt,
            &rounds,
            &tools,
            None,
            &session_id,
            None,
            inference_time,
            effective_prompt_budget,
            effective_trigger_budget,
            keep_recent_budget,
            default_tool_budget,
            &TurnLocalCompactionConstraints::default(),
            &ActiveCompactionCut::default(),
            initial_est,
            &soft_eval,
        )
        .expect("ordinary non-saturated soft trigger must still compact in Stage 1");
        assert_eq!(
            soft_compacted
                .projection_compaction
                .as_ref()
                .unwrap()
                .trigger_reason,
            "estimated_tokens_exceeded_trigger"
        );
    }

    // 1d: Active-tail tool-output watermark (`tool_output_budget_exceeded`) on high-baseline
    //     saturated soft line still triggers normally when active-tail tool outputs exceed
    //     `default_active_tail_tool_output_trigger(43_744, 500) = 8_000` while total tokens
    //     (~49,800) stay well below the `57,088` hard bound (`!prompt_triggered`).
    {
        let tool_heavy_rounds = (1..=30)
            .map(|r| tool_round_with_output_ref(r, 40, 80))
            .collect::<Vec<_>>();
        let frame = build_provider_prompt_frame(&high_baseline_prompt);
        let mut cut = ActiveCompactionCut::default();
        let TurnLocalProjectionOutcome::Projection(proj) =
            build_turn_local_projection_with_hysteresis(
                &frame,
                &tool_heavy_rounds,
                &tools,
                TurnLocalProjectionOptions {
                    request_prompt_budget: effective_prompt_budget,
                    compaction_trigger_budget: effective_trigger_budget,
                    keep_recent_budget,
                    tool_output_budget: 700,
                    output_headroom_input_ceiling: Some(effective_prompt_budget),
                    calibrated_positive_delta_tokens: 0,
                    active_tail_tool_output_trigger: None,
                    remote_window_effective_tokens: None,
                },
                None,
                Some(inference_time),
                &TurnLocalCompactionConstraints::default(),
                &mut cut,
                |est, _| est.original_tokens,
            )
        else {
            panic!("tool-heavy projection must succeed");
        };
        let stats = proj
            .compaction
            .expect("active-tail tool watermark must still trigger");
        assert_eq!(stats.trigger_reason, "tool_output_budget_exceeded");
        assert!(proj.cut_advanced && cut.cut_round > 0);
    }

    // 2: End-to-end 6-round `run_agent_loop` trajectory on 65,536-window / 8,192-output:
    //    - R1..R4: counted tokens 43,531 -> 45,100 -> 47,099 -> 49,100 (> 44k soft line, within
    //      hard safety bound): zero compactions (`epoch = 0`), exact tail grows (0 -> 1 -> 2 -> 3
    //      completed tool rounds), `count_request_input_tokens` called ONCE per round (no re-count),
    //      and `previous_actual_input` calibration is active on R2..R4.
    //    - R5: counted tokens reach 56,100 (within 57,344 raw ceiling, breaching 55,296 hard safety
    //      bound) on the uncompacted candidate, then 45,600 after Stage-1 compaction: compacts ONCE
    //      (`epoch = 1`, `trigger_reason = "estimated_tokens_exceeded_trigger"`, 2 count calls).
    //    - R6 (in `epoch = 1`): `frozen_recap` and `epoch = 1` stay byte-frozen, exact tail grows
    //      by +1 round inside `epoch = 1`, `previous_actual_input` calibration is active for `epoch = 1`,
    //      and `count_request_input_tokens` is called ONCE.
    {
        struct Trajectory5959Provider {
            dispatched: AtomicUsize,
            count_calls_per_round: Mutex<Vec<usize>>,
            requests: Mutex<Vec<ProviderTurnRequest>>,
        }

        impl Trajectory5959Provider {
            fn tool_result_rounds(req: &ProviderTurnRequest) -> usize {
                req.conversation
                    .iter()
                    .filter(|m| {
                        matches!(
                            m,
                            holon_provider::provider::ConversationMessage::UserToolResults(_)
                        )
                    })
                    .count()
            }

            fn recap_text(req: &ProviderTurnRequest) -> Option<String> {
                req.conversation.iter().find_map(|m| match m {
                    holon_provider::provider::ConversationMessage::UserText(text)
                        if text.contains("Turn-local recap for older completed rounds") =>
                    {
                        Some(text.clone())
                    }
                    _ => None,
                })
            }

            fn counted_tokens_for(req: &ProviderTurnRequest) -> usize {
                let tail_rounds = Self::tool_result_rounds(req);
                let has_recap = Self::recap_text(req).is_some();
                match (has_recap, tail_rounds) {
                    (false, 0) => 43_531, // R1
                    (false, 1) => 45_100, // R2
                    (false, 2) => 47_099, // R3
                    (false, 3) => 49_100, // R4
                    (false, 4) => 57_200, // R5 initial (<= 57,344, breaches 57,088 hard safety bound)
                    (true, 1) => 45_400,  // R5 post-Stage-1 compacted
                    (true, 2) => 47_300,  // R6 (tail grows to 2 inside frozen epoch=1)
                    (true, 3) => 49_200,  // in case Stage 1 retained 2 tail rounds on R5 -> 3 on R6
                    (has_r, n) => 45_000 + usize::from(has_r) * 400 + n * 1_800,
                }
            }
        }

        #[async_trait]
        impl AgentProvider for Trajectory5959Provider {
            async fn count_request_input_tokens(
                &self,
                request: &ProviderTurnRequest,
            ) -> ProviderInputTokenCountOutcome {
                let round_idx = self.dispatched.load(Ordering::SeqCst);
                let mut counts = self.count_calls_per_round.lock().await;
                if counts.len() <= round_idx {
                    counts.resize(round_idx + 1, 0);
                }
                counts[round_idx] += 1;
                ProviderInputTokenCountOutcome::counted(ProviderInputTokenCount {
                    input_tokens: Self::counted_tokens_for(request),
                    source: ProviderInputTokenCountSource::LlamaCppTokenize,
                    template_applied: true,
                })
            }

            async fn complete_turn(
                &self,
                request: ProviderTurnRequest,
            ) -> anyhow::Result<ProviderTurnResponse> {
                let actual = Self::counted_tokens_for(&request);
                self.requests.lock().await.push(request);
                let call = self.dispatched.fetch_add(1, Ordering::SeqCst) + 1;
                if call < 6 {
                    Ok(ProviderTurnResponse {
                        normalized_token_usage: Some(
                            holon_provider::provider::AttemptTokenUsage::from_inclusive_input(
                                actual as u64,
                                0,
                                0,
                                96,
                                None,
                            ),
                        ),
                        blocks: vec![
                            ModelBlock::Text {
                                text: format!("step {call} progress {}", "detail ".repeat(450)),
                            },
                            ModelBlock::ToolUse {
                                id: format!("call_{call}"),
                                name: names::MEMORY_SEARCH.into(),
                                input: serde_json::json!({ "query": format!("triage step {call}") }),
                                kind: ModelToolCallKind::Function,
                                provider_data: None,
                            },
                        ],
                        stop_reason: Some("tool_calls".into()),
                        input_tokens: actual as u64,
                        output_tokens: 96,
                        cache_usage: None,
                        provider_message_id: None,
                        provider_request_id: None,
                        request_diagnostics: None,
                    })
                } else {
                    Ok(ProviderTurnResponse {
                        normalized_token_usage: Some(
                            holon_provider::provider::AttemptTokenUsage::from_inclusive_input(
                                actual as u64,
                                0,
                                0,
                                48,
                                None,
                            ),
                        ),
                        blocks: vec![ModelBlock::Text {
                            text: "Triage completed cleanly.".into(),
                        }],
                        stop_reason: Some("stop".into()),
                        input_tokens: actual as u64,
                        output_tokens: 48,
                        cache_usage: None,
                        provider_message_id: None,
                        provider_request_id: None,
                        request_diagnostics: None,
                    })
                }
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let provider = Arc::new(Trajectory5959Provider {
            dispatched: AtomicUsize::new(0),
            count_calls_per_round: Mutex::new(Vec::new()),
            requests: Mutex::new(Vec::new()),
        });
        let runtime = RuntimeHandle::new(
            "default",
            dir.path().to_path_buf(),
            ws.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            provider.clone(),
            "default".into(),
            crate::context::ContextConfig {
                prompt_budget_estimated_tokens: 62_000,
                compaction_trigger_estimated_tokens: 44_000,
                compaction_keep_recent_estimated_tokens: 16_720,
                ..crate::context::ContextConfig::default()
            },
        )
        .unwrap();
        {
            let mut snap = (*runtime.inner.config_snapshot.load_full()).clone();
            let default_route = snap.model_catalog.default_model.clone();
            snap.model_catalog.configured_runtime_max_output_tokens = 8_192;
            snap.model_catalog.model_overrides.insert(
                default_route.model_ref(),
                ModelRuntimeOverride {
                    context_window_tokens: Some(65_536),
                    ..Default::default()
                },
            );
            runtime.inner.config_snapshot.store(Arc::new(snap));
        }

        let (_, runtime_tools, _, _, _) = runtime.provider_tool_selection().await.unwrap();
        let tool_overhead =
            holon_context::turn_local_projection::estimate_tool_specs_tokens(&runtime_tools);
        let target_baseline_tokens = 44_000usize.saturating_sub(tool_overhead + 256 + 2_000);
        let mut loop_prompt = test_effective_prompt();
        loop_prompt.rendered.rendered_system_prompt =
            "high-baseline-loop-segment ".repeat(target_baseline_tokens / 7);

        let outcome = runtime
            .run_agent_loop(
                "default",
                AuthorityClass::OperatorInstruction,
                loop_prompt,
                LoopControlOptions {
                    max_tool_rounds: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(outcome.terminal_kind, TurnTerminalKind::Completed);

        let counts = provider.count_calls_per_round.lock().await.clone();
        assert_eq!(
            counts,
            vec![1, 1, 1, 1, 2, 1],
            "unchanged Stage-1 candidates on R1..R4 and R6 must NOT re-count; only R5 compaction re-counts once"
        );

        let reqs = provider.requests.lock().await.clone();
        assert_eq!(reqs.len(), 6);
        // R1..R4: zero recap, growing exact tail 0 -> 1 -> 2 -> 3!
        for r_idx in 0..4 {
            assert!(
                Trajectory5959Provider::recap_text(&reqs[r_idx]).is_none(),
                "R{} must remain in uncompacted epoch 0",
                r_idx + 1
            );
            assert_eq!(
                Trajectory5959Provider::tool_result_rounds(&reqs[r_idx]),
                r_idx,
                "R{} exact tail must grow monotonically without tail=1 thrashing",
                r_idx + 1
            );
        }
        // R5 -> R6: compacted once into epoch 1 on R5, byte-frozen recap + +1 tail growth on R6!
        let r5_recap = Trajectory5959Provider::recap_text(&reqs[4])
            .expect("R5 must compact once when crossing projection hard safety bound");
        let r6_recap =
            Trajectory5959Provider::recap_text(&reqs[5]).expect("R6 must preserve epoch 1 recap");
        assert_eq!(
            r5_recap, r6_recap,
            "frozen_recap must remain byte-identical across R5 -> R6 in epoch 1"
        );
        let r5_tail = Trajectory5959Provider::tool_result_rounds(&reqs[4]);
        let r6_tail = Trajectory5959Provider::tool_result_rounds(&reqs[5]);
        assert_eq!(
            r6_tail,
            r5_tail + 1,
            "R6 must grow exact tail by +1 round inside frozen epoch 1"
        );

        let events = runtime.storage().read_recent_events(300).unwrap();
        let compactions: Vec<_> = events
            .iter()
            .filter(|event| event.kind == "turn_local_compaction_applied")
            .collect();
        assert_eq!(
            compactions.len(),
            1,
            "6-round trajectory must compact once (on R5), not on every round"
        );
        assert_eq!(compactions[0].data["round"], 5);
        assert_eq!(compactions[0].data["compaction_epoch"], 1);
        assert_eq!(
            compactions[0].data["trigger_reason"],
            "estimated_tokens_exceeded_trigger"
        );

        // Check request_input_budget calibration provenance across epoch 0 and epoch 1.
        let mut finished: Vec<_> = events
            .iter()
            .filter(|event| event.kind == "provider_request_finished")
            .collect();
        finished.sort_by_key(|event| event.data["round"].as_u64().unwrap_or(0));
        assert_eq!(finished.len(), 6);
        assert_eq!(
            finished[0].data["request_input_budget"]["calibration_source"],
            "unknown_tokenizer_text_margin"
        );
        for r_idx in 1..4 {
            assert_eq!(
                finished[r_idx].data["request_input_budget"]["calibration_source"],
                "previous_actual_input",
                "R{} must reuse epoch-0 calibration sample",
                r_idx + 1
            );
            assert_eq!(
                finished[r_idx].data["request_input_budget"]["pre_send_decision"],
                "allowed"
            );
        }
        assert_eq!(
            finished[4].data["request_input_budget"]["pre_send_decision"],
            "compacted_and_allowed"
        );
        assert_eq!(
            finished[4].data["request_input_budget"]["calibration_source"],
            "unknown_tokenizer_text_margin",
            "post-compaction recount on R5 crosses into new epoch 1 before R5 response anchors epoch 1"
        );
        assert_eq!(
            finished[5].data["request_input_budget"]["calibration_source"], "previous_actual_input",
            "R6 must reuse the new epoch-1 calibration sample anchored by R5"
        );
        assert_eq!(
            finished[5].data["request_input_budget"]["pre_send_decision"],
            "allowed"
        );
    }
}

#[tokio::test]
async fn deferred_wait_and_completion_reports_prioritize_output_recovery_reject_partial_exhaustion_and_isolate_segments(
) {
    use crate::provider::{
        AgentProvider, ModelBlock, ModelToolCallKind, ProviderTurnRequest, ProviderTurnResponse,
    };
    use crate::runtime::tests::support::{context_config, StubProvider};
    use crate::runtime::RuntimeHandle;
    use crate::tool::names;
    use crate::types::{
        AdmissionContext, AuthorityClass, BriefKind, Citation, MessageBody, MessageDeliverySurface,
        MessageEnvelope, MessageKind, MessageOrigin, Priority, QueueEntryStatus, TaskKind,
        TaskRecord, TaskStatus, ToolExecutionStatus, TurnTerminalKind, WorkItemState,
    };
    use async_trait::async_trait;
    use std::collections::VecDeque;
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
    use tokio::sync::Mutex;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum DeferredReportToolKind {
        WaitFor,
        CompleteWorkItem,
    }

    impl DeferredReportToolKind {
        fn tool_name(self) -> &'static str {
            match self {
                Self::WaitFor => names::WAIT_FOR,
                Self::CompleteWorkItem => names::COMPLETE_WORK_ITEM,
            }
        }
    }

    struct ScriptedLiveProvider {
        responses: Mutex<VecDeque<ProviderTurnResponse>>,
        calls: Mutex<usize>,
        enqueue_interjection_on_call: Option<(usize, Arc<RuntimeHandle>, MessageEnvelope)>,
        interjection_enqueued: AtomicBool,
    }

    #[async_trait]
    impl AgentProvider for ScriptedLiveProvider {
        async fn complete_turn(
            &self,
            _request: ProviderTurnRequest,
        ) -> anyhow::Result<ProviderTurnResponse> {
            let call_num = {
                let mut calls = self.calls.lock().await;
                *calls += 1;
                *calls
            };
            if let Some((target_call, rt, msg)) = &self.enqueue_interjection_on_call {
                if call_num == *target_call
                    && !self.interjection_enqueued.swap(true, Ordering::SeqCst)
                {
                    rt.enqueue(msg.clone()).await.unwrap();
                }
            }
            let mut guard = self.responses.lock().await;
            Ok(guard.pop_front().unwrap_or_else(|| ProviderTurnResponse {
                normalized_token_usage: None,
                blocks: vec![ModelBlock::Text {
                    text: "Follow-up turn handled cleanly.".into(),
                }],
                stop_reason: Some("stop".into()),
                input_tokens: 120,
                output_tokens: 24,
                cache_usage: None,
                provider_message_id: None,
                provider_request_id: None,
                request_diagnostics: None,
            }))
        }
    }

    let mk_citation = |slug: &str, title: &str| Citation {
        url: format!("https://example.com/{slug}"),
        title: Some(title.to_string()),
    };

    let mk_response =
        |blocks: Vec<ModelBlock>, stop_reason: &str, out_tokens: u64| ProviderTurnResponse {
            normalized_token_usage: None,
            blocks,
            stop_reason: Some(stop_reason.to_string()),
            input_tokens: 640,
            output_tokens: out_tokens,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        };

    let mk_deferred_call = |kind: DeferredReportToolKind,
                            work_item_id: Option<&str>,
                            preamble: Option<(&str, Citation)>| {
        let mut blocks = Vec::new();
        if let Some((txt, cit)) = preamble {
            blocks.push(ModelBlock::Text {
                text: txt.to_string(),
            });
            blocks.push(ModelBlock::Citations {
                citations: vec![cit],
            });
        }
        let input = match kind {
            DeferredReportToolKind::WaitFor => serde_json::json!({
                "wake": "external",
                "delivery": "final",
                "resource": "github:holon-run/holon#5960",
                "reason": "await external check",
            }),
            DeferredReportToolKind::CompleteWorkItem => serde_json::json!({
                "work_item_id": work_item_id.expect("work_item_id required"),
            }),
        };
        blocks.push(ModelBlock::ToolUse {
            id: "deferred_call_1".into(),
            name: kind.tool_name().to_string(),
            input,
            kind: ModelToolCallKind::Function,
            provider_data: None,
        });
        // Note: CompleteWorkItem only defers when called without inline report text,
        // whereas WaitFor(delivery="final") always defers to a follow-up report round.
        mk_response(blocks, "tool_calls", 96)
    };

    let mk_empty_length_thinking = || {
        mk_response(
            vec![ModelBlock::Thinking {
                text: "long private reasoning exhausting max_output_tokens".into(),
                signature: String::new(),
            }],
            "length",
            8_192,
        )
    };

    let mk_cleanup_tool = |id: &str| {
        mk_response(
            vec![ModelBlock::ToolUse {
                id: id.to_string(),
                name: names::MEMORY_SEARCH.to_string(),
                input: serde_json::json!({ "query": "verify ledger" }),
                kind: ModelToolCallKind::Function,
                provider_data: None,
            }],
            "tool_calls",
            64,
        )
    };

    let mk_text_round = |text: &str, citations: Vec<Citation>, stop_reason: &str| {
        let mut blocks = Vec::new();
        if !text.is_empty() {
            blocks.push(ModelBlock::Text {
                text: text.to_string(),
            });
        }
        if !citations.is_empty() {
            blocks.push(ModelBlock::Citations { citations });
        }
        mk_response(blocks, stop_reason, 256)
    };

    let mk_operator_msg = |text: &str, work_item_id: Option<String>| {
        let mut msg = MessageEnvelope::new(
            "default",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("operator".into()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: text.to_string(),
            },
        )
        .with_admission(
            MessageDeliverySurface::HttpControlPrompt,
            AdmissionContext::ControlAuthenticated,
        );
        msg.work_item_id = work_item_id;
        msg
    };

    async fn setup_turn_fixture(
        kind: DeferredReportToolKind,
        responses: Vec<ProviderTurnResponse>,
    ) -> (
        tempfile::TempDir,
        tempfile::TempDir,
        Arc<RuntimeHandle>,
        Arc<ScriptedLiveProvider>,
        Option<String>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let work_item_id = if kind == DeferredReportToolKind::CompleteWorkItem {
            let seed = RuntimeHandle::new(
                "default",
                dir.path().to_path_buf(),
                ws.path().to_path_buf(),
                "http://127.0.0.1:7878".into(),
                Arc::new(StubProvider::new("seed")),
                "default".into(),
                context_config(),
            )
            .unwrap();
            let item = seed
                .create_work_item("5960 deferred completion".into(), None, None, Vec::new())
                .await
                .unwrap();
            seed.pick_work_item(item.id.clone()).await.unwrap();
            Some(item.id)
        } else {
            None
        };
        let provider = Arc::new(ScriptedLiveProvider {
            responses: Mutex::new(VecDeque::from(responses)),
            calls: Mutex::new(0),
            enqueue_interjection_on_call: None,
            interjection_enqueued: AtomicBool::new(false),
        });
        let runtime = Arc::new(
            RuntimeHandle::new(
                "default",
                dir.path().to_path_buf(),
                ws.path().to_path_buf(),
                "http://127.0.0.1:7878".into(),
                provider.clone(),
                "default".into(),
                context_config(),
            )
            .unwrap(),
        );
        (dir, ws, runtime, provider, work_item_id)
    }

    async fn wait_for_settled_turn(
        runtime: &RuntimeHandle,
        task: &mut tokio::task::JoinHandle<anyhow::Result<()>>,
        expected_turn_count: usize,
    ) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let settled = runtime
                    .storage()
                    .read_recent_turns(10)
                    .unwrap()
                    .into_iter()
                    .filter(|turn| turn.terminal.is_some())
                    .count();
                if settled >= expected_turn_count {
                    break;
                }
                if task.is_finished() {
                    let res = task.await.expect("join runtime task");
                    panic!("runtime loop exited early before turn settled: {res:?}");
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("timed out waiting for turn settlement");
    }

    for kind in [
        DeferredReportToolKind::WaitFor,
        DeferredReportToolKind::CompleteWorkItem,
    ] {
        // 1. Empty length truncation -> recovery -> cleanup tool resets streak ->
        //    2 more empty length truncations -> recovery -> final report succeeds
        //    (without consuming corrective_retry_attempted or leaking pre-tool text/citations).
        {
            let stale_cit = mk_citation("stale", "Stale");
            let final_cit = mk_citation("final", "Final");
            // Pre-deferral round emits text + citation before calling cleanup/deferral tool,
            // ensuring stale `last_assistant_message` never leaks into the settled report.
            let pre_round = mk_response(
                vec![
                    ModelBlock::Text {
                        text: "Stale pre-deferral commentary".into(),
                    },
                    ModelBlock::Citations {
                        citations: vec![stale_cit.clone()],
                    },
                    ModelBlock::ToolUse {
                        id: "pre_search".into(),
                        name: names::MEMORY_SEARCH.into(),
                        input: serde_json::json!({ "query": "pre-check" }),
                        kind: ModelToolCallKind::Function,
                        provider_data: None,
                    },
                ],
                "tool_calls",
                64,
            );

            let (_dir, _ws, runtime, _provider, work_id) =
                setup_turn_fixture(kind, Vec::new()).await;
            {
                let mut q = _provider.responses.lock().await;
                q.push_back(pre_round);
                q.push_back(mk_deferred_call(kind, work_id.as_deref(), None));
                q.push_back(mk_empty_length_thinking());
                q.push_back(mk_cleanup_tool("cleanup_after_empty"));
                q.push_back(mk_empty_length_thinking());
                q.push_back(mk_empty_length_thinking());
                q.push_back(mk_text_round(
                    "Authoritative triaged report",
                    vec![final_cit.clone()],
                    "stop",
                ));
            }
            let mut rt_task = tokio::spawn((*runtime).clone().run());
            runtime
                .enqueue(mk_operator_msg("triage item", work_id.clone()))
                .await
                .unwrap();
            wait_for_settled_turn(&runtime, &mut rt_task, 1).await;
            rt_task.abort();

            let turns = runtime.storage().read_recent_turns(10).unwrap();
            let terminal = turns[0].terminal.as_ref().unwrap();
            assert_eq!(terminal.kind, TurnTerminalKind::Completed, "{kind:?}");
            let state_terminal = runtime
                .agent_state()
                .await
                .unwrap()
                .last_turn_terminal
                .expect("last_turn_terminal recorded");
            assert_eq!(
                state_terminal.last_assistant_message.as_deref(),
                Some("Authoritative triaged report"),
                "{kind:?}"
            );

            let events = runtime.storage().read_recent_events(300).unwrap();
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e.kind == "max_output_tokens_recovery")
                    .count(),
                3,
                "{kind:?} must recover 3 times across tool streak reset"
            );
            assert!(
                !events
                    .iter()
                    .any(|e| e.kind == "completion_report_request_corrective_retry"),
                "{kind:?} length truncation must not consume corrective retry"
            );
            let transcript = runtime.storage().read_recent_transcript(50).unwrap();
            assert!(
                !transcript.iter().any(|entry| {
                    entry.data.get("reason").and_then(|v| v.as_str())
                        == Some("wait_report_corrective_retry")
                }),
                "{kind:?} length truncation must not emit wait_report_corrective_retry"
            );

            let tools = runtime.storage().read_recent_tool_executions(10).unwrap();
            let deferred_tools: Vec<_> = tools
                .iter()
                .filter(|t| t.tool_name == kind.tool_name())
                .collect();
            assert_eq!(deferred_tools.len(), 1, "{kind:?}");
            assert_eq!(deferred_tools[0].status, ToolExecutionStatus::Success);

            let briefs = runtime.recent_briefs(10).await.unwrap();
            let result_brief = briefs
                .iter()
                .find(|b| b.kind == BriefKind::Result)
                .expect("expected result brief");
            assert_eq!(result_brief.text, "Authoritative triaged report");
            assert!(!result_brief.text.contains("Stale pre-deferral"));
            assert_eq!(result_brief.citations, Some(vec![final_cit]));

            match kind {
                DeferredReportToolKind::WaitFor => {
                    let waits = runtime
                        .storage()
                        .active_wait_conditions_for_agent("default")
                        .unwrap();
                    assert_eq!(waits.len(), 1, "WaitFor must register wait condition");
                }
                DeferredReportToolKind::CompleteWorkItem => {
                    let item = runtime
                        .latest_work_item(work_id.as_deref().unwrap())
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(item.state, WorkItemState::Completed);
                    assert_eq!(
                        item.result_brief_id.as_deref(),
                        Some(result_brief.id.as_str())
                    );
                }
            }
        }

        // 2. Partial `max_tokens` report -> continued across 2 chunks -> completed
        //    (verifying queued operator interjection arriving on Round 2 is neither
        //    swallowed nor allowed to skip `max_output_tokens_recovery`, and that
        //    Wait/Candidate/Brief text & deduplicated citations match).
        {
            let c1 = mk_citation("c1", "Citation 1");
            let c2 = mk_citation("c2", "Citation 2");
            let c3 = mk_citation("c3", "Citation 3");
            let dir = tempfile::tempdir().unwrap();
            let ws = tempfile::tempdir().unwrap();
            let work_id = if kind == DeferredReportToolKind::CompleteWorkItem {
                let seed = RuntimeHandle::new(
                    "default",
                    dir.path().to_path_buf(),
                    ws.path().to_path_buf(),
                    "http://127.0.0.1:7878".into(),
                    Arc::new(StubProvider::new("seed")),
                    "default".into(),
                    context_config(),
                )
                .unwrap();
                let item = seed
                    .create_work_item("5960 partial continuation".into(), None, None, Vec::new())
                    .await
                    .unwrap();
                seed.pick_work_item(item.id.clone()).await.unwrap();
                Some(item.id)
            } else {
                None
            };

            let placeholder_provider = Arc::new(StubProvider::new("placeholder"));
            let temp_rt = RuntimeHandle::new(
                "default",
                dir.path().to_path_buf(),
                ws.path().to_path_buf(),
                "http://127.0.0.1:7878".into(),
                placeholder_provider,
                "default".into(),
                context_config(),
            )
            .unwrap();
            drop(temp_rt);

            let responses = vec![
                mk_deferred_call(kind, work_id.as_deref(), None),
                mk_text_round(
                    "Report section alpha.",
                    vec![c1.clone(), c2.clone()],
                    "max_tokens",
                ),
                mk_text_round(
                    "Report section omega.",
                    vec![c2.clone(), c3.clone()],
                    "end_turn",
                ),
            ];
            let provider_slot: Arc<Mutex<Option<Arc<RuntimeHandle>>>> = Arc::new(Mutex::new(None));
            struct InterjectingProvider {
                responses: Mutex<VecDeque<ProviderTurnResponse>>,
                calls: Mutex<usize>,
                rt_slot: Arc<Mutex<Option<Arc<RuntimeHandle>>>>,
                queued_msg: MessageEnvelope,
            }
            #[async_trait]
            impl AgentProvider for InterjectingProvider {
                async fn complete_turn(
                    &self,
                    _request: ProviderTurnRequest,
                ) -> anyhow::Result<ProviderTurnResponse> {
                    let call_num = {
                        let mut c = self.calls.lock().await;
                        *c += 1;
                        *c
                    };
                    if call_num == 2 {
                        if let Some(rt) = self.rt_slot.lock().await.clone() {
                            rt.enqueue(self.queued_msg.clone()).await.unwrap();
                        }
                    }
                    let mut q = self.responses.lock().await;
                    Ok(q.pop_front().unwrap_or_else(|| ProviderTurnResponse {
                        normalized_token_usage: None,
                        blocks: vec![ModelBlock::Text {
                            text: "Queued operator message processed in next turn.".into(),
                        }],
                        stop_reason: Some("stop".into()),
                        input_tokens: 100,
                        output_tokens: 20,
                        cache_usage: None,
                        provider_message_id: None,
                        provider_request_id: None,
                        request_diagnostics: None,
                    }))
                }
            }
            let queued_follow_up = mk_operator_msg("queued live follow-up", None);
            let queued_follow_up_id = queued_follow_up.id.clone();
            let iprovider = Arc::new(InterjectingProvider {
                responses: Mutex::new(VecDeque::from(responses)),
                calls: Mutex::new(0),
                rt_slot: provider_slot.clone(),
                queued_msg: queued_follow_up,
            });
            let runtime = Arc::new(
                RuntimeHandle::new(
                    "default",
                    dir.path().to_path_buf(),
                    ws.path().to_path_buf(),
                    "http://127.0.0.1:7878".into(),
                    iprovider.clone(),
                    "default".into(),
                    context_config(),
                )
                .unwrap(),
            );
            *provider_slot.lock().await = Some(runtime.clone());

            // WaitFor registers a wait and pauses/wakes on the queued operator input (2 turns),
            // CompleteWorkItem completes Turn 1 and immediately runs Turn 2 for the queued input!
            let mut rt_task = tokio::spawn((*runtime).clone().run());
            runtime
                .enqueue(mk_operator_msg("start partial report", work_id.clone()))
                .await
                .unwrap();
            wait_for_settled_turn(&runtime, &mut rt_task, 1).await;
            // Also verify the queued operator message was NOT swallowed (either still queued or settled as Turn 2).
            tokio::time::timeout(std::time::Duration::from_secs(3), async {
                loop {
                    let q_entry = runtime
                        .runtime_db()
                        .queue_entries()
                        .latest(&queued_follow_up_id)
                        .unwrap();
                    let briefs = runtime.recent_briefs(10).await.unwrap();
                    let turn2_delivered = briefs
                        .iter()
                        .any(|b| b.text == "Queued operator message processed in next turn.");
                    if turn2_delivered
                        || q_entry.is_some_and(|entry| {
                            entry.status == crate::types::QueueEntryStatus::Queued
                        })
                    {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("queued operator message must not be swallowed during pending-report recovery");
            rt_task.abort();

            let expected_combined = "Report section alpha.\n\nReport section omega.";
            let expected_citations = vec![c1, c2, c3];
            let briefs = runtime.recent_briefs(10).await.unwrap();
            let report_brief = briefs
                .iter()
                .find(|b| b.kind == BriefKind::Result && b.text.contains("Report section alpha."))
                .expect("expected combined deferred report brief");
            assert_eq!(report_brief.text, expected_combined, "{kind:?}");
            assert_eq!(
                report_brief.citations,
                Some(expected_citations.clone()),
                "{kind:?}"
            );
            let turns = runtime.storage().read_recent_turns(10).unwrap();
            let first_turn = turns
                .iter()
                .find(|t| t.produced_brief_ids.contains(&report_brief.id))
                .expect("first turn must own report brief");
            let events = runtime.storage().read_recent_events(200).unwrap();
            let first_turn_terminal_event = events
                .iter()
                .find(|e| {
                    e.kind == "turn_terminal"
                        && e.data["turn_id"].as_str() == Some(first_turn.turn_id.as_str())
                })
                .expect("turn_terminal event for first turn");
            assert_eq!(
                first_turn_terminal_event.data["last_assistant_message"].as_str(),
                Some(expected_combined),
                "{kind:?}"
            );
        }

        // 3. Exhaustion refuses submission BOTH when empty (`empty x3`) AND when partial
        //    fragments exist (`partial max_tokens x3`):
        //    - emits `max_output_tokens_recovery_exhausted`, settles `TurnTerminalKind::Aborted`
        //      with `BriefKind::Failure` (never publishing partial fragments as Result/Failure text),
        //    - transitions the original deferred tool execution record ONCE to `Interrupted`
        //      with `completed_at` and `reason = "max_output_tokens_recovery_exhausted"` (zero
        //      dangling `Deferred` record),
        //    - registers NO wait condition and leaves `WorkItem` `Open`.
        for with_partial_fragments in [false, true] {
            let partial_cit = mk_citation("partial", "Partial");
            let (_dir, _ws, runtime, provider, work_id) =
                setup_turn_fixture(kind, Vec::new()).await;
            {
                let mut q = provider.responses.lock().await;
                q.push_back(mk_deferred_call(kind, work_id.as_deref(), None));
                for idx in 1..=3 {
                    if with_partial_fragments {
                        q.push_back(mk_text_round(
                            &format!("UNFINISHED_SECRET_FRAGMENT_{idx}"),
                            vec![partial_cit.clone()],
                            "max_tokens",
                        ));
                    } else {
                        q.push_back(mk_empty_length_thinking());
                    }
                }
            }
            let mut rt_task = tokio::spawn((*runtime).clone().run());
            runtime
                .enqueue(mk_operator_msg("exhaust report", work_id.clone()))
                .await
                .unwrap();
            wait_for_settled_turn(&runtime, &mut rt_task, 1).await;
            rt_task.abort();

            assert_eq!(
                *provider.calls.lock().await,
                4,
                "{kind:?} partial={with_partial_fragments}: 1 tool round + 3 truncated rounds (2 recoveries)"
            );
            let events = runtime.storage().read_recent_events(200).unwrap();
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e.kind == "max_output_tokens_recovery")
                    .count(),
                2
            );
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e.kind == "max_output_tokens_recovery_exhausted")
                    .count(),
                1
            );
            assert!(!events.iter().any(|e| matches!(
                e.kind.as_str(),
                "terminal_missing_brief_settlement"
                    | "turn_terminal_brief_settlement_failed"
                    | "wait_report_request_completed"
                    | "completion_report_request_completed"
                    | "completion_report_request_abandoned"
            )));

            let tools = runtime.storage().read_recent_tool_executions(10).unwrap();
            let matching_tools: Vec<_> = tools
                .iter()
                .filter(|t| t.tool_name == kind.tool_name())
                .collect();
            assert_eq!(
                matching_tools.len(),
                1,
                "{kind:?} must finalize original tool record once with no dangling Deferred duplicate"
            );
            assert_eq!(matching_tools[0].status, ToolExecutionStatus::Interrupted);
            assert!(matching_tools[0].completed_at.is_some());
            assert_eq!(
                matching_tools[0].output["reason"],
                "max_output_tokens_recovery_exhausted"
            );

            let turns = runtime.storage().read_recent_turns(10).unwrap();
            assert_eq!(turns.len(), 1);
            assert!(turns[0].tool_execution_ids.contains(&matching_tools[0].id));
            let terminal = turns[0].terminal.as_ref().unwrap();
            assert_eq!(terminal.kind, TurnTerminalKind::Aborted);

            let briefs = runtime.recent_briefs(10).await.unwrap();
            assert!(
                briefs.iter().all(|b| b.kind != BriefKind::Result),
                "{kind:?} partial={with_partial_fragments} must never publish a Result brief"
            );
            let failure_brief = briefs
                .iter()
                .find(|b| b.kind == BriefKind::Failure)
                .expect("exhausted deferred report must publish a Failure brief");
            assert!(!failure_brief.text.contains("UNFINISHED_SECRET_FRAGMENT"));
            assert!(failure_brief.citations.is_none());

            match kind {
                DeferredReportToolKind::WaitFor => {
                    assert!(
                        runtime
                            .storage()
                            .active_wait_conditions_for_agent("default")
                            .unwrap()
                            .is_empty(),
                        "exhausted WaitFor must not register any wait condition"
                    );
                }
                DeferredReportToolKind::CompleteWorkItem => {
                    let item = runtime
                        .latest_work_item(work_id.as_deref().unwrap())
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(item.state, WorkItemState::Open);
                    assert!(item.result_brief_id.is_none());
                    assert!(item.completion_intent.is_none());
                }
            }
        }

        // 4. Segment isolation across corrective retry & cleanup tools, non-masking of empty
        //    `stop` after partial prefix, non-reset of `corrective_retry_attempted` across
        //    `output_limit_recovery`, and visible-text `length` Control B preservation:
        //    Subcase 4A: Partial `max_tokens` ("ORPHAN_PREFIX") -> empty `stop` (must trigger
        //    corrective retry, clearing "ORPHAN_PREFIX" without resetting turn recovery quota!)
        //    -> partial `max_tokens` ("FRESH_PART_1", attempt 2!) -> `stop` ("FRESH_PART_2")
        //    settles with "FRESH_PART_1\n\nFRESH_PART_2" only.
        {
            let orphan_cit = mk_citation("orphan", "Orphan");
            let fresh1_cit = mk_citation("f1", "Fresh 1");
            let fresh2_cit = mk_citation("f2", "Fresh 2");
            let (_dir, _ws, runtime, provider, work_id) =
                setup_turn_fixture(kind, Vec::new()).await;
            {
                let mut q = provider.responses.lock().await;
                q.push_back(mk_deferred_call(kind, work_id.as_deref(), None));
                q.push_back(mk_text_round(
                    "ORPHAN_PREFIX",
                    vec![orphan_cit],
                    "max_tokens",
                ));
                q.push_back(mk_text_round("", Vec::new(), "stop"));
                q.push_back(mk_text_round(
                    "FRESH_PART_1",
                    vec![fresh1_cit.clone()],
                    "max_tokens",
                ));
                q.push_back(mk_text_round(
                    "FRESH_PART_2",
                    vec![fresh2_cit.clone()],
                    "stop",
                ));
            }
            let mut rt_task = tokio::spawn((*runtime).clone().run());
            runtime
                .enqueue(mk_operator_msg("isolation across corrective", work_id))
                .await
                .unwrap();
            wait_for_settled_turn(&runtime, &mut rt_task, 1).await;
            rt_task.abort();

            let events = runtime.storage().read_recent_events(200).unwrap();
            let attempts: Vec<u64> = events
                .iter()
                .filter(|e| e.kind == "max_output_tokens_recovery")
                .filter_map(|e| e.data["attempt"].as_u64())
                .collect();
            assert_eq!(
                attempts,
                vec![1, 2],
                "{kind:?} corrective retry must clear prefix without resetting turn recovery quota"
            );

            let briefs = runtime.recent_briefs(10).await.unwrap();
            let res_brief = briefs
                .iter()
                .find(|b| b.kind == BriefKind::Result)
                .expect("expected result brief after corrective retry");
            assert_eq!(res_brief.text, "FRESH_PART_1\n\nFRESH_PART_2");
            assert!(!res_brief.text.contains("ORPHAN_PREFIX"));
            assert_eq!(res_brief.citations, Some(vec![fresh1_cit, fresh2_cit]));
        }

        //    Subcase 4B: Partial `max_tokens` ("DRAFT_BEFORE_TOOL") -> allowed cleanup tool ->
        //    fresh report ("CLEAN_AFTER_TOOL") isolates across tool execution; AND visible-text
        //    `finish_reason = "length"` (Control B) settles immediately with zero recovery.
        {
            let draft_cit = mk_citation("draft", "Draft");
            let clean_cit = mk_citation("clean", "Clean");
            let (_dir, _ws, runtime, provider, work_id) =
                setup_turn_fixture(kind, Vec::new()).await;
            {
                let mut q = provider.responses.lock().await;
                q.push_back(mk_deferred_call(kind, work_id.as_deref(), None));
                q.push_back(mk_text_round(
                    "DRAFT_BEFORE_TOOL",
                    vec![draft_cit],
                    "max_tokens",
                ));
                q.push_back(mk_cleanup_tool("cleanup_mid_report"));
                q.push_back(mk_text_round(
                    "CLEAN_AFTER_TOOL",
                    vec![clean_cit.clone()],
                    "length",
                ));
            }
            let mut rt_task = tokio::spawn((*runtime).clone().run());
            runtime
                .enqueue(mk_operator_msg(
                    "isolation across tool + control B",
                    work_id,
                ))
                .await
                .unwrap();
            wait_for_settled_turn(&runtime, &mut rt_task, 1).await;
            rt_task.abort();

            let events = runtime.storage().read_recent_events(200).unwrap();
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e.kind == "max_output_tokens_recovery")
                    .count(),
                1,
                "{kind:?} visible-text length (Control B) must settle immediately without a 2nd recovery"
            );
            let briefs = runtime.recent_briefs(10).await.unwrap();
            let res_brief = briefs
                .iter()
                .find(|b| b.kind == BriefKind::Result)
                .expect("expected result brief");
            assert_eq!(res_brief.text, "CLEAN_AFTER_TOOL");
            assert!(!res_brief.text.contains("DRAFT_BEFORE_TOOL"));
            assert_eq!(res_brief.citations, Some(vec![clean_cit]));
        }

        //    Subcase 4C: Genuine corrective retry (strike 1) -> empty `length` recovery ->
        //    second genuine empty `stop` still abandons protocol (`corrective_retry_attempted`
        //    was NOT reset by `output_limit_recovery`).
        {
            let (_dir, _ws, runtime, provider, work_id) =
                setup_turn_fixture(kind, Vec::new()).await;
            {
                let mut q = provider.responses.lock().await;
                q.push_back(mk_deferred_call(kind, work_id.as_deref(), None));
                q.push_back(mk_text_round("", Vec::new(), "stop")); // strike 1
                q.push_back(mk_empty_length_thinking()); // output recovery (must preserve strike 1)
                q.push_back(mk_text_round("", Vec::new(), "stop")); // strike 2 -> abandon!
            }
            let mut rt_task = tokio::spawn((*runtime).clone().run());
            runtime
                .enqueue(mk_operator_msg("preserve strike across recovery", work_id))
                .await
                .unwrap();
            wait_for_settled_turn(&runtime, &mut rt_task, 1).await;
            rt_task.abort();

            let turns = runtime.storage().read_recent_turns(10).unwrap();
            assert_eq!(
                turns[0].terminal.as_ref().unwrap().kind,
                TurnTerminalKind::Aborted,
                "{kind:?} second genuine protocol violation after output recovery must still abort"
            );
            let briefs = runtime.recent_briefs(10).await.unwrap();
            assert!(briefs.iter().all(|b| b.kind != BriefKind::Result));
        }
    }

    // 5. Same-turn `TaskResult` ready before a `max_tokens`-truncated `AgentResponse`
    //    returns attaches via `ProviderResponseControl::Continue` (`round + 1`, before any
    //    SQLite `deferred_report_pending_tx` fence is active) and MUST clear
    //    `truncated_text_history` and `truncated_citation_history` so the pre-TaskResult
    //    partial conclusion and citations are never prepended onto the model's updated
    //    post-TaskResult report (covering direct final `Brief`, inline `CompleteWorkItem`,
    //    and subsequent `WaitFor(delivery="final")`).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum PostTaskResultDelivery {
        DirectFinalReport,
        InlineCompleteWorkItem,
        DeferredWaitFor,
    }

    for delivery in [
        PostTaskResultDelivery::DirectFinalReport,
        PostTaskResultDelivery::InlineCompleteWorkItem,
        PostTaskResultDelivery::DeferredWaitFor,
    ] {
        let stale_pass_cit = mk_citation("stale-pass", "Stale Optimistic Check");
        let updated_fail_cit = mk_citation("updated-fail", "Updated Failure Evidence");
        let dir = tempfile::tempdir().unwrap();
        let ws = tempfile::tempdir().unwrap();
        let work_id = if delivery == PostTaskResultDelivery::InlineCompleteWorkItem {
            let seed = RuntimeHandle::new(
                "default",
                dir.path().to_path_buf(),
                ws.path().to_path_buf(),
                "http://127.0.0.1:7878".into(),
                Arc::new(StubProvider::new("seed")),
                "default".into(),
                context_config(),
            )
            .unwrap();
            let item = seed
                .create_work_item(
                    "5960 live task result isolation".into(),
                    None,
                    None,
                    Vec::new(),
                )
                .await
                .unwrap();
            seed.pick_work_item(item.id.clone()).await.unwrap();
            Some(item.id)
        } else {
            None
        };

        struct TaskResultDuringTruncationProvider {
            responses: Mutex<VecDeque<ProviderTurnResponse>>,
            requests: Mutex<Vec<ProviderTurnRequest>>,
            rt_slot: Arc<Mutex<Option<Arc<RuntimeHandle>>>>,
            work_item_id: Option<String>,
            task_message_id: Mutex<Option<String>>,
        }

        #[async_trait]
        impl AgentProvider for TaskResultDuringTruncationProvider {
            async fn complete_turn(
                &self,
                request: ProviderTurnRequest,
            ) -> anyhow::Result<ProviderTurnResponse> {
                let call_num = {
                    let mut reqs = self.requests.lock().await;
                    reqs.push(request);
                    reqs.len()
                };
                if call_num == 1 {
                    let rt = self
                        .rt_slot
                        .lock()
                        .await
                        .clone()
                        .expect("runtime bound before turn start");
                    let owner = self.work_item_id.clone();
                    let msg_id = tokio::spawn(async move {
                        let turn = rt.storage().read_recent_turns(1).unwrap().remove(0);
                        let task_id = "same-turn-check-task";
                        let mut task = TaskRecord {
                            id: task_id.into(),
                            agent_id: "default".into(),
                            kind: TaskKind::CommandTask,
                            status: TaskStatus::Running,
                            created_at: rt.now(),
                            updated_at: rt.now(),
                            parent_message_id: None,
                            work_item_id: owner.clone(),
                            summary: Some("verify build check".into()),
                            detail: Some(serde_json::json!({
                                "rejoin_obligation_id": task_id,
                                "rejoin_generation": 1,
                                "parent_turn_id": turn.turn_id,
                                "terminal_reentry": true,
                            })),
                            recovery: None,
                        };
                        rt.persist_task_transition(&task, "task_created")
                            .await
                            .unwrap();

                        let mut source = MessageEnvelope::new(
                            "default",
                            MessageKind::TaskResult,
                            MessageOrigin::Task {
                                task_id: task_id.into(),
                            },
                            AuthorityClass::RuntimeInstruction,
                            Priority::Normal,
                            MessageBody::Text {
                                text: "TASK_FAILURE_PAYLOAD: check exited with status 1".into(),
                            },
                        )
                        .with_admission(
                            MessageDeliverySurface::TaskRejoin,
                            AdmissionContext::RuntimeOwned,
                        );
                        source.work_item_id = owner.clone();
                        source.task_id = Some(task.id.clone());
                        source.metadata = Some(serde_json::json!({
                            "task_id": task_id,
                            "task_kind": TaskKind::CommandTask.as_str(),
                            "task_status": "failed",
                            "task_detail": task.detail,
                            "task_result_id": source.id,
                            "work_item_id": owner,
                        }));
                        task.status = TaskStatus::Failed;
                        task.updated_at = rt.now();
                        task.parent_message_id = Some(source.id.clone());
                        Box::pin(rt.commit_terminal_task_result(&task, "task_failed", &source))
                            .await
                            .unwrap();
                        source.id
                    })
                    .await
                    .unwrap();
                    *self.task_message_id.lock().await = Some(msg_id);
                }
                self.responses
                    .lock()
                    .await
                    .pop_front()
                    .ok_or_else(|| anyhow!("unexpected extra provider round"))
            }
        }

        let mut scripted = vec![mk_text_round(
            "STALE_OPTIMISTIC_CHECK_PASSED",
            vec![stale_pass_cit],
            "max_tokens",
        )];
        match delivery {
            PostTaskResultDelivery::DirectFinalReport => {
                scripted.push(mk_text_round(
                    "UPDATED_FAILURE_REPORT: verification failed",
                    vec![updated_fail_cit.clone()],
                    "stop",
                ));
            }
            PostTaskResultDelivery::InlineCompleteWorkItem => {
                scripted.push(mk_response(
                    vec![
                        ModelBlock::Text {
                            text: "UPDATED_FAILURE_REPORT: verification failed".into(),
                        },
                        ModelBlock::Citations {
                            citations: vec![updated_fail_cit.clone()],
                        },
                        ModelBlock::ToolUse {
                            id: "inline_complete_1".into(),
                            name: names::COMPLETE_WORK_ITEM.into(),
                            input: serde_json::json!({
                                "work_item_id": work_id.as_deref().unwrap(),
                            }),
                            kind: ModelToolCallKind::Function,
                            provider_data: None,
                        },
                    ],
                    "tool_calls",
                    128,
                ));
            }
            PostTaskResultDelivery::DeferredWaitFor => {
                scripted.push(mk_deferred_call(
                    DeferredReportToolKind::WaitFor,
                    None,
                    None,
                ));
                scripted.push(mk_text_round(
                    "UPDATED_FAILURE_REPORT: verification failed",
                    vec![updated_fail_cit.clone()],
                    "stop",
                ));
            }
        }

        let rt_slot: Arc<Mutex<Option<Arc<RuntimeHandle>>>> = Arc::new(Mutex::new(None));
        let tprovider = Arc::new(TaskResultDuringTruncationProvider {
            responses: Mutex::new(VecDeque::from(scripted)),
            requests: Mutex::new(Vec::new()),
            rt_slot: rt_slot.clone(),
            work_item_id: work_id.clone(),
            task_message_id: Mutex::new(None),
        });
        let runtime = Arc::new(
            RuntimeHandle::new(
                "default",
                dir.path().to_path_buf(),
                ws.path().to_path_buf(),
                "http://127.0.0.1:7878".into(),
                tprovider.clone(),
                "default".into(),
                context_config(),
            )
            .unwrap(),
        );
        *rt_slot.lock().await = Some(runtime.clone());

        let mut rt_task = tokio::spawn((*runtime).clone().run());
        runtime
            .enqueue(mk_operator_msg(
                "deliver report with concurrent task result",
                work_id.clone(),
            ))
            .await
            .unwrap();
        wait_for_settled_turn(&runtime, &mut rt_task, 1).await;
        rt_task.abort();

        let expected_rounds = if delivery == PostTaskResultDelivery::DeferredWaitFor {
            3
        } else {
            2
        };
        let requests = tprovider.requests.lock().await;
        assert_eq!(requests.len(), expected_rounds, "{delivery:?}");
        assert!(
            requests[1].conversation.iter().any(|msg| matches!(
                msg,
                holon_provider::provider::ConversationMessage::UserText(text)
                    if text.contains("TASK_FAILURE_PAYLOAD: check exited with status 1")
            )),
            "{delivery:?} Round 2 request must contain the same-turn TaskResult attached at Continue"
        );
        drop(requests);

        let task_msg_id = tprovider
            .task_message_id
            .lock()
            .await
            .clone()
            .expect("task result message injected on round 1");
        assert_eq!(
            runtime
                .runtime_db()
                .queue_entries()
                .latest(&task_msg_id)
                .unwrap()
                .unwrap()
                .status,
            QueueEntryStatus::Interjected,
            "{delivery:?}"
        );

        let turns = runtime.storage().read_recent_turns(10).unwrap();
        assert_eq!(turns[0].live_input_batches.len(), 1, "{delivery:?}");
        assert_eq!(
            turns[0].live_input_batches[0].safe_point.provider_round, 2,
            "{delivery:?} Continue checkpoint must consume safe point (activation, 2)"
        );
        assert_eq!(
            turns[0].terminal.as_ref().unwrap().kind,
            TurnTerminalKind::Completed,
            "{delivery:?}"
        );

        let briefs = runtime.recent_briefs(10).await.unwrap();
        let res_brief = briefs
            .iter()
            .find(|b| b.kind == BriefKind::Result)
            .expect("expected result brief after updated post-TaskResult report");
        assert_eq!(
            res_brief.text, "UPDATED_FAILURE_REPORT: verification failed",
            "{delivery:?}"
        );
        assert!(
            !res_brief.text.contains("STALE_OPTIMISTIC_CHECK_PASSED"),
            "{delivery:?} pre-TaskResult truncated text must not leak into updated report"
        );
        assert_eq!(
            res_brief.citations,
            Some(vec![updated_fail_cit]),
            "{delivery:?} pre-TaskResult truncated citations must not leak into updated report"
        );

        let state_terminal = runtime
            .agent_state()
            .await
            .unwrap()
            .last_turn_terminal
            .expect("last_turn_terminal recorded");
        assert_eq!(
            state_terminal.last_assistant_message.as_deref(),
            Some("UPDATED_FAILURE_REPORT: verification failed"),
            "{delivery:?}"
        );
        let events = runtime.storage().read_recent_events(200).unwrap();
        let turn_terminal_event = events
            .iter()
            .find(|e| {
                e.kind == "turn_terminal"
                    && e.data["turn_id"].as_str() == Some(turns[0].turn_id.as_str())
            })
            .expect("turn_terminal event recorded");
        assert_eq!(
            turn_terminal_event.data["last_assistant_message"].as_str(),
            Some("UPDATED_FAILURE_REPORT: verification failed"),
            "{delivery:?}"
        );
    }
}
