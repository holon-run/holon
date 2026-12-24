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
