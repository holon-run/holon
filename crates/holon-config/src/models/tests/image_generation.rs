use super::*;
use holon_model_catalog::ModelCapabilityOverride;

#[test]
fn select_generate_image_resolves_turn_chain_and_builtin_provider_routes() {
    let built_ins = built_in_provider_registry_with_settings(&HashMap::new()).unwrap();
    for (
        case,
        default_model,
        fallbacks,
        extra_provider,
        explicit_image_model,
        expected_model_route,
        expected_legacy_ref,
        expected_provider,
    ) in [
        (
            "openai_turn_chain",
            "arcee/trinity-mini",
            &["openai/gpt-image-2"][..],
            None,
            None,
            "openai@default/gpt-image-2",
            "openai/gpt-image-2",
            "openai",
        ),
        (
            "xai_explicit_imagine",
            "openai/gpt-5.4",
            &[][..],
            Some("xai"),
            Some("xai@default/grok-imagine-image-2.0"),
            "xai@default/grok-imagine-image-2.0",
            "xai/grok-imagine-image-2.0",
            "xai",
        ),
        (
            "volcengine_turn_chain_seedream",
            "openai/gpt-5.4",
            &["volcengine/doubao-seedream-5.0-lite"][..],
            Some("volcengine"),
            None,
            "volcengine@default/doubao-seedream-5.0-lite",
            "volcengine/doubao-seedream-5.0-lite",
            "volcengine",
        ),
        (
            "volcengine_explicit_canonical_seedream",
            "openai@default/gpt-5.4",
            &[][..],
            Some("volcengine"),
            Some("volcengine@default/doubao-seedream-5.0-lite"),
            "volcengine@default/doubao-seedream-5.0-lite",
            "volcengine/doubao-seedream-5.0-lite",
            "volcengine",
        ),
    ] {
        let mut fixture = catalog_fixture(default_model, fallbacks);
        if let Some(provider_name) = extra_provider {
            let provider_id = ProviderId::parse(provider_name).unwrap();
            fixture
                .providers
                .insert(provider_id.clone(), built_ins[&provider_id].clone());
        }
        fixture.image_generation_model = explicit_image_model.map(route_ref);
        let catalog = RuntimeModelCatalog::from_config(&fixture);

        let selected = catalog
            .select_generate_image_model(&ContextConfig::default(), None, None)
            .unwrap_or_else(|| panic!("case={case}: expected selected model"));
        assert_eq!(selected.as_string(), expected_model_route, "case={case}");

        let route = catalog
            .select_generate_image_route(&ContextConfig::default(), None, None)
            .unwrap_or_else(|| panic!("case={case}: expected selected route"));
        assert_eq!(
            route.model_ref.as_string(),
            expected_legacy_ref,
            "case={case}"
        );
        assert_eq!(
            route.requested_capability,
            ModelRouteCapability::ImageGeneration,
            "case={case}"
        );
        assert_eq!(
            route.endpoint.provider.as_str(),
            expected_provider,
            "case={case}"
        );
        assert_eq!(route.endpoint.endpoint.as_str(), "default", "case={case}");
        assert_eq!(
            route.endpoint.runtime_config.id.as_str(),
            expected_provider,
            "case={case}"
        );
    }
}

#[test]
fn generate_image_selection_uses_current_turn_fallback_model() {
    let mut fixture = catalog_fixture("openai/gpt-image-2", &["openai/recovery-image"]);
    let recovery_model = ModelRef::parse("openai/recovery-image").unwrap();
    let recovery_override = ModelRuntimeOverride {
        capabilities: Some(ModelCapabilityOverride {
            image_generation: Some(true),
            ..ModelCapabilityOverride::default()
        }),
        ..ModelRuntimeOverride::default()
    };
    fixture
        .validated_model_overrides
        .insert(recovery_model.clone(), recovery_override.clone());
    fixture
        .stored_config
        .models
        .catalog
        .insert(recovery_model.as_string(), recovery_override);
    let catalog = RuntimeModelCatalog::from_config(&fixture);

    let selected = catalog
        .select_generate_image_model(
            &ContextConfig::default(),
            None,
            Some(&route_ref("openai/recovery-image")),
        )
        .unwrap();

    assert_eq!(selected.as_string(), "openai@default/recovery-image");
}

#[test]
fn generate_image_selection_explicit_model_requires_image_generation_capability() {
    for (case, explicit_model, expected) in [
        (
            "capable_explicit_model",
            "openai-codex@default/gpt-6-sol",
            Some("openai-codex@default/gpt-6-sol"),
        ),
        ("incapable_explicit_model", "openai@default/gpt-5.4", None),
    ] {
        let mut fixture = catalog_fixture("openai@default/gpt-image-2", &[]);
        fixture.image_generation_model = Some(route_ref(explicit_model));
        let catalog = RuntimeModelCatalog::from_config(&fixture);

        let selected = catalog
            .select_generate_image_model(&ContextConfig::default(), None, None)
            .map(|route| route.as_string());
        assert_eq!(selected.as_deref(), expected, "case={case}");
    }
}

#[test]
fn generate_image_selection_accepts_volcengine_image_openai_seedream() {
    let mut fixture = catalog_fixture("openai@default/gpt-5.4", &[]);
    fixture.image_generation_model = Some(route_ref(
        "volcengine-image-openai/doubao-seedream-5.0-lite",
    ));
    fixture.providers.insert(
        ProviderId::parse("volcengine-image-openai").unwrap(),
        ProviderRuntimeConfig {
            timeouts: Default::default(),
            headers: Default::default(),
            id: ProviderId::parse("volcengine-image-openai").unwrap(),
            route_provider: ProviderId::parse("volcengine").unwrap(),
            route_endpoint: ProviderEndpointId::default_endpoint(),
            transport: ProviderTransportKind::OpenAiResponses,
            base_url: "https://ark.cn-beijing.volces.com/api/v3".into(),
            auth: ProviderAuthConfig::default(),
            credential: None,
            credential_store_path: None,
            codex_home: None,
            originator: None,
            reasoning_effort: None,
            context_management: Default::default(),
            builtin_web_search: None,
        },
    );
    let catalog = RuntimeModelCatalog::from_config(&fixture);

    let selected = catalog
        .select_generate_image_model(&ContextConfig::default(), None, None)
        .unwrap();

    assert_eq!(
        selected.as_string(),
        "volcengine@default/doubao-seedream-5.0-lite"
    );
}
