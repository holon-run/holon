use super::*;
use crate::tests::support::TestConfig;
use holon_config::{ModelRef, ProviderId};
use holon_model_catalog::{ModelCapabilityOverride, ModelRuntimeOverride};

fn codex_config(model: &str, reasoning_effort: &str) -> TestConfig {
    let mut config = TestConfig::new(&format!("openai-codex/{model}"), &[], None, None, false);
    let provider = config
        .providers
        .get_mut(&ProviderId::openai_codex())
        .unwrap();
    provider.reasoning_effort = Some(reasoning_effort.into());
    provider.credential = Some(
        r#"{"tokens":{"access_token":"test-token","refresh_token":"test-refresh","account_id":"test-account"}}"#.into(),
    );
    config.validated_model_overrides.insert(
        ModelRef::parse("openai-codex/test-limited-effort").unwrap(),
        ModelRuntimeOverride {
            capabilities: Some(ModelCapabilityOverride {
                supports_reasoning: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    config
}

fn build_provider_from_model_chain(
    config: &TestConfig,
    provider_chain: &[ModelRouteRef],
) -> Result<Arc<dyn AgentProvider>> {
    super::build_provider_from_model_chain(&config.into(), provider_chain, |_| {})
}

fn build_provider_from_model_chain_with_override(
    config: &TestConfig,
    provider_chain: &[ModelRouteRef],
    parameter_override: Option<ModelRouteParameterOverride<'_>>,
) -> Result<Arc<dyn AgentProvider>> {
    super::build_provider_from_model_chain_with_override(
        &config.into(),
        provider_chain,
        parameter_override,
        |_| {},
    )
}

#[test]
fn codex_provider_build_validates_effort_against_model_policy() {
    let supported = codex_config("gpt-5.6-luna", "max");
    if let Err(error) = build_provider_from_model_chain(&supported, &supported.provider_chain()) {
        panic!("supported effort should build provider: {error:#}");
    }

    let unsupported = codex_config("test-limited-effort", "max");
    let error = build_provider_from_model_chain(&unsupported, &unsupported.provider_chain())
        .err()
        .expect("unsupported effort should fail provider construction");
    assert!(error
        .to_string()
        .contains("openai-codex/test-limited-effort"));
    assert!(error.to_string().contains("low, medium, high, xhigh"));
}

#[test]
fn model_route_effort_override_does_not_filter_same_provider_fallback() {
    let mut config = codex_config("gpt-5.6-luna", "medium");
    let primary = config.default_model.clone();
    let fallback = ModelRouteRef::parse_compatible("openai-codex/test-limited-effort").unwrap();
    config.fallback_models.push(fallback.clone());

    let provider = build_provider_from_model_chain_with_override(
        &config,
        &config.provider_chain(),
        Some(ModelRouteParameterOverride {
            route_ref: &primary,
            reasoning_effort: Some("max"),
            service_tier: None,
        }),
    )
    .expect("route-scoped effort should not affect the fallback model");

    assert_eq!(
        provider.configured_model_refs(),
        vec![primary.as_string(), fallback.as_string()]
    );
}

#[test]
fn provider_effort_still_filters_each_model_candidate() {
    let mut config = codex_config("gpt-5.6-luna", "max");
    let primary = config.default_model.clone();
    config.fallback_models =
        vec![ModelRouteRef::parse_compatible("openai-codex/test-limited-effort").unwrap()];

    let provider = build_provider_from_model_chain(&config, &config.provider_chain())
        .expect("the compatible primary should remain available");
    assert_eq!(provider.configured_model_refs(), vec![primary.as_string()]);

    config.default_model =
        ModelRouteRef::parse_compatible("openai-codex/test-limited-effort").unwrap();
    config.fallback_models.clear();
    let error = build_provider_from_model_chain(&config, &config.provider_chain())
        .err()
        .expect("an incompatible provider effort should reject every candidate");
    assert!(error
        .to_string()
        .contains("no available providers for configured model chain"));
}

#[test]
fn model_route_effort_override_matches_legacy_model_alias() {
    let mut config = codex_config("gpt-5.6-luna", "medium");
    let mistral = holon_config::ProviderId::parse("mistral").unwrap();
    let mut provider = config
        .providers
        .get(&holon_config::ProviderId::openai())
        .unwrap()
        .clone();
    provider.id = mistral.clone();
    provider.route_provider = mistral.clone();
    config.providers.insert(mistral.clone(), provider);
    let alias = ModelRouteRef::new(
        mistral,
        holon_config::ProviderEndpointId::default_endpoint(),
        "devstral-medium-latest",
    );
    config.default_model = alias.clone();

    let mut route = resolve_explicit_model_route_for_candidate(
        &(&config).into(),
        &alias,
        ModelRouteCapability::Turn,
    )
    .expect("the legacy alias should resolve");
    apply_parameter_override(
        &(&config).into(),
        &mut route,
        Some(ModelRouteParameterOverride {
            route_ref: &alias,
            reasoning_effort: Some("high"),
            service_tier: None,
        }),
    );

    assert_eq!(
        route.endpoint.runtime_config.reasoning_effort.as_deref(),
        Some("high")
    );
}
#[test]
fn service_tier_is_scoped_to_the_exact_route_and_never_filters_fallbacks() {
    use holon_config::{ModelRouteOptions, ServiceTier};
    let mut config = codex_config("gpt-6-astra", "low");
    let primary = config.default_model.clone();
    let fallback = ModelRouteRef::parse("openai-codex@default/gpt-6-sol").unwrap();
    config.fallback_models = vec![fallback.clone()];
    config.stored_config.model.route_options.insert(
        primary.as_string(),
        ModelRouteOptions {
            service_tier: Some(ServiceTier::Fast),
        },
    );
    holon_config::validate_model_route_options(&RuntimeModelCatalog::from_config(&config)).unwrap();
    let catalog = RuntimeModelCatalog::from_config(&config);
    let options = Some(ModelRouteParameterOverride {
        route_ref: &primary,
        reasoning_effort: None,
        service_tier: Some(ServiceTier::Default),
    });
    let mut selected = resolve_explicit_model_route_for_candidate(
        &(&config).into(),
        &primary,
        ModelRouteCapability::Turn,
    )
    .unwrap();
    let mut other = resolve_explicit_model_route_for_candidate(
        &(&config).into(),
        &fallback,
        ModelRouteCapability::Turn,
    )
    .unwrap();
    assert_eq!(selected.service_tier, Some(ServiceTier::Fast));
    assert_eq!(catalog.route_service_tier(&fallback), None);
    apply_parameter_override(&(&config).into(), &mut selected, options);
    apply_parameter_override(&(&config).into(), &mut other, options);
    assert_eq!(selected.service_tier, Some(ServiceTier::Default));
    assert_eq!(other.service_tier, None);
    let mut other_endpoint = selected.clone();
    other_endpoint.route_ref.endpoint = holon_config::ProviderEndpointId::parse("other").unwrap();
    other_endpoint.service_tier = None;
    apply_parameter_override(&(&config).into(), &mut other_endpoint, options);
    assert_eq!(other_endpoint.service_tier, None);
    assert_eq!(
        build_provider_from_model_chain_with_override(&config, &config.provider_chain(), options)
            .unwrap()
            .configured_model_refs(),
        vec![primary.as_string(), fallback.as_string()]
    );
    // A fallback owns its own explicit choice rather than borrowing the primary's.
    config.stored_config.model.route_options.insert(
        fallback.as_string(),
        ModelRouteOptions {
            service_tier: Some(ServiceTier::Fast),
        },
    );
    let mut other = resolve_explicit_model_route_for_candidate(
        &(&config).into(),
        &fallback,
        ModelRouteCapability::Turn,
    )
    .unwrap();
    apply_parameter_override(&(&config).into(), &mut other, options);
    assert_eq!(other.service_tier, Some(ServiceTier::Fast));
}

#[test]
fn service_tier_capability_requires_a_supported_model_and_official_endpoint() {
    use holon_config::{supported_service_tiers, ModelRouteOptions, ServiceTier};
    let mut config = codex_config("gpt-6-astra", "low");
    let primary = config.default_model.clone();
    let codex = config
        .providers
        .get(&holon_config::ProviderId::openai_codex())
        .unwrap()
        .clone();
    assert!(!supported_service_tiers(&primary, &codex).is_empty());
    let mut proxy = codex.clone();
    proxy.base_url = "https://gateway.example/v1".into();
    assert!(supported_service_tiers(&primary, &proxy).is_empty());
    let mut unsupported = primary.clone();
    unsupported.model = "gpt-unknown".into();
    assert!(supported_service_tiers(&unsupported, &codex).is_empty());
    let openai = config
        .providers
        .get(&holon_config::ProviderId::openai())
        .unwrap();
    let api_route = ModelRouteRef::parse("openai@default/gpt-6-sol").unwrap();
    assert!(!supported_service_tiers(&api_route, openai).is_empty());
    let mut third_party = api_route.clone();
    third_party.provider = holon_config::ProviderId::parse("compatible").unwrap();
    assert!(supported_service_tiers(&third_party, openai).is_empty());
    config
        .providers
        .get_mut(&holon_config::ProviderId::openai_codex())
        .unwrap()
        .base_url = proxy.base_url;
    config.stored_config.model.route_options.insert(
        primary.as_string(),
        ModelRouteOptions {
            service_tier: Some(ServiceTier::Fast),
        },
    );
    assert!(
        holon_config::validate_model_route_options(&RuntimeModelCatalog::from_config(&config))
            .unwrap_err()
            .to_string()
            .contains("does not support service_tier")
    );
}
