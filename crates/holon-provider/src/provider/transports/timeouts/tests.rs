use super::*;
use holon_domain::model_values::{
    built_in_provider_timeouts, ProviderEndpointId, ProviderId, ProviderTimeoutsConfig,
    ProviderTransportKind, MAX_PROVIDER_TIMEOUT_SECS,
};
use std::collections::HashMap;

#[tokio::test]
async fn phase_timeout_connect_budget_bounds_stalled_tls_handshake() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("https://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (_connection, _) = listener.accept().await.unwrap();
        std::future::pending::<()>().await;
    });
    let mut timeouts = HttpTimeouts::from_values(None, None, None);
    timeouts.connect = Duration::from_millis(100);
    HTTP_TIMEOUTS_OVERRIDE
        .scope(timeouts, async {
            let client = super::super::build_http_client().unwrap();
            let error = tokio::time::timeout(Duration::from_millis(500), client.get(url).send())
                .await
                .expect("TLS setup must obey connect timeout")
                .unwrap_err();
            assert!(error.is_connect(), "{error:?}");
            assert!(error.is_timeout(), "{error:?}");
        })
        .await;
    server.abort();
}

#[test]
fn phase_timeout_defaults_and_legacy_precedence() {
    let defaults = HttpTimeouts::from_values(None, None, None);
    assert_eq!(defaults.connect, Duration::from_secs(30));
    assert_eq!(defaults.text_headers, Duration::from_secs(90));
    assert_eq!(defaults.request, Duration::from_secs(300));
    assert_eq!(defaults.body, Duration::from_secs(300));
    assert_eq!(defaults.idle, Duration::from_secs(300));
    assert_eq!(defaults.total, None);
    assert_eq!(
        HttpTimeouts::from_values(Some(0), Some(0), Some(0)),
        defaults
    );
    let legacy = HttpTimeouts::from_values(Some(12), Some(15), Some(17));
    assert_eq!(legacy.text_headers, Duration::from_secs(12));
    assert_eq!(legacy.request, Duration::from_secs(12));
    assert_eq!(legacy.total, Some(Duration::from_secs(12)));
    assert_eq!(legacy.body, Duration::from_secs(15));
    assert_eq!(legacy.idle, Duration::from_millis(17));
    assert_eq!(
        HttpTimeouts::from_values(Some(12), None, None).body,
        Duration::from_secs(12)
    );
}

#[test]
fn layered_precedence_resolves_each_of_six_fields_independently() {
    let built_in = Some(ProviderTimeoutsConfig {
        connect_secs: Some(11),
        request_secs: Some(110),
        text_headers_secs: Some(600),
        body_secs: Some(120),
        idle_ms: Some(110_000),
        total_secs: None,
    });
    let provider = Some(ProviderTimeoutsConfig {
        connect_secs: Some(22),
        request_secs: None,
        text_headers_secs: Some(700),
        body_secs: Some(220),
        idle_ms: None,
        total_secs: Some(800),
    });
    let endpoint = Some(ProviderTimeoutsConfig {
        connect_secs: None,
        request_secs: Some(330),
        text_headers_secs: Some(1200),
        body_secs: None,
        idle_ms: Some(330_000),
        total_secs: None,
    });

    // Without env: endpoint > provider > built-in > global per field.
    let resolved = HttpTimeouts::resolve(built_in, provider, endpoint, HttpTimeoutEnv::default());
    assert_eq!(resolved.connect, Duration::from_secs(22)); // provider (endpoint absent)
    assert_eq!(resolved.request, Duration::from_secs(330)); // endpoint
    assert_eq!(resolved.text_headers, Duration::from_secs(1200)); // endpoint
    assert_eq!(resolved.body, Duration::from_secs(220)); // provider (endpoint absent)
    assert_eq!(resolved.idle, Duration::from_millis(330_000)); // endpoint (ms unit)
    assert_eq!(resolved.total, Some(Duration::from_secs(800))); // provider (endpoint absent)

    // With HTTP env only: overrides request, text_headers, total, and acts as
    // body fallback over file config; never overrides connect or idle.
    let with_http_env = HttpTimeouts::resolve(
        built_in,
        provider,
        endpoint,
        HttpTimeoutEnv {
            http_secs: Some(45),
            body_secs: None,
            idle_ms: None,
        },
    );
    assert_eq!(with_http_env.connect, Duration::from_secs(22));
    assert_eq!(with_http_env.request, Duration::from_secs(45));
    assert_eq!(with_http_env.text_headers, Duration::from_secs(45));
    assert_eq!(with_http_env.body, Duration::from_secs(45)); // http env > file 220s
    assert_eq!(with_http_env.idle, Duration::from_millis(330_000)); // unaffected by http env
    assert_eq!(with_http_env.total, Some(Duration::from_secs(45)));

    // Dedicated body env beats HTTP env and file; idle env beats file independently.
    let with_all_env = HttpTimeouts::resolve(
        built_in,
        provider,
        endpoint,
        HttpTimeoutEnv {
            http_secs: Some(45),
            body_secs: Some(75),
            idle_ms: Some(9_500),
        },
    );
    assert_eq!(with_all_env.connect, Duration::from_secs(22));
    assert_eq!(with_all_env.request, Duration::from_secs(45));
    assert_eq!(with_all_env.text_headers, Duration::from_secs(45));
    assert_eq!(with_all_env.body, Duration::from_secs(75));
    assert_eq!(with_all_env.idle, Duration::from_millis(9_500));
    assert_eq!(with_all_env.total, Some(Duration::from_secs(45)));
}

#[test]
fn env_lookup_ignores_zero_invalid_and_overflow_and_falls_back_to_lower_layers() {
    let invalid_cases = [
        "0",
        "-1",
        "abc",
        "",
        "1.5",
        "18446744073709551616", // u64::MAX + 1
    ];
    for raw in invalid_cases {
        let env_map = HashMap::from([
            ("HOLON_PROVIDER_HTTP_TIMEOUT_SECS", raw.to_string()),
            ("HOLON_PROVIDER_RESPONSE_BODY_TIMEOUT_SECS", raw.to_string()),
            ("HOLON_PROVIDER_STREAM_IDLE_TIMEOUT_MS", raw.to_string()),
        ]);
        let parsed = HttpTimeoutEnv::from_lookup(|name| env_map.get(name).cloned());
        assert_eq!(parsed, HttpTimeoutEnv::default(), "raw={raw:?}");
    }

    // Seconds env vars > MAX_PROVIDER_TIMEOUT_SECS are ignored as unrepresentable overflow.
    let overflow_secs = (MAX_PROVIDER_TIMEOUT_SECS + 1).to_string();
    let env_map = HashMap::from([
        ("HOLON_PROVIDER_HTTP_TIMEOUT_SECS", overflow_secs.clone()),
        ("HOLON_PROVIDER_RESPONSE_BODY_TIMEOUT_SECS", overflow_secs),
        ("HOLON_PROVIDER_STREAM_IDLE_TIMEOUT_MS", "2500".to_string()),
    ]);
    let parsed = HttpTimeoutEnv::from_lookup(|name| env_map.get(name).cloned());
    assert_eq!(parsed.http_secs, None);
    assert_eq!(parsed.body_secs, None);
    assert_eq!(parsed.idle_ms, Some(2_500));

    // Ignored env falls through to llamacpp built-in (600s text_headers, no total).
    let llamacpp = HttpTimeouts::resolve(
        built_in_provider_timeouts("llamacpp", "default"),
        None,
        None,
        parsed,
    );
    assert_eq!(llamacpp.text_headers, Duration::from_secs(600));
    assert_eq!(llamacpp.idle, Duration::from_millis(2_500));
    assert_eq!(llamacpp.total, None);
}

#[test]
fn full_request_effective_total_is_min_of_request_and_explicit_total() {
    let unset_total = HttpTimeouts::resolve(
        None,
        Some(ProviderTimeoutsConfig {
            request_secs: Some(180),
            ..Default::default()
        }),
        None,
        HttpTimeoutEnv::default(),
    );
    assert_eq!(unset_total.total, None);
    assert_eq!(unset_total.full_request_total(), Duration::from_secs(180));

    let total_smaller = HttpTimeouts::resolve(
        None,
        Some(ProviderTimeoutsConfig {
            request_secs: Some(300),
            total_secs: Some(60),
            ..Default::default()
        }),
        None,
        HttpTimeoutEnv::default(),
    );
    assert_eq!(total_smaller.full_request_total(), Duration::from_secs(60));

    let request_smaller = HttpTimeouts::resolve(
        None,
        Some(ProviderTimeoutsConfig {
            request_secs: Some(60),
            total_secs: Some(300),
            ..Default::default()
        }),
        None,
        HttpTimeoutEnv::default(),
    );
    assert_eq!(
        request_smaller.full_request_total(),
        Duration::from_secs(60)
    );
}

#[test]
fn built_in_default_matrix_only_changes_llamacpp_text_headers_and_never_guesses_by_url() {
    let runtime_for = |provider: &str, base_url: &str| ProviderRuntimeConfig {
        id: ProviderId::parse(provider).unwrap(),
        route_provider: ProviderId::parse(provider).unwrap(),
        route_endpoint: ProviderEndpointId::default_endpoint(),
        transport: ProviderTransportKind::AnthropicMessages,
        base_url: base_url.to_string(),
        auth: Default::default(),
        headers: Default::default(),
        timeouts: Default::default(),
        credential: None,
        credential_store_path: None,
        codex_home: None,
        originator: None,
        reasoning_effort: None,
        context_management: Default::default(),
        builtin_web_search: None,
    };

    let llamacpp = HttpTimeouts::resolve_route(
        &effective_route_timeouts(&runtime_for("llamacpp", "https://remote.example")),
        HttpTimeoutEnv::default(),
    );
    assert_eq!(llamacpp.connect, Duration::from_secs(30));
    assert_eq!(llamacpp.request, Duration::from_secs(300));
    assert_eq!(llamacpp.text_headers, Duration::from_secs(600));
    assert_eq!(llamacpp.body, Duration::from_secs(300));
    assert_eq!(llamacpp.idle, Duration::from_millis(300_000));
    assert_eq!(llamacpp.total, None);

    let global_defaults = HttpTimeouts::from_values(None, None, None);
    for (provider, url) in [
        ("anthropic", "https://api.anthropic.com"),
        ("openai", "https://api.openai.com/v1"),
        ("openai-codex", "https://chatgpt.com/backend-api/codex"),
        ("gemini", "https://generativelanguage.googleapis.com/v1beta"),
        ("ollama", "http://127.0.0.1:11434"),
        ("magpie", "http://127.0.0.1:3425"),
        ("litellm", "http://localhost:4000"),
        // Same loopback host/port as llamacpp, but custom provider id: must NOT guess by URL.
        ("custom-local", "http://127.0.0.1:9931"),
    ] {
        let resolved = HttpTimeouts::resolve_route(
            &effective_route_timeouts(&runtime_for(provider, url)),
            HttpTimeoutEnv::default(),
        );
        assert_eq!(
            resolved, global_defaults,
            "{provider} ({url}) must retain global defaults unchanged"
        );
    }
}
