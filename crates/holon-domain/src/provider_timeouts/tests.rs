use super::*;
use crate::model_values::{built_in_provider_timeouts, provider_definitions};

#[test]
fn built_in_provider_timeout_defaults_only_relax_llamacpp_text_headers() {
    let mut llamacpp_seen = false;
    for definition in provider_definitions() {
        if definition.legacy_provider == "llamacpp" {
            llamacpp_seen = true;
            assert_eq!(
                definition.timeouts,
                Some(ProviderTimeoutsConfig {
                    connect_secs: None,
                    request_secs: None,
                    text_headers_secs: Some(600),
                    body_secs: None,
                    idle_ms: None,
                    total_secs: None,
                })
            );
        } else {
            assert_eq!(
                definition.timeouts, None,
                "unexpected built-in timeout override on {}",
                definition.legacy_provider
            );
        }
    }
    assert!(llamacpp_seen, "llamacpp built-in definition must exist");

    assert_eq!(
        built_in_provider_timeouts("llamacpp", "default").and_then(|t| t.text_headers_secs),
        Some(600)
    );
    assert_eq!(
        built_in_provider_timeouts("llamacpp", "slow").and_then(|t| t.text_headers_secs),
        Some(600)
    );
    for (provider, endpoint) in [
        ("anthropic", "default"),
        ("openai", "default"),
        ("openai-codex", "default"),
        ("gemini", "default"),
        ("ollama", "default"),
        ("magpie", "default"),
        ("litellm", "default"),
        ("custom-local", "default"),
    ] {
        assert_eq!(
            built_in_provider_timeouts(provider, endpoint),
            None,
            "{provider}@{endpoint} must have no built-in timeout overrides"
        );
    }
}

#[test]
fn provider_timeouts_merge_per_field_and_roundtrip_json() {
    let base = ProviderTimeoutsConfig {
        connect_secs: Some(10),
        request_secs: Some(120),
        text_headers_secs: Some(600),
        body_secs: None,
        idle_ms: Some(180_000),
        total_secs: None,
    };
    let overlay = ProviderTimeoutsConfig {
        connect_secs: None,
        request_secs: None,
        text_headers_secs: Some(1200),
        body_secs: Some(240),
        idle_ms: None,
        total_secs: Some(900),
    };
    assert_eq!(
        base.merged(&overlay),
        ProviderTimeoutsConfig {
            connect_secs: Some(10),
            request_secs: Some(120),
            text_headers_secs: Some(1200),
            body_secs: Some(240),
            idle_ms: Some(180_000),
            total_secs: Some(900),
        }
    );

    let parsed: ProviderTimeoutsConfig =
        serde_json::from_str(r#"{"text_headers_secs": 600, "idle_ms": 450000}"#).unwrap();
    assert_eq!(parsed.text_headers_secs, Some(600));
    assert_eq!(parsed.idle_ms, Some(450_000));
    assert!(parsed.connect_secs.is_none());
    assert!(parsed.total_secs.is_none());

    let encoded = serde_json::to_value(parsed).unwrap();
    assert_eq!(
        encoded,
        serde_json::json!({"text_headers_secs": 600, "idle_ms": 450_000})
    );
    assert_eq!(
        serde_json::from_str::<ProviderTimeoutsConfig>("{}").unwrap(),
        ProviderTimeoutsConfig::EMPTY
    );
}

#[test]
fn provider_timeouts_reject_zero_invalid_overflow_and_unknown_fields_with_field_names() {
    let secs_fields = [
        "connect_secs",
        "request_secs",
        "text_headers_secs",
        "body_secs",
        "total_secs",
    ];
    let all_fields = [
        "connect_secs",
        "request_secs",
        "text_headers_secs",
        "body_secs",
        "idle_ms",
        "total_secs",
    ];

    for field in all_fields {
        for raw_value in [
            "0",
            "-1",
            "1.5",
            "\"60\"",
            "true",
            "null",
            "18446744073709551616",
        ] {
            let json = format!(r#"{{"{field}": {raw_value}}}"#);
            let error = serde_json::from_str::<ProviderTimeoutsConfig>(&json)
                .unwrap_err()
                .to_string();
            assert!(
                error.contains(field),
                "expected error for {field}={raw_value} to locate field, got: {error}"
            );
        }
    }

    for field in secs_fields {
        let too_large = MAX_PROVIDER_TIMEOUT_SECS + 1;
        let json = format!(r#"{{"{field}": {too_large}}}"#);
        let error = serde_json::from_str::<ProviderTimeoutsConfig>(&json)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(field),
            "expected overflow error for {field}={too_large} to locate field, got: {error}"
        );
    }

    // Boundary maxima are accepted.
    let boundary = format!(
        r#"{{"connect_secs": {s}, "request_secs": {s}, "text_headers_secs": {s}, "body_secs": {s}, "idle_ms": {m}, "total_secs": {s}}}"#,
        s = MAX_PROVIDER_TIMEOUT_SECS,
        m = MAX_PROVIDER_TIMEOUT_MS,
    );
    let parsed: ProviderTimeoutsConfig = serde_json::from_str(&boundary).unwrap();
    parsed.validate("providers.llamacpp.timeouts").unwrap();

    // Unknown field is rejected and located.
    let unknown_error =
        serde_json::from_str::<ProviderTimeoutsConfig>(r#"{"text_header_secs": 600}"#)
            .unwrap_err()
            .to_string();
    assert!(
        unknown_error.contains("text_header_secs"),
        "expected unknown field error to name field, got: {unknown_error}"
    );

    // Direct struct validation also locates full dotted path on zero and overflow.
    let zero_cfg = ProviderTimeoutsConfig {
        idle_ms: Some(0),
        ..Default::default()
    };
    let error = zero_cfg
        .validate("providers.llamacpp.endpoints.slow.timeouts")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("providers.llamacpp.endpoints.slow.timeouts.idle_ms"),
        "got: {error}"
    );

    let overflow_cfg = ProviderTimeoutsConfig {
        total_secs: Some(u64::MAX),
        ..Default::default()
    };
    let error = overflow_cfg
        .validate("providers.llamacpp.timeouts")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("providers.llamacpp.timeouts.total_secs"),
        "got: {error}"
    );
}
