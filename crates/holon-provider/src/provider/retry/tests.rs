use reqwest::StatusCode;
use std::time::Duration;

use super::{
    classify_provider_error, classify_status_error_with_trace, provider_fallback_disposition,
    provider_retry_delay, set_provider_transport_quota_identity, ProviderFailureKind,
    ProviderRetryDelay, ProviderRetryDelaySource, ProviderTransportError,
};
use crate::provider::{ProviderFallbackDisposition, ProviderQuotaIdentity};

#[test]
fn network_failures_defer_fallback_but_other_failures_remain_immediate() {
    assert_eq!(
        provider_fallback_disposition(ProviderFailureKind::Timeout),
        ProviderFallbackDisposition::Deferred
    );
    assert_eq!(
        provider_fallback_disposition(ProviderFailureKind::Connection),
        ProviderFallbackDisposition::Deferred
    );
    assert_eq!(
        provider_fallback_disposition(ProviderFailureKind::ServerError),
        ProviderFallbackDisposition::Immediate
    );
    assert_eq!(
        provider_fallback_disposition(ProviderFailureKind::RateLimited),
        ProviderFallbackDisposition::Deferred
    );
}

fn retry_after_headers(value: &str) -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::RETRY_AFTER,
        reqwest::header::HeaderValue::from_str(value).expect("valid header value"),
    );
    headers
}

#[test]
fn parse_retry_after_accepts_delta_date_and_case_insensitive_header() {
    use reqwest::header::{HeaderMap, HeaderName, HeaderValue, RETRY_AFTER};

    let future = (chrono::Utc::now() + chrono::Duration::seconds(30)).to_rfc2822();
    for (case, name, value, min_secs, max_secs) in [
        ("delta_seconds", RETRY_AFTER, "13", 13, 13),
        ("future_http_date", RETRY_AFTER, future.as_str(), 21, 30),
        (
            "mixed_case_header",
            HeaderName::from_bytes(b"Retry-After").unwrap(),
            "5",
            5,
            5,
        ),
        (
            "35_day_maximum",
            RETRY_AFTER,
            "3024000",
            3_024_000,
            3_024_000,
        ),
    ] {
        let mut headers = HeaderMap::new();
        headers.insert(
            name,
            HeaderValue::from_str(value).unwrap_or_else(|error| panic!("case={case}: {error}")),
        );
        let hint = super::parse_retry_after(&headers)
            .unwrap_or_else(|| panic!("case={case}: missing retry hint"));
        assert!(
            (Duration::from_secs(min_secs)..=Duration::from_secs(max_secs)).contains(&hint.delay),
            "case={case}: {:?}",
            hint.delay
        );
    }
}

fn bigmodel_status_error(
    code: &str,
    model_ref: &str,
    url: &str,
    retry_after: Option<super::ProviderRetryAfter>,
) -> anyhow::Error {
    // Constructed from https://docs.bigmodel.cn/cn/api/api-code, not a captured response.
    let body = serde_json::json!({
        "error": {
            "code": code,
            "message": "quota reset: 2026-11-01 00:00:00"
        }
    });
    classify_status_error_with_trace(
        "BigModel request failed",
        "response_status",
        Some("bigmodel"),
        Some(model_ref),
        Some(url),
        StatusCode::TOO_MANY_REQUESTS,
        body.to_string(),
        None,
        retry_after,
    )
}

#[test]
fn bigmodel_1310_is_hard_quota_for_builtin_endpoint_and_profile() {
    for model_ref in ["bigmodel@default/glm-5.2", "bigmodel/glm-5.2"] {
        let error = bigmodel_status_error(
            "1310",
            model_ref,
            "https://open.bigmodel.cn/api/anthropic/v1/messages",
            None,
        );
        let transport = error.downcast_ref::<ProviderTransportError>().unwrap();
        assert_eq!(
            transport.classification.kind,
            ProviderFailureKind::RateLimited
        );
        assert_eq!(
            transport.classification.disposition,
            super::RetryDisposition::Retryable
        );
        let throttle = transport
            .diagnostics
            .as_ref()
            .unwrap()
            .throttle
            .as_ref()
            .unwrap();
        assert_eq!(
            throttle.kind,
            crate::provider::ProviderThrottleKind::HardQuota
        );
        assert_eq!(
            throttle.reason,
            crate::provider::ProviderThrottleReason::BigmodelWeeklyMonthlyQuota
        );
        // The timezone-less reset in the constructed body is deliberately ignored.
        assert_eq!(throttle.not_before, None);
        assert_eq!(throttle.hint_source, None);
    }
}

#[test]
fn hard_quota_decoder_rejects_custom_same_name_endpoints_and_profiles() {
    for (model_ref, url) in [
        (
            "bigmodel@default/glm-5.2",
            "https://custom.example/api/anthropic/v1/messages",
        ),
        (
            "bigmodel@custom/glm-5.2",
            "https://open.bigmodel.cn/api/anthropic/v1/messages",
        ),
        (
            "other@default/glm-5.2",
            "https://open.bigmodel.cn/api/anthropic/v1/messages",
        ),
        (
            "bigmodel@default/glm-5.2",
            "https://open.bigmodel.cn.evil.example/api/anthropic/v1/messages",
        ),
        (
            "bigmodel@default/glm-5.2",
            "http://open.bigmodel.cn/api/anthropic/v1/messages",
        ),
        (
            "bigmodel@default/glm-5.2",
            "https://open.bigmodel.cn:8443/api/anthropic/v1/messages",
        ),
        (
            "bigmodel@default/glm-5.2",
            "https://open.bigmodel.cn/api/paas/v4/chat/completions",
        ),
        (
            "bigmodel@default/glm-5.2",
            "https://open.bigmodel.cn/api/coding/paas/v4/chat/completions",
        ),
        (
            "bigmodel@default/glm-5.2",
            "https://user@open.bigmodel.cn/api/anthropic/v1/messages",
        ),
        (
            "bigmodel@default/glm-5.2",
            "https://open.bigmodel.cn/api/anthropic/v1/messages?custom=1",
        ),
    ] {
        let error = bigmodel_status_error("1310", model_ref, url, None);
        let throttle = crate::provider::provider_transport_diagnostics(&error)
            .unwrap()
            .throttle
            .as_ref()
            .unwrap();
        assert_eq!(
            throttle.kind,
            crate::provider::ProviderThrottleKind::Transient,
            "{model_ref} {url}"
        );
    }
}

#[test]
fn bigmodel_1302_and_unknown_business_codes_remain_transient() {
    for code in ["1302", "1308", "1309", "1311", "unknown", "1310 quota"] {
        let error = bigmodel_status_error(
            code,
            "bigmodel@default/glm-5.2",
            "https://open.bigmodel.cn/api/anthropic/v1/messages",
            None,
        );
        let throttle = crate::provider::provider_transport_diagnostics(&error)
            .unwrap()
            .throttle
            .as_ref()
            .unwrap();
        assert_eq!(
            throttle.kind,
            crate::provider::ProviderThrottleKind::Transient,
            "{code}"
        );
        assert_eq!(
            throttle.reason,
            crate::provider::ProviderThrottleReason::RateLimited
        );
    }
}

#[test]
fn hard_quota_decoder_requires_documented_error_envelope_and_provider() {
    for (provider, body) in [
        ("bigmodel", r#"{"code":"1310","message":"quota exhausted"}"#),
        (
            "bigmodel",
            r#"{"error":{"code":1310,"message":"quota exhausted"}}"#,
        ),
        (
            "bigmodel",
            r#"{"error":{"message":"1310 quota exhausted"}}"#,
        ),
        (
            "other",
            r#"{"error":{"code":"1310","message":"quota exhausted"}}"#,
        ),
    ] {
        let error = classify_status_error_with_trace(
            "request failed",
            "response_status",
            Some(provider),
            Some("bigmodel@default/glm-5.2"),
            Some("https://open.bigmodel.cn/api/anthropic/v1/messages"),
            StatusCode::TOO_MANY_REQUESTS,
            body.into(),
            None,
            None,
        );
        assert_eq!(
            crate::provider::provider_transport_diagnostics(&error)
                .unwrap()
                .throttle
                .as_ref()
                .unwrap()
                .kind,
            crate::provider::ProviderThrottleKind::Transient
        );
    }
}

#[test]
fn long_delta_and_http_date_preserve_observed_utc_deadline_through_serde() {
    let observed_at = chrono::DateTime::parse_from_rfc3339("2026-10-24T17:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let expected = observed_at + chrono::Duration::hours(48);
    for raw in [
        "172800".to_string(),
        expected
            .with_timezone(&chrono::FixedOffset::east_opt(8 * 3600).unwrap())
            .to_rfc2822(),
    ] {
        let hint = super::parse_retry_after_at(&retry_after_headers(&raw), observed_at).unwrap();
        assert_eq!(hint.observed_at, observed_at);
        assert_eq!(hint.not_before, expected);
        let error = bigmodel_status_error(
            "1310",
            "bigmodel@default/glm-5.2",
            "https://open.bigmodel.cn/api/anthropic/v1/messages",
            Some(hint),
        );
        let diagnostics = crate::provider::provider_transport_diagnostics(&error).unwrap();
        let encoded = serde_json::to_value(diagnostics).unwrap();
        assert_eq!(encoded["retry_after_not_before"], "2026-10-26T17:00:00Z");
        assert_eq!(encoded["throttle"]["not_before"], "2026-10-26T17:00:00Z");
        let decoded: crate::provider::ProviderTransportDiagnostics =
            serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded.retry_after_not_before, Some(expected));
        let throttle = decoded.throttle.unwrap();
        assert_eq!(throttle.observed_at, observed_at);
        assert_eq!(throttle.not_before, Some(expected));
        assert_eq!(
            throttle.hint_source,
            Some(crate::provider::ProviderThrottleHintSource::RetryAfter)
        );
    }
    let too_late = observed_at + chrono::Duration::days(35) + chrono::Duration::seconds(1);
    assert_eq!(
        super::parse_retry_after_at(&retry_after_headers(&too_late.to_rfc2822()), observed_at),
        None
    );
}

#[test]
fn server_error_retry_after_deadlines_round_trip_without_quota_throttle() {
    let observed_at = chrono::DateTime::parse_from_rfc3339("2026-10-24T17:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    let expected = observed_at + chrono::Duration::hours(1);
    for raw in ["3600", "Sun, 25 Oct 2026 02:00:00 +0800"] {
        let hint = super::parse_retry_after_at(&retry_after_headers(raw), observed_at).unwrap();
        for status in [
            StatusCode::INTERNAL_SERVER_ERROR,
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::GATEWAY_TIMEOUT,
        ] {
            let error = classify_status_error_with_trace(
                "request failed",
                "response_status",
                Some("openai"),
                Some("openai/gpt-test"),
                Some("https://example.test/v1/responses"),
                status,
                "temporarily unavailable".into(),
                None,
                Some(hint),
            );
            let transport = error.downcast_ref::<ProviderTransportError>().unwrap();
            assert_eq!(
                transport.classification.kind,
                ProviderFailureKind::ServerError
            );
            assert_eq!(
                transport.classification.disposition,
                super::RetryDisposition::Retryable
            );
            assert_eq!(transport.retry_after, Some(Duration::from_secs(3600)));
            let diagnostics = transport.diagnostics.as_ref().unwrap();
            assert_eq!(diagnostics.retry_after_not_before, Some(expected));
            assert_eq!(diagnostics.throttle, None);
            let encoded = serde_json::to_value(diagnostics).unwrap();
            assert_eq!(encoded["retry_after_not_before"], "2026-10-24T18:00:00Z");
            assert!(encoded.get("throttle").is_none());
            let decoded: crate::provider::ProviderTransportDiagnostics =
                serde_json::from_value(encoded).unwrap();
            assert_eq!(decoded, *diagnostics);
        }
    }
}

#[test]
fn missing_or_invalid_retry_after_hints_do_not_create_server_deadlines() {
    let observed_at = chrono::DateTime::parse_from_rfc3339("2026-10-24T17:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc);
    for raw in [
        None,
        Some(""),
        Some(" "),
        Some("soon"),
        Some("0"),
        Some("-1"),
        Some("+1"),
        Some("3024001"),
        Some("18446744073709551615"),
        Some("2026-10-24 18:00:00"),
        Some("Sat, 24 Oct 2026 16:59:59 GMT"),
        Some("Sun, 29 Nov 2026 17:00:00 GMT"),
    ] {
        let headers = raw.map(retry_after_headers).unwrap_or_default();
        let hint = super::parse_retry_after_at(&headers, observed_at);
        assert_eq!(hint, None, "{raw:?}");
        for status in [
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::SERVICE_UNAVAILABLE,
        ] {
            let error = classify_status_error_with_trace(
                "request failed",
                "response_status",
                Some("openai"),
                None,
                None,
                status,
                "quota resets at 2026-10-24T18:00:00Z; Retry-After: 3600".into(),
                None,
                hint,
            );
            let transport = error.downcast_ref::<ProviderTransportError>().unwrap();
            assert_eq!(transport.retry_after, None);
            let diagnostics = transport.diagnostics.as_ref().unwrap();
            assert_eq!(diagnostics.retry_after_not_before, None);
            assert!(serde_json::to_value(diagnostics)
                .unwrap()
                .get("retry_after_not_before")
                .is_none());
            if let Some(throttle) = diagnostics.throttle.as_ref() {
                assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
                assert_eq!(
                    throttle.kind,
                    crate::provider::ProviderThrottleKind::Transient
                );
                assert_eq!(throttle.not_before, None);
                assert_eq!(throttle.hint_source, None);
            } else {
                assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
            }
        }
    }
}

#[test]
fn old_transport_diagnostics_deserialize_without_retry_metadata() {
    let decoded: crate::provider::ProviderTransportDiagnostics =
        serde_json::from_value(serde_json::json!({"stage": "response_status"})).unwrap();
    assert_eq!(decoded.throttle, None);
    assert_eq!(decoded.retry_after_not_before, None);
    let encoded = serde_json::to_value(decoded).unwrap();
    assert!(encoded.get("throttle").is_none());
    assert!(encoded.get("retry_after_not_before").is_none());
}

#[test]
fn provider_retry_delay_policy_cases() {
    use ProviderFailureKind::{RateLimited, ServerError, Timeout};
    use ProviderRetryDelaySource::{
        ComputedBackoff, ServerErrorExponentialBackoff, ServerRetryAfter,
    };

    let wait = |ms, source| ProviderRetryDelay::Wait {
        backoff: Duration::from_millis(ms),
        source,
    };
    let seed = super::provider_retry_jitter_seed("openai", "gpt-5.4");
    for (case, attempt, kind, hint_ms, jitter, expected) in [
        (
            "rate_limit_hint_within_cap",
            1,
            RateLimited,
            Some(5_000),
            0,
            wait(5_000, ServerRetryAfter),
        ),
        (
            "rate_limit_hint_keeps_computed_floor",
            2,
            RateLimited,
            Some(50),
            0,
            wait(400, ServerRetryAfter),
        ),
        (
            "rate_limit_hint_over_request_wait_cap",
            1,
            RateLimited,
            Some(45_000),
            0,
            ProviderRetryDelay::SkipToFallback,
        ),
        (
            "rate_limit_no_hint",
            1,
            RateLimited,
            None,
            0,
            wait(200, ComputedBackoff),
        ),
        (
            "server_hint_extends_backoff",
            1,
            ServerError,
            Some(5_000),
            seed,
            wait(5_000, ServerRetryAfter),
        ),
        (
            "server_backoff_cap",
            usize::MAX,
            ServerError,
            None,
            seed,
            wait(
                super::PROVIDER_RETRY_SERVER_HINT_CAP_MS,
                ServerErrorExponentialBackoff,
            ),
        ),
        (
            "timeout_ignores_hint",
            1,
            Timeout,
            Some(5_000),
            0,
            wait(200, ComputedBackoff),
        ),
    ] {
        assert_eq!(
            provider_retry_delay(attempt, kind, hint_ms.map(Duration::from_millis), jitter),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn server_error_without_hint_uses_stable_exponential_backoff_with_jitter() {
    let seed = super::provider_retry_jitter_seed("openai", "gpt-5.4");
    let first = provider_retry_delay(1, ProviderFailureKind::ServerError, None, seed);
    let second = provider_retry_delay(2, ProviderFailureKind::ServerError, None, seed);
    let backoff = |delay| match delay {
        ProviderRetryDelay::Wait { backoff, .. } => backoff,
        ProviderRetryDelay::SkipToFallback => panic!("expected retry wait"),
    };

    assert_eq!(
        first,
        provider_retry_delay(1, ProviderFailureKind::ServerError, None, seed)
    );
    assert_eq!(
        first,
        ProviderRetryDelay::Wait {
            backoff: backoff(first),
            source: ProviderRetryDelaySource::ServerErrorExponentialBackoff
        }
    );
    assert_eq!(
        second,
        ProviderRetryDelay::Wait {
            backoff: backoff(second),
            source: ProviderRetryDelaySource::ServerErrorExponentialBackoff
        }
    );
    assert!((Duration::from_secs(2)..=Duration::from_millis(2_500)).contains(&backoff(first)));
    assert!((Duration::from_secs(4)..=Duration::from_millis(5_000)).contains(&backoff(second)));
}

#[test]
fn payment_required_is_typed_fail_fast_even_with_deterministic_body() {
    for body in [
        r#"{"error":{"code":"personal-team-blocked:spending-limit","message":"You have reached your spending limit"}}"#,
        r#"{"error":{"code":"context_length_exceeded","message":"context length exceeded"}}"#,
    ] {
        let error = classify_status_error_with_trace(
            "request failed",
            "response_status",
            Some("xai"),
            Some("xai@default/grok-4.7"),
            Some("https://api.x.ai/v1/responses"),
            StatusCode::PAYMENT_REQUIRED,
            body.into(),
            None,
            super::ProviderRetryAfter::from_delay(Duration::from_secs(1800)),
        );
        let transport = error.downcast_ref::<ProviderTransportError>().unwrap();
        assert_eq!(
            transport.classification.kind,
            ProviderFailureKind::PaymentRequired
        );
        assert_eq!(
            transport.classification.disposition,
            super::RetryDisposition::FailFast
        );
        assert_eq!(transport.retry_after, Some(Duration::from_secs(1800)));
        assert!(transport.diagnostics.as_ref().unwrap().throttle.is_none());
        assert_eq!(
            provider_fallback_disposition(transport.classification.kind),
            super::ProviderFallbackDisposition::Deferred
        );
    }
}

#[test]
fn ordinary_client_errors_are_not_payment_failures() {
    for status in [400, 401, 403, 404, 422] {
        let error = classify_status_error_with_trace(
            "request failed",
            "response_status",
            Some("xai"),
            Some("xai@default/grok-4.7"),
            None,
            StatusCode::from_u16(status).unwrap(),
            r#"{"error":{"message":"request rejected"}}"#.into(),
            None,
            None,
        );
        let transport = error.downcast_ref::<ProviderTransportError>().unwrap();
        assert_eq!(
            transport.classification.kind,
            if matches!(status, 401 | 403) {
                ProviderFailureKind::AuthError
            } else {
                ProviderFailureKind::ContractError
            }
        );
    }
}

#[test]
fn only_explicit_tool_protocol_rejection_has_configuration_guidance() {
    for (case, body, rejected_tool) in [
        (
            "unsupported_tool",
            r#"{"error":{"code":"unsupported_tool","message":"tool protocol rejected"}}"#,
            true,
        ),
        (
            "ordinary_bad_request",
            r#"{"error":{"code":"invalid_request","message":"bad input"}}"#,
            false,
        ),
    ] {
        let error = classify_status_error_with_trace(
            "OpenAI request failed",
            "response_status",
            Some("openai"),
            Some("openai/gpt-5"),
            Some("https://example.test/v1/responses"),
            StatusCode::BAD_REQUEST,
            body.into(),
            None,
            None,
        );
        if rejected_tool {
            let classification = classify_provider_error(&error);
            assert_eq!(
                classification.kind,
                ProviderFailureKind::ContractError,
                "case={case}"
            );
            assert_eq!(
                classification.disposition,
                super::RetryDisposition::FailFast,
                "case={case}"
            );
        }
        assert_eq!(
            error
                .to_string()
                .contains("builtin_web_search configuration"),
            rejected_tool,
            "case={case}"
        );
    }
}

#[test]
fn rate_limit_diagnostics_carry_redacted_quota_identity_and_round_trip() {
    let identity = ProviderQuotaIdentity::exact("codex-account", "account-secret")
        .expect("non-empty account should produce an identity");
    let error = set_provider_transport_quota_identity(
        classify_status_error_with_trace(
            "OpenAI request failed",
            "response_status",
            Some("openai-codex"),
            Some("openai-codex/gpt-5.3-codex-spark"),
            Some("https://chatgpt.com/backend-api/codex/responses"),
            StatusCode::TOO_MANY_REQUESTS,
            r#"{"error":{"message":"rate limited"}}"#.into(),
            None,
            super::ProviderRetryAfter::from_delay(Duration::from_secs(5)),
        ),
        identity.clone(),
    );
    let transport = error
        .downcast_ref::<ProviderTransportError>()
        .expect("transport error");
    assert_eq!(
        transport.status,
        Some(StatusCode::TOO_MANY_REQUESTS.as_u16())
    );
    assert_eq!(
        transport.classification.kind,
        ProviderFailureKind::RateLimited
    );
    assert_eq!(transport.retry_after, Some(Duration::from_secs(5)));

    let diagnostics = transport
        .diagnostics
        .as_ref()
        .expect("rate limit should include transport diagnostics");
    assert_eq!(diagnostics.provider.as_deref(), Some("openai-codex"));
    assert_eq!(
        diagnostics.status,
        Some(StatusCode::TOO_MANY_REQUESTS.as_u16())
    );
    assert_eq!(diagnostics.quota_identity.as_ref(), Some(&identity));

    let encoded = serde_json::to_value(diagnostics).expect("diagnostics should serialize");
    assert_eq!(
        encoded["quota_identity"],
        serde_json::to_value(&identity).expect("identity should serialize")
    );
    assert!(!encoded.to_string().contains("account-secret"));

    let decoded: crate::provider::ProviderTransportDiagnostics =
        serde_json::from_value(encoded).expect("diagnostics should deserialize");
    assert_eq!(decoded, *diagnostics);
}

#[test]
fn rate_limit_status_wins_over_deterministic_marker() {
    let error = classify_status_error_with_trace(
        "Provider request failed",
        "response_status",
        Some("openai"),
        Some("openai/gpt-5.4"),
        Some("https://example.com/v1/chat/completions"),
        StatusCode::TOO_MANY_REQUESTS,
        "too many tokens per minute".into(),
        None,
        super::ProviderRetryAfter::from_delay(Duration::from_secs(5)),
    );
    let transport = error
        .downcast_ref::<ProviderTransportError>()
        .expect("transport error");
    assert_eq!(
        transport.classification.kind,
        ProviderFailureKind::RateLimited
    );
    assert_eq!(
        transport.classification.disposition,
        super::RetryDisposition::Retryable
    );
    assert_eq!(transport.retry_after, Some(Duration::from_secs(5)));
}

#[test]
fn http_400_context_overflow_normalizes_in_shared_status_classifier() {
    use crate::provider::{
        provider_error_code, provider_error_is_context_length_exceeded,
        provider_error_is_http_context_length_exceeded,
    };

    for (body, expected_code) in [
        (
            r#"{"error":{"code":"context_length_exceeded","message":"request rejected"}}"#,
            Some("context_length_exceeded"),
        ),
        (
            r#"{"error":{"type":"context_length_exceeded","message":"request rejected"}}"#,
            Some("context_length_exceeded"),
        ),
        (
            r#"{"error":{"type":"exceed_context_size_error","code":400,"message":"request rejected"}}"#,
            Some("context_length_exceeded"),
        ),
        (
            r#"{"code":"exceed_context_size_error","message":"request rejected"}"#,
            Some("context_length_exceeded"),
        ),
        (
            r#"{"error":{"code":"invalid_request_error","message":"The request exceeds the available context size."}}"#,
            Some("context_length_exceeded"),
        ),
        (
            "Context window exceeded by the requested tokens.",
            Some("context_length_exceeded"),
        ),
        (
            r#"{"error":{"code":"invalid_parameter","message":"Invalid value for available context size."}}"#,
            Some("invalid_parameter"),
        ),
        ("Too many tokens.", None),
        (
            r#"{"echoed_input":"The request exceeds the available context size."}"#,
            None,
        ),
    ] {
        let error = classify_status_error_with_trace(
            "request failed",
            "response_status",
            None,
            None,
            None,
            StatusCode::BAD_REQUEST,
            body.into(),
            None,
            None,
        );
        assert_eq!(provider_error_code(&error), expected_code, "{body}");
        assert_eq!(
            provider_error_is_context_length_exceeded(&error),
            expected_code == Some("context_length_exceeded"),
            "{body}"
        );
        assert_eq!(
            provider_error_is_http_context_length_exceeded(&error),
            expected_code == Some("context_length_exceeded"),
            "{body}"
        );
        let classification = classify_provider_error(&error);
        assert_eq!(classification.kind, ProviderFailureKind::ContractError);
        assert_eq!(
            classification.disposition,
            super::RetryDisposition::FailFast
        );
    }
}

#[test]
fn http_400_auth_stays_terminal_even_if_context_overflow_is_mentioned() {
    use crate::provider::{
        provider_error_code, provider_error_is_context_length_exceeded,
        provider_error_is_http_context_length_exceeded,
    };

    for (body, code) in [
        (
            r#"{"error":{"code":"invalid_api_key","message":"Request not authenticated; prompt is too long."}}"#,
            "invalid_api_key",
        ),
        (
            r#"{"error":{"type":"authentication_error","code":"context_length_exceeded"}}"#,
            "context_length_exceeded",
        ),
    ] {
        let error = classify_status_error_with_trace(
            "request failed",
            "response_status",
            None,
            None,
            None,
            StatusCode::BAD_REQUEST,
            body.into(),
            None,
            None,
        );
        let classification = classify_provider_error(&error);
        assert_eq!(
            classification.kind,
            ProviderFailureKind::AuthError,
            "{body}"
        );
        assert_eq!(
            classification.disposition,
            super::RetryDisposition::FailFast
        );
        assert_eq!(provider_error_code(&error), Some(code));
        assert_eq!(
            provider_error_is_context_length_exceeded(&error),
            code == "context_length_exceeded"
        );
        assert!(!provider_error_is_http_context_length_exceeded(&error));
    }
}

#[test]
fn http_400_quota_keeps_its_code_and_classification() {
    for status in [StatusCode::BAD_REQUEST, StatusCode::PAYLOAD_TOO_LARGE] {
        for code in [
            "insufficient_quota",
            "quota_exceeded",
            "rate_limit_exceeded",
            "billing_hard_limit_reached",
        ] {
            let error = classify_status_error_with_trace(
                "request failed",
                "response_status",
                None,
                None,
                None,
                status,
                serde_json::json!({"error": {"code": code, "message": "prompt is too long"}})
                    .to_string(),
                None,
                None,
            );
            assert_eq!(crate::provider::provider_error_code(&error), Some(code));
            assert_eq!(
                classify_provider_error(&error).kind,
                ProviderFailureKind::ContractError
            );
            assert!(
                !crate::provider::provider_error_is_http_context_length_exceeded(&error),
                "status={status} code={code}"
            );
        }
    }
}

#[test]
fn pre_stream_http_400_and_413_provider_context_overflow_positive_and_negative_samples() {
    use crate::provider::{
        provider_error_code, provider_error_is_context_length_exceeded,
        provider_error_is_http_context_length_exceeded,
    };

    // Sanitized positive samples: explicit input context overflow on HTTP 400 and 413.
    for (label, status, body) in [
        (
            "minimax_2013_without_standalone_code",
            StatusCode::BAD_REQUEST,
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"invalid params, context window exceeds limit (2013)"}}"#,
        ),
        (
            "deepseek_maximum_context_length_requested",
            StatusCode::BAD_REQUEST,
            r#"{"error":{"type":"invalid_request_error","message":"This model's maximum context length is 1048576 tokens. However, you requested 1100000 tokens (1091808 in the messages, 8192 in the completion). Please reduce the length of the messages or completion."}}"#,
        ),
        (
            "deepseek_maximum_context_length_messages_resulted",
            StatusCode::BAD_REQUEST,
            r#"{"error":{"type":"invalid_request_error","message":"This model's maximum context length is 131072 tokens. However, your messages resulted in 140000 tokens. Please reduce the length of the messages."}}"#,
        ),
        (
            "bigmodel_1210_with_explicit_combined_overflow_string_code",
            StatusCode::BAD_REQUEST,
            r#"{"error":{"code":"1210","message":"Input validation error: `inputs` tokens + `max_new_tokens` must be <= 16384"}}"#,
        ),
        (
            "bigmodel_1210_with_explicit_combined_overflow_numeric_code",
            StatusCode::BAD_REQUEST,
            r#"{"error":{"code":1210,"message":"Input validation error: `inputs` tokens + `max_new_tokens` must be <= 16384"}}"#,
        ),
        (
            "dashscope_range_with_explicit_upper_bound_exceeded_got",
            StatusCode::BAD_REQUEST,
            r#"{"error":{"code":"InvalidParameter","message":"Range of input length should be [1, 32768], got 40000"}}"#,
        ),
        (
            "dashscope_range_with_explicit_upper_bound_exceeded_current_length",
            StatusCode::BAD_REQUEST,
            r#"{"error":{"code":"InvalidParameter","message":"Range of input length should be [1, 32768], current length is 40000"}}"#,
        ),
        (
            "dashscope_explicit_input_length_exceeds_maximum",
            StatusCode::BAD_REQUEST,
            r#"{"error":{"code":"InvalidParameter","message":"Input length 40000 exceeds maximum length 32768"}}"#,
        ),
        (
            "http_413_explicit_prompt_too_long",
            StatusCode::PAYLOAD_TOO_LARGE,
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 250000 tokens > 200000 maximum"}}"#,
        ),
        (
            "http_413_explicit_code_context_length_exceeded",
            StatusCode::PAYLOAD_TOO_LARGE,
            r#"{"error":{"code":"context_length_exceeded","message":"Your input exceeds the context window of this model."}}"#,
        ),
    ] {
        let error = classify_status_error_with_trace(
            "request failed",
            "response_status",
            None,
            None,
            None,
            status,
            body.into(),
            None,
            None,
        );
        assert_eq!(
            provider_error_code(&error),
            Some("context_length_exceeded"),
            "positive case failed: {label}"
        );
        assert!(
            provider_error_is_context_length_exceeded(&error),
            "positive case failed: {label}"
        );
        assert!(
            provider_error_is_http_context_length_exceeded(&error),
            "positive case failed: {label}"
        );
        let classification = classify_provider_error(&error);
        assert_eq!(classification.kind, ProviderFailureKind::ContractError);
        assert_eq!(
            classification.disposition,
            super::RetryDisposition::FailFast
        );
    }

    // Negative counterexamples: ambiguous range, lower bound, bare error code,
    // bare 413 status, ordinary parameter, auth, quota, and echoed request text
    // must never normalize into context_length_exceeded.
    for (label, status, body) in [
        (
            "dashscope_ambiguous_range_without_actual_length",
            StatusCode::BAD_REQUEST,
            r#"{"error":{"code":"InvalidParameter","message":"Range of input length should be [1, 32768]"}}"#,
        ),
        (
            "dashscope_range_lower_bound_got_zero",
            StatusCode::BAD_REQUEST,
            r#"{"error":{"code":"InvalidParameter","message":"Range of input length should be [1, 32768], got 0"}}"#,
        ),
        (
            "dashscope_lower_bound_minimum_length",
            StatusCode::BAD_REQUEST,
            r#"{"error":{"code":"InvalidParameter","message":"Input length 0 is less than minimum length 1"}}"#,
        ),
        (
            "bigmodel_bare_1210_generic_message",
            StatusCode::BAD_REQUEST,
            r#"{"error":{"code":"1210","message":"API call parameter error"}}"#,
        ),
        (
            "bigmodel_bare_1210_without_message",
            StatusCode::BAD_REQUEST,
            r#"{"error":{"code":"1210"}}"#,
        ),
        (
            "minimax_bare_2013_without_overflow_phrase",
            StatusCode::BAD_REQUEST,
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"invalid params (2013)"}}"#,
        ),
        (
            "bare_numeric_code_2013",
            StatusCode::BAD_REQUEST,
            r#"{"error":{"code":"2013","message":"invalid params"}}"#,
        ),
        (
            "ordinary_parameter_max_new_tokens_only",
            StatusCode::BAD_REQUEST,
            r#"{"error":{"code":"1210","message":"Input validation error: `max_new_tokens` must be <= 4096"}}"#,
        ),
        (
            "ordinary_parameter_lower_bound_inputs_tokens",
            StatusCode::BAD_REQUEST,
            r#"{"error":{"code":"1210","message":"Input validation error: `inputs` tokens must be >= 1"}}"#,
        ),
        (
            "deepseek_context_length_mentioned_with_zero_requested",
            StatusCode::BAD_REQUEST,
            r#"{"error":{"type":"invalid_request_error","message":"This model's maximum context length is 128000 tokens. However, you requested 0 tokens."}}"#,
        ),
        (
            "deepseek_context_length_mentioned_with_ordinary_param_error",
            StatusCode::BAD_REQUEST,
            r#"{"error":{"type":"invalid_request_error","message":"This model's maximum context length is 128000 tokens. Invalid parameter temperature."}}"#,
        ),
        (
            "bare_http_413_json_payload_too_large",
            StatusCode::PAYLOAD_TOO_LARGE,
            r#"{"error":{"message":"Request Entity Too Large"}}"#,
        ),
        (
            "bare_http_413_plain_text_payload_too_large",
            StatusCode::PAYLOAD_TOO_LARGE,
            "413 Payload Too Large",
        ),
        (
            "http_413_auth_error_mentioning_overflow",
            StatusCode::PAYLOAD_TOO_LARGE,
            r#"{"error":{"code":"invalid_api_key","message":"Request not authenticated; prompt is too long."}}"#,
        ),
        (
            "http_400_request_echo_non_error_field",
            StatusCode::BAD_REQUEST,
            r#"{"echoed_input":"invalid params, context window exceeds limit (2013)"}"#,
        ),
        (
            "http_400_request_echo_double_quoted_in_message",
            StatusCode::BAD_REQUEST,
            r#"{"error":{"code":"invalid_request_error","message":"Invalid value \"prompt is too long\" for parameter query"}}"#,
        ),
        (
            "http_400_request_echo_single_quoted_in_message",
            StatusCode::BAD_REQUEST,
            r#"{"error":{"code":"invalid_request_error","message":"Unknown field 'context window exceeds limit (2013)'"}}"#,
        ),
    ] {
        let error = classify_status_error_with_trace(
            "request failed",
            "response_status",
            None,
            None,
            None,
            status,
            body.into(),
            None,
            None,
        );
        assert_ne!(
            provider_error_code(&error),
            Some("context_length_exceeded"),
            "negative case must not normalize: {label}"
        );
        assert!(
            !provider_error_is_context_length_exceeded(&error),
            "negative case must not normalize: {label}"
        );
        assert!(
            !provider_error_is_http_context_length_exceeded(&error),
            "negative case must not trigger HTTP context retry: {label}"
        );
    }
}

#[test]
fn server_error_classifies_deterministic_bodies_before_retrying() {
    use super::RetryDisposition::{FailFast, Retryable};
    use ProviderFailureKind::{ContractError, ServerError};

    for (case, message, body, kind, disposition) in [
        (
            "context_overflow",
            "Ollama request failed",
            "context length exceeded: prompt is too long",
            ContractError,
            FailFast,
        ),
        (
            "missing_user_query",
            "Ollama request failed",
            "no user query found in messages",
            ContractError,
            FailFast,
        ),
        (
            "transient",
            "Provider request failed",
            "temporary upstream failure",
            ServerError,
            Retryable,
        ),
    ] {
        let error = classify_status_error_with_trace(
            message,
            "response_status",
            Some("ollama"),
            Some("ollama/qwen3.8:latest"),
            Some("http://localhost:11434/v1/chat/completions"),
            StatusCode::INTERNAL_SERVER_ERROR,
            body.into(),
            None,
            None,
        );
        let classification = classify_provider_error(&error);
        assert_eq!(classification.kind, kind, "case={case}");
        assert_eq!(classification.disposition, disposition, "case={case}");
    }
}

#[test]
fn transport_url_sanitizer_removes_credentials_query_and_fragment() {
    assert_eq!(
        super::sanitize_transport_url(
            "https://user:secret@example.com/v1/responses?api_key=token#frag"
        ),
        "https://example.com/v1/responses"
    );
}

#[test]
fn status_error_display_preserves_safe_upstream_detail_without_secrets() {
    let error = classify_status_error_with_trace(
            "OpenAI compact request failed",
            "response_status",
            Some("openai"),
            Some("openai/gpt-5.4"),
            Some("https://api.openai.com/v1/responses/compact"),
            StatusCode::NOT_FOUND,
            r#"{"error":{"message":"Items are not persisted when `store` is set to false","access_token":"short-secret"}}"#.into(),
            None,
            None,
        );

    assert_eq!(
            error.to_string(),
            "OpenAI compact request failed with status 404 Not Found: message=Items are not persisted when `store` is set to false"
        );
    assert!(!error.to_string().contains("short-secret"));
    assert_eq!(
        error
            .downcast_ref::<ProviderTransportError>()
            .and_then(|error| error.code.as_deref()),
        Some("non_persisted_item_id")
    );
}

#[test]
fn gateway_entitlement_error_preserves_structured_type_and_message() {
    let error = classify_status_error_with_trace(
            "Vercel AI Gateway request failed",
            "response_status",
            Some("openai"),
            Some("openai/gpt-5.4"),
            Some("https://gateway.example/v1/chat/completions"),
            StatusCode::FORBIDDEN,
            r#"{"error":{"type":"no_providers_available","message":"Free tier users do not have access to this model","token":"must-not-leak"}}"#.into(),
            None,
            None,
        );

    assert_eq!(
            error.to_string(),
            "Vercel AI Gateway request failed with status 403 Forbidden: type=no_providers_available, message=Free tier users do not have access to this model"
        );
    assert!(!error.to_string().contains("must-not-leak"));
}

#[test]
fn timeout_transport_summary_does_not_present_decode_wording_as_root_cause() {
    assert_eq!(
            super::format_reqwest_transport_error_message(
                "Anthropic streaming response body failed",
                "streaming_response_body",
                true,
                "error decoding response body".into(),
            ),
            "Anthropic streaming response body failed: timed out while reading the streaming response body"
        );
    assert_eq!(
        super::format_reqwest_transport_error_message(
            "Anthropic streaming response body failed",
            "streaming_response_parse",
            true,
            "error decoding response body".into(),
        ),
        "Anthropic streaming response body failed: error decoding response body"
    );
}

#[test]
fn upstream_error_detail_requires_error_object_when_envelope_is_present() {
    let value = serde_json::json!({
        "error": "not an object",
        "message": "should not be used"
    });
    assert_eq!(
        super::extract_upstream_error_detail_from_value(&value),
        None
    );
}

#[test]
fn request_send_transport_failure_requires_send_stage_and_connection_evidence() {
    let tls: &[&str] = &[
        "client error (SendRequest)",
        "connection error",
        "peer closed connection without sending TLS close_notify",
    ];
    for (case, stage, sources, expected) in [
        ("streaming_tls_close", "streaming_request_send", tls, true),
        (
            "connection_closed",
            "request_send",
            &[
                "client error (SendRequest)",
                "connection closed before message completed",
            ],
            true,
        ),
        (
            "not_send_stage",
            "response_status",
            &["connection error"],
            false,
        ),
        (
            "invalid_header",
            "request_send",
            &["builder error", "invalid header value"],
            false,
        ),
    ] {
        let source_chain: Vec<_> = sources.iter().map(|source| source.to_string()).collect();
        assert_eq!(
            super::is_retryable_request_send_transport_failure(stage, &source_chain),
            expected,
            "case={case}"
        );
    }
}

#[test]
fn transport_diagnostics_source_chain_is_bounded_deduplicated_and_sanitized() {
    let long_cause = format!("hyper read error: {}", "x".repeat(900));
    let raw_chain = vec![
        "error decoding response body".to_string(),
        "error decoding response body".to_string(),
        "Authorization: Bearer top-secret-token".to_string(),
        "failed for https://alice:pw@api.example.com/v1/responses?api_key=secret#frag".to_string(),
        "upstream url https://alice:pw@api.example.com/v1/responses?foo=bar#frag failed"
            .to_string(),
        long_cause,
        "cause-1".to_string(),
        "cause-2".to_string(),
        "cause-3".to_string(),
        "cause-4".to_string(),
        "cause-5".to_string(),
        "cause-6".to_string(),
        "cause-7".to_string(),
        "cause-8".to_string(),
    ];

    let bounded = super::bound_transport_source_chain(raw_chain);
    assert_eq!(bounded.len(), super::TRANSPORT_SOURCE_CHAIN_MAX_ENTRIES);
    assert_eq!(bounded[0], "error decoding response body");
    assert_eq!(bounded[1], "<redacted-sensitive-error-context>");
    assert_eq!(
        bounded[2],
        "upstream url https://api.example.com/v1/responses failed"
    );
    assert!(bounded[3].chars().count() <= 512);
    let rendered = bounded.join(" ");
    for secret in ["top-secret-token", "alice", "pw", "api_key", "foo=bar"] {
        assert!(!rendered.contains(secret), "leaked {secret}: {rendered}");
    }
}

#[test]
fn transport_diagnostics_serde_preserves_stream_read_fields_and_compat() {
    use crate::provider::{ProviderStreamReadError, ProviderTransportDiagnostics};

    // Old payload without new streaming fields deserializes cleanly.
    let legacy: ProviderTransportDiagnostics = serde_json::from_value(serde_json::json!({
        "stage": "streaming_response_body",
        "streaming": true,
        "provider": "openai-codex",
        "source_chain": ["unexpected EOF"]
    }))
    .unwrap();
    assert_eq!(legacy.stage, "streaming_response_body");
    assert_eq!(legacy.streaming, Some(true));
    assert_eq!(legacy.stream_read_error, None);
    assert_eq!(legacy.stream_body_bytes_received, None);
    assert_eq!(legacy.stream_chunk_count, None);
    assert_eq!(legacy.sse_event_count, None);

    // Payload with unknown future fields deserializes cleanly.
    let future: ProviderTransportDiagnostics = serde_json::from_value(serde_json::json!({
        "stage": "streaming_response_body",
        "streaming": true,
        "stream_read_error": "idle_timeout",
        "stream_body_bytes_received": 0,
        "stream_chunk_count": 0,
        "sse_event_count": 0,
        "future_unknown_field": {"nested": [1, 2, 3]}
    }))
    .unwrap();
    assert_eq!(
        future.stream_read_error,
        Some(ProviderStreamReadError::IdleTimeout)
    );
    assert_eq!(future.stream_body_bytes_received, Some(0));
    assert_eq!(future.stream_chunk_count, Some(0));
    assert_eq!(future.sse_event_count, Some(0));

    // Zero counts serialize explicitly (not omitted); None counts are omitted.
    let encoded = serde_json::to_value(&future).unwrap();
    assert_eq!(encoded["stream_read_error"], "idle_timeout");
    assert_eq!(encoded["stream_body_bytes_received"], 0);
    assert_eq!(encoded["stream_chunk_count"], 0);
    assert_eq!(encoded["sse_event_count"], 0);

    let encoded_legacy = serde_json::to_value(&legacy).unwrap();
    assert!(encoded_legacy.get("stream_read_error").is_none());
    assert!(encoded_legacy.get("stream_body_bytes_received").is_none());
    assert!(encoded_legacy.get("stream_chunk_count").is_none());
    assert!(encoded_legacy.get("sse_event_count").is_none());

    // ChunkRead serializes as stable snake_case.
    assert_eq!(
        serde_json::to_value(ProviderStreamReadError::ChunkRead).unwrap(),
        serde_json::json!("chunk_read")
    );
}
