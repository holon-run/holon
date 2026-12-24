use super::*;

fn runtime_config(transport: ProviderTransportKind, base_url: &str) -> ProviderRuntimeConfig {
    ProviderRuntimeConfig {
        timeouts: Default::default(),
        headers: Default::default(),
        id: ProviderId::openai_codex(),
        route_provider: ProviderId::openai_codex(),
        route_endpoint: crate::ProviderEndpointId::default_endpoint(),
        transport,
        base_url: base_url.into(),
        auth: ProviderAuthConfig {
            source: CredentialSource::None,
            kind: CredentialKind::None,
            env: None,
            profile: None,
            external: None,
            client_id: None,
        },
        credential: None,
        credential_store_path: None,
        codex_home: None,
        originator: None,
        reasoning_effort: None,
        context_management: Default::default(),
        builtin_web_search: None,
    }
}

fn route(value: &str) -> ModelRouteRef {
    ModelRouteRef::parse_compatible(value).unwrap()
}

fn official_codex() -> ProviderRuntimeConfig {
    runtime_config(
        ProviderTransportKind::OpenAiCodexResponses,
        "https://chatgpt.com/backend-api/codex",
    )
}

#[test]
fn supported_service_tiers_restricts_models_to_official_endpoints() {
    let official_codex = official_codex();
    // Fast availability is per model, not per provider: newer generations
    // keep arriving after the original list.
    for model in [
        "gpt-6.2-sol",
        "gpt-6.2-astra",
        "gpt-6.3-astra",
        "gpt-6.1-sol",
        "gpt-6.1-terra",
        "gpt-6-astra",
        "gpt-6-sol",
        "gpt-6-luna",
        "gpt-5.6-sol",
    ] {
        let route = route(&format!("openai-codex@default/{model}"));
        assert_eq!(
            supported_service_tiers(&route, &official_codex),
            SupportedServiceTiers {
                fast: true,
                ultrafast: false
            },
            "case=codex_fast_{model}"
        );
    }
    assert!(
        supported_service_tiers(
            &route("openai-codex@default/gpt-9-unknown"),
            &official_codex
        )
        .is_empty(),
        "case=codex_unknown_model"
    );
    let codex_proxy = runtime_config(
        ProviderTransportKind::OpenAiCodexResponses,
        "https://gateway.example/v1",
    );
    assert!(
        supported_service_tiers(&route("openai-codex@default/gpt-6.2-sol"), &codex_proxy)
            .is_empty(),
        "case=codex_proxy"
    );

    for transport in [
        ProviderTransportKind::OpenAiResponses,
        ProviderTransportKind::OpenAiChatCompletions,
    ] {
        let official = runtime_config(transport, "https://api.openai.com/v1");
        assert_eq!(
            supported_service_tiers(&route("openai@default/gpt-6.2-sol"), &official),
            SupportedServiceTiers {
                fast: true,
                ultrafast: true
            },
            "case=openai_ultrafast_{transport:?}"
        );
        // Fast-only: Ultrafast must not leak onto routes that do not list it.
        assert_eq!(
            supported_service_tiers(&route("openai@default/gpt-5.5"), &official),
            SupportedServiceTiers {
                fast: true,
                ultrafast: false
            },
            "case=openai_fast_only_{transport:?}"
        );
        assert!(
            supported_service_tiers(&route("openai@default/gpt-9-unknown"), &official).is_empty(),
            "case=openai_unknown_{transport:?}"
        );
    }
    let openai_proxy = runtime_config(
        ProviderTransportKind::OpenAiResponses,
        "https://api.openai.com.evil.example/v1",
    );
    assert!(
        supported_service_tiers(&route("openai@default/gpt-6.2-sol"), &openai_proxy).is_empty(),
        "case=openai_proxy"
    );
}

#[test]
fn allowed_values_follow_the_advertised_tiers() {
    assert_eq!(
        SupportedServiceTiers {
            fast: true,
            ultrafast: true
        }
        .allowed_values(),
        vec!["default", "fast", "ultrafast"]
    );
    assert_eq!(
        SupportedServiceTiers {
            fast: true,
            ultrafast: false
        }
        .allowed_values(),
        vec!["default", "fast"]
    );
    assert_eq!(
        SupportedServiceTiers::default().allowed_values(),
        vec!["default"]
    );
}

fn advertised(route_value: &str, transport: ProviderTransportKind, base_url: &str) -> Vec<String> {
    supported_service_tiers(&route(route_value), &runtime_config(transport, base_url))
        .allowed_values()
}

#[test]
fn validate_declared_service_tier_enforces_advertised_values_and_presence() {
    let openai = advertised(
        "openai@default/gpt-6.2-sol",
        ProviderTransportKind::OpenAiResponses,
        "https://api.openai.com/v1",
    );
    for tier in [
        ServiceTier::Default,
        ServiceTier::Fast,
        ServiceTier::Ultrafast,
    ] {
        assert!(
            validate_declared_service_tier("openai@default/gpt-6.2-sol", Some(&openai), tier)
                .is_ok(),
            "case=openai_ultrafast_{tier:?}"
        );
    }

    let fast_only = advertised(
        "openai@default/gpt-5.5",
        ProviderTransportKind::OpenAiResponses,
        "https://api.openai.com/v1",
    );
    assert!(validate_declared_service_tier(
        "openai@default/gpt-5.5",
        Some(&fast_only),
        ServiceTier::Fast
    )
    .is_ok());
    let error = validate_declared_service_tier(
        "openai@default/gpt-5.5",
        Some(&fast_only),
        ServiceTier::Ultrafast,
    )
    .expect_err("case=fast_only_rejects_ultrafast");
    let message = error.to_string();
    assert!(message.contains("ultrafast"), "{message}");
    assert!(message.contains("gpt-5.5"), "{message}");
    assert!(message.contains("default, fast"), "{message}");

    let codex = advertised(
        "openai-codex@default/gpt-6.2-sol",
        ProviderTransportKind::OpenAiCodexResponses,
        "https://chatgpt.com/backend-api/codex",
    );
    assert!(validate_declared_service_tier(
        "openai-codex@default/gpt-6.2-sol",
        Some(&codex),
        ServiceTier::Fast
    )
    .is_ok());
    assert!(validate_declared_service_tier(
        "openai-codex@default/gpt-6.2-sol",
        Some(&codex),
        ServiceTier::Ultrafast
    )
    .is_err());

    let proxy = advertised(
        "openai@default/gpt-6.2-sol",
        ProviderTransportKind::OpenAiResponses,
        "https://gateway.example/v1",
    );
    assert_eq!(proxy, vec!["default"]);
    assert!(validate_declared_service_tier(
        "openai@default/gpt-6.2-sol",
        None,
        ServiceTier::Default
    )
    .is_err());
}
