use chrono::{Duration, Utc};

use super::*;
use crate::observability::{recent_trace, TraceContext, TraceSpanStatus};
use crate::provider::{ProviderAttemptRecord, ProviderCacheUsage, ProviderTransportTimeline};

#[test]
fn provider_round_records_attempt_backoff_usage_and_identifiers() {
    let parent = TraceContext::new_root(true);
    let started_at = Utc::now() - Duration::seconds(2);
    let first_completed_at = started_at + Duration::milliseconds(120);
    let second_started_at = first_completed_at + Duration::milliseconds(200);
    let second_completed_at = second_started_at + Duration::milliseconds(80);
    let timeline = ProviderAttemptTimeline {
        attempts: vec![
            ProviderAttemptRecord {
                provider: "openai".into(),
                model_ref: "openai/test".into(),
                attempt: 1,
                max_attempts: 2,
                started_at: Some(started_at),
                completed_at: Some(first_completed_at),
                duration_ms: Some(120),
                failure_kind: Some("rate_limited".into()),
                disposition: Some("retryable".into()),
                outcome: ProviderAttemptOutcome::Retrying,
                advanced_to_fallback: false,
                backoff_ms: Some(200),
                backoff_source: Some("server_retry_after".into()),
                token_usage: None,
                cache_usage: None,
                normalized_token_usage: None,
                provider_message_id: None,
                provider_request_id: Some("request-1".into()),
                provider_http_trace_id: Some("capture-1".into()),
                transport_diagnostics: None,
                transport_timeline: None,
                transport: None,
                served_service_tier: None,
            },
            ProviderAttemptRecord {
                provider: "openai".into(),
                model_ref: "openai/test".into(),
                attempt: 2,
                max_attempts: 2,
                started_at: Some(second_started_at),
                completed_at: Some(second_completed_at),
                duration_ms: Some(80),
                failure_kind: None,
                disposition: None,
                outcome: ProviderAttemptOutcome::Succeeded,
                advanced_to_fallback: false,
                backoff_ms: None,
                backoff_source: None,
                token_usage: Some(TokenUsage::new(13, 5)),
                cache_usage: Some(ProviderCacheUsage {
                    read_input_tokens: 8,
                    creation_input_tokens: 3,
                }),
                normalized_token_usage: None,
                provider_message_id: Some("message-2".into()),
                provider_request_id: Some("request-2".into()),
                provider_http_trace_id: Some("capture-2".into()),
                transport_diagnostics: None,
                transport_timeline: Some(ProviderTransportTimeline {
                    request_started_at: second_started_at,
                    response_headers_at: second_started_at + Duration::milliseconds(20),
                    response_body_completed_at: Some(
                        second_started_at + Duration::milliseconds(65),
                    ),
                    parse_completed_at: second_completed_at,
                    streaming: true,
                }),
                transport: None,
                served_service_tier: None,
            },
        ],
        requested_model_ref: "openai/test".into(),
        active_model_ref: Some("openai/test".into()),
        winning_model_ref: Some("openai/test".into()),
        pending_fallback_model_ref: None,
        pending_fallback_disposition: None,
        aggregated_token_usage: Some(TokenUsage::new(13, 5)),
    };
    let result = Ok((
        ProviderTurnResponse {
            normalized_token_usage: None,
            blocks: Vec::new(),
            stop_reason: Some("end_turn".into()),
            input_tokens: 13,
            output_tokens: 5,
            cache_usage: Some(ProviderCacheUsage {
                read_input_tokens: 8,
                creation_input_tokens: 3,
            }),
            provider_message_id: Some("message-2".into()),
            provider_request_id: Some("request-2".into()),
            request_diagnostics: None,
        },
        Some(timeline),
    ));

    record_provider_round_span(Some(&parent), "agent-1", 3, started_at, &result);

    let trace = recent_trace(&parent.trace_id).expect("provider trace");
    let round = trace
        .spans
        .iter()
        .find(|span| span.name == "holon.provider.round")
        .expect("round span");
    assert_eq!(
        round.parent_span_id.as_deref(),
        Some(parent.span_id.as_str())
    );
    assert_eq!(round.attributes.input_tokens, Some(13));
    assert_eq!(round.attributes.cache_read_input_tokens, Some(8));
    assert_eq!(
        round.attributes.provider_request_id.as_deref(),
        Some("request-2")
    );

    let attempts = trace
        .spans
        .iter()
        .filter(|span| span.name == "holon.provider.attempt")
        .collect::<Vec<_>>();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0].duration_us, 120_000);
    assert_eq!(attempts[0].status, TraceSpanStatus::Error);
    assert_eq!(
        attempts[0].attributes.failure_kind.as_deref(),
        Some("rate_limited")
    );
    assert_eq!(
        attempts[0].attributes.provider_http_trace_id.as_deref(),
        Some("capture-1")
    );
    assert_eq!(attempts[1].duration_us, 80_000);
    assert_eq!(attempts[1].attributes.output_tokens, Some(5));
    assert_eq!(
        attempts[1].attributes.provider_message_id.as_deref(),
        Some("message-2")
    );

    let transport_span = |name: &str| {
        trace
            .spans
            .iter()
            .find(|span| span.name == name)
            .unwrap_or_else(|| panic!("missing {name} span"))
    };
    let http = transport_span("holon.provider.http");
    assert_eq!(http.parent_span_id, Some(attempts[1].span_id.clone()));
    assert_eq!(http.started_at, second_started_at);
    assert_eq!(http.duration_us, 20_000);
    assert_eq!(
        http.attributes.provider_http_trace_id.as_deref(),
        Some("capture-2")
    );
    let headers = transport_span("holon.provider.response_headers");
    assert_eq!(headers.parent_span_id, Some(attempts[1].span_id.clone()));
    assert_eq!(
        headers.started_at,
        second_started_at + Duration::milliseconds(20)
    );
    assert_eq!(headers.duration_us, 0);
    let stream = transport_span("holon.provider.stream");
    assert_eq!(stream.parent_span_id, Some(attempts[1].span_id.clone()));
    assert_eq!(stream.duration_us, 45_000);
    let parse = transport_span("holon.provider.parse");
    assert_eq!(parse.parent_span_id, Some(attempts[1].span_id.clone()));
    assert_eq!(
        parse.started_at,
        second_started_at + Duration::milliseconds(65)
    );
    assert_eq!(parse.duration_us, 15_000);

    let backoff = trace
        .spans
        .iter()
        .find(|span| span.name == "holon.provider.retry_backoff")
        .expect("backoff span");
    assert_eq!(backoff.parent_span_id, Some(attempts[0].span_id.clone()));
    assert_eq!(backoff.started_at, first_completed_at);
    assert_eq!(backoff.duration_us, 200_000);
    assert_eq!(
        backoff.attributes.backoff_source.as_deref(),
        Some("server_retry_after")
    );
}

#[test]
fn usage_attempt_records_keep_endpoints_and_missing_usage() {
    let started_at = Utc::now() - Duration::seconds(1);
    let timeline = ProviderAttemptTimeline {
        attempts: vec![
            ProviderAttemptRecord {
                provider: "opencode-go".into(),
                model_ref: "opencode-go@default/kimi-k2".into(),
                transport: Some("openai_chat".into()),
                served_service_tier: None,
                attempt: 1,
                max_attempts: 2,
                started_at: Some(started_at),
                completed_at: Some(started_at),
                duration_ms: Some(40),
                failure_kind: Some("server_error".into()),
                disposition: Some("retryable".into()),
                outcome: ProviderAttemptOutcome::Retrying,
                advanced_to_fallback: false,
                backoff_ms: None,
                backoff_source: None,
                token_usage: None,
                cache_usage: None,
                normalized_token_usage: None,
                provider_message_id: None,
                provider_request_id: Some("request-1".into()),
                provider_http_trace_id: None,
                transport_diagnostics: None,
                transport_timeline: None,
            },
            ProviderAttemptRecord {
                provider: "opencode-go".into(),
                model_ref: "opencode-go@messages/kimi-k2".into(),
                transport: Some("openai_chat".into()),
                served_service_tier: Some("priority".into()),
                attempt: 2,
                max_attempts: 2,
                started_at: Some(started_at),
                completed_at: Some(started_at),
                duration_ms: Some(50),
                failure_kind: None,
                disposition: None,
                outcome: ProviderAttemptOutcome::Succeeded,
                advanced_to_fallback: true,
                backoff_ms: None,
                backoff_source: None,
                token_usage: Some(TokenUsage::new(150, 5)),
                cache_usage: None,
                normalized_token_usage: Some(
                    crate::provider::AttemptTokenUsage::from_inclusive_input(100, 10, 0, 5, None),
                ),
                provider_message_id: Some("message-2".into()),
                provider_request_id: Some("request-2".into()),
                provider_http_trace_id: None,
                transport_diagnostics: None,
                transport_timeline: None,
            },
        ],
        requested_model_ref: "opencode-go@default/kimi-k2".into(),
        active_model_ref: None,
        winning_model_ref: None,
        pending_fallback_model_ref: None,
        pending_fallback_disposition: None,
        aggregated_token_usage: None,
    };

    let records = super::usage_attempt_records(
        "agent-1",
        Some("turn-1"),
        Some("work-1"),
        0,
        None,
        &timeline,
    );
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].endpoint, "default");
    assert_eq!(records[1].endpoint, "messages");
    assert_eq!(
        records[0].outcome,
        crate::runtime_db::usage::UsageAttemptOutcome::FailedRetryable
    );
    assert_eq!(
        records[1].outcome,
        crate::runtime_db::usage::UsageAttemptOutcome::Success
    );
    assert_eq!(records[0].failure_category.as_deref(), Some("server_error"));
    assert!(records[0].token_usage.is_none());
    assert_eq!(records[0].transport.as_deref(), Some("openai_chat"));
    assert_eq!(records[1].service_tier.as_deref(), Some("priority"));
    let usage = records[1].token_usage.expect("normalized attempt usage");
    assert_eq!(usage.uncached_input_tokens, 90);
    assert_eq!(usage.cache_read_tokens, 10);
    assert_eq!(usage.output_tokens, 5);
    // An unsampled trace never suppresses a ledger row.
    assert!(records[1].trace_id.is_none());
    assert_eq!(records[1].round_index, Some(0));
    assert_eq!(records[1].attempt_index, 2);
    // Attempt ids come from the attempt itself, so re-reporting the same
    // attempts from another round of the turn is an ignored duplicate.
    let repeated = super::usage_attempt_records(
        "agent-1",
        Some("turn-1"),
        Some("work-1"),
        3,
        None,
        &timeline,
    );
    let ids = |records: &[crate::runtime_db::usage::UsageAttemptRecord]| {
        records
            .iter()
            .map(|record| record.attempt_id.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&records), ids(&repeated));
    assert_ne!(records[0].attempt_id, records[1].attempt_id);
}

#[test]
fn usage_attempt_ids_survive_reselection_merge() {
    let started_at = Utc::now() - Duration::seconds(1);
    let attempt = |index: usize, model_ref: &str, offset_ms: i64| ProviderAttemptRecord {
        provider: "opencode-go".into(),
        model_ref: model_ref.into(),
        transport: Some("openai_chat".into()),
        served_service_tier: None,
        attempt: index,
        max_attempts: 3,
        started_at: Some(started_at + Duration::milliseconds(offset_ms)),
        completed_at: Some(started_at + Duration::milliseconds(offset_ms + 5)),
        duration_ms: Some(5),
        failure_kind: Some("server_error".into()),
        disposition: Some("retryable".into()),
        outcome: ProviderAttemptOutcome::Retrying,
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
    };
    let carried = ProviderAttemptTimeline {
        attempts: vec![attempt(1, "opencode-go@default/kimi-k2", 0)],
        requested_model_ref: "opencode-go@default/kimi-k2".into(),
        active_model_ref: None,
        winning_model_ref: None,
        pending_fallback_model_ref: None,
        pending_fallback_disposition: None,
        aggregated_token_usage: None,
    };
    // The terminal timeline of a reselection round merges the carried
    // attempts in front of its own, which is the shape that used to be
    // recorded twice (once before the reselection, once at the end).
    let merged = ProviderAttemptTimeline {
        attempts: vec![
            carried.attempts[0].clone(),
            attempt(1, "opencode-go@messages/kimi-k2", 100),
        ],
        ..carried.clone()
    };

    let first = super::usage_attempt_records("agent-1", Some("turn-1"), None, 0, None, &carried);
    let second = super::usage_attempt_records("agent-1", Some("turn-1"), None, 1, None, &merged);
    let mut ids: Vec<&str> = second
        .iter()
        .map(|record| record.attempt_id.as_str())
        .collect();
    assert_eq!(ids.len(), 2);
    for record in &first {
        assert!(
            ids.contains(&record.attempt_id.as_str()),
            "carried attempt keeps its identity so the second write is ignored"
        );
    }
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 2, "distinct attempts keep distinct ids");
}

#[test]
fn terminal_usage_ledger_targets_record_each_attempt_once() {
    let timeline = ProviderAttemptTimeline {
        attempts: Vec::new(),
        requested_model_ref: "opencode-go@default/kimi-k2".into(),
        active_model_ref: None,
        winning_model_ref: None,
        pending_fallback_model_ref: None,
        pending_fallback_disposition: None,
        aggregated_token_usage: None,
    };

    // A provider failure already carries the merged round timeline, so the
    // carried attempts must not be recorded a second time.
    let failed: Result<(ProviderTurnResponse, Option<ProviderAttemptTimeline>)> =
        Err(crate::provider::provider_turn_error(
            "provider failed",
            timeline.clone(),
            anyhow::anyhow!("provider failed"),
        ));
    assert!(super::usage_ledger_terminal_timeline(&failed).is_some());
    assert!(!super::usage_ledger_carried_rows_are_unmerged(&failed));

    // An abort keeps the runtime's control-flow error and drops the merge,
    // so the carried attempts still need their rows.
    let aborted: Result<(ProviderTurnResponse, Option<ProviderAttemptTimeline>)> =
        Err(anyhow::Error::new(crate::runtime::CurrentRunAborted {
            run_id: "run-1".into(),
            reason: "operator stop".into(),
        }));
    assert!(super::usage_ledger_terminal_timeline(&aborted).is_none());
    assert!(super::usage_ledger_carried_rows_are_unmerged(&aborted));
}

#[test]
fn provider_attempt_spans_keep_route_transport_and_served_tier_attribution() {
    let parent = TraceContext::new_root(true);
    let started_at = Utc::now() - Duration::seconds(1);
    let first_completed_at = started_at + Duration::milliseconds(40);
    let second_started_at = first_completed_at + Duration::milliseconds(10);
    let second_completed_at = second_started_at + Duration::milliseconds(50);
    let timeline = ProviderAttemptTimeline {
        attempts: vec![
            ProviderAttemptRecord {
                provider: "opencode-go".into(),
                model_ref: "opencode-go@default/kimi-k2".into(),
                attempt: 1,
                max_attempts: 2,
                started_at: Some(started_at),
                completed_at: Some(first_completed_at),
                duration_ms: Some(40),
                failure_kind: Some("server_error".into()),
                disposition: Some("retryable".into()),
                outcome: ProviderAttemptOutcome::Retrying,
                advanced_to_fallback: false,
                backoff_ms: None,
                backoff_source: None,
                token_usage: Some(TokenUsage::new(120, 0)),
                cache_usage: Some(ProviderCacheUsage {
                    read_input_tokens: 20,
                    creation_input_tokens: 0,
                }),
                normalized_token_usage: None,
                provider_message_id: None,
                provider_request_id: Some("request-1".into()),
                provider_http_trace_id: None,
                transport_diagnostics: None,
                transport_timeline: None,
                transport: Some("openai_chat".into()),
                served_service_tier: None,
            },
            ProviderAttemptRecord {
                provider: "opencode-go".into(),
                model_ref: "opencode-go@messages/kimi-k2".into(),
                attempt: 2,
                max_attempts: 2,
                started_at: Some(second_started_at),
                completed_at: Some(second_completed_at),
                duration_ms: Some(50),
                failure_kind: None,
                disposition: None,
                outcome: ProviderAttemptOutcome::Succeeded,
                advanced_to_fallback: true,
                backoff_ms: None,
                backoff_source: None,
                token_usage: Some(TokenUsage::new(150, 5)),
                cache_usage: Some(ProviderCacheUsage {
                    read_input_tokens: 20,
                    creation_input_tokens: 0,
                }),
                normalized_token_usage: None,
                provider_message_id: Some("message-2".into()),
                provider_request_id: Some("request-2".into()),
                provider_http_trace_id: None,
                transport_diagnostics: None,
                transport_timeline: None,
                transport: Some("openai_chat".into()),
                served_service_tier: Some("priority".into()),
            },
        ],
        requested_model_ref: "opencode-go@default/kimi-k2".into(),
        active_model_ref: Some("opencode-go@messages/kimi-k2".into()),
        winning_model_ref: Some("opencode-go@messages/kimi-k2".into()),
        pending_fallback_model_ref: Some("opencode-go@messages/kimi-k2".into()),
        pending_fallback_disposition: None,
        aggregated_token_usage: Some(TokenUsage::new(150, 5)),
    };
    let result = Ok((
        ProviderTurnResponse {
            normalized_token_usage: None,
            blocks: Vec::new(),
            stop_reason: Some("end_turn".into()),
            input_tokens: 150,
            output_tokens: 5,
            cache_usage: Some(ProviderCacheUsage {
                read_input_tokens: 20,
                creation_input_tokens: 0,
            }),
            provider_message_id: Some("message-2".into()),
            provider_request_id: Some("request-2".into()),
            request_diagnostics: None,
        },
        Some(timeline),
    ));

    record_provider_round_span(Some(&parent), "agent-1", 1, started_at, &result);

    let trace = recent_trace(&parent.trace_id).expect("provider trace");
    let attempts = trace
        .spans
        .iter()
        .filter(|span| span.name == "holon.provider.attempt")
        .collect::<Vec<_>>();
    assert_eq!(attempts.len(), 2);

    let failed = &attempts[0].attributes;
    assert_eq!(failed.provider.as_deref(), Some("opencode-go"));
    assert_eq!(
        failed.model_ref.as_deref(),
        Some("opencode-go@default/kimi-k2")
    );
    assert_eq!(failed.provider_endpoint.as_deref(), Some("default"));
    assert_eq!(failed.transport.as_deref(), Some("openai_chat"));
    assert!(failed.served_service_tier.is_none());

    // Same provider family, different endpoint: `provider` stays identical
    // and only `provider_endpoint` separates the two billing routes.
    let succeeded = &attempts[1].attributes;
    assert_eq!(succeeded.provider.as_deref(), Some("opencode-go"));
    assert_eq!(succeeded.provider_endpoint.as_deref(), Some("messages"));
    assert_eq!(succeeded.transport.as_deref(), Some("openai_chat"));
    assert_eq!(succeeded.served_service_tier.as_deref(), Some("priority"));
}
