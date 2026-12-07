use super::*;
use holon_provider::model_discovery::ModelDiscoveryCacheFile;

mod image_generation;
mod routing;
mod vision;

struct CatalogFixture {
    stored_config: HolonConfigFile,
    default_model: ModelRouteRef,
    fallback_models: Vec<ModelRouteRef>,
    vision_model: Option<ModelRouteRef>,
    image_generation_model: Option<ModelRouteRef>,
    vision_candidate_models: Vec<ModelRouteRef>,
    providers: ProviderRegistry,
    model_discovery_cache: ModelDiscoveryCacheFile,
    validated_model_overrides: HashMap<ModelRef, ModelRuntimeOverride>,
    validated_unknown_model_fallback: Option<ModelRuntimeOverride>,
}

impl ModelCatalogSource for CatalogFixture {
    fn model_catalog_config(&self) -> ModelCatalogConfig<'_> {
        ModelCatalogConfig {
            stored_config: &self.stored_config,
            default_model: &self.default_model,
            fallback_models: &self.fallback_models,
            vision_model: self.vision_model.as_ref(),
            image_generation_model: self.image_generation_model.as_ref(),
            vision_candidate_models: &self.vision_candidate_models,
            disable_provider_fallback: false,
            providers: &self.providers,
            model_discovery_cache: &self.model_discovery_cache,
            validated_model_overrides: &self.validated_model_overrides,
            validated_unknown_model_fallback: self.validated_unknown_model_fallback.as_ref(),
            explicitly_refreshed_providers: None,
            runtime_max_output_tokens: 8192,
        }
    }
}

fn route_ref(value: &str) -> ModelRouteRef {
    ModelRouteRef::parse_compatible(value).unwrap()
}

fn catalog_fixture(default_model: &str, fallback_models: &[&str]) -> CatalogFixture {
    CatalogFixture {
        stored_config: HolonConfigFile::default(),
        default_model: route_ref(default_model),
        fallback_models: fallback_models
            .iter()
            .map(|value| route_ref(value))
            .collect(),
        vision_model: None,
        image_generation_model: None,
        vision_candidate_models: Vec::new(),
        providers: provider_registry_for_tests(
            Some("openai-key"),
            Some("anthropic-token"),
            PathBuf::from("/tmp/codex-home"),
        ),
        model_discovery_cache: ModelDiscoveryCacheFile::default(),
        validated_model_overrides: HashMap::new(),
        validated_unknown_model_fallback: None,
    }
}

fn test_context() -> ContextConfig {
    ContextConfig {
        recent_messages: 8,
        recent_briefs: 8,
        compaction_trigger_messages: 10,
        compaction_keep_recent_messages: 4,
        prompt_budget_estimated_tokens: 4096,
        compaction_trigger_estimated_tokens: 2048,
        compaction_keep_recent_estimated_tokens: 768,
        recent_episode_candidates: 12,
        max_relevant_episodes: 3,
        ..ContextConfig::default()
    }
}

#[test]
fn legacy_model_route_normalization_matches_the_runtime_catalog() {
    let catalog = BuiltInModelCatalog::default();
    let references = catalog
        .list()
        .into_iter()
        .map(|model| model.model_ref)
        .chain(
            catalog
                .list_routes()
                .into_iter()
                .map(|route| route.model_ref()),
        )
        .chain(
            holon_domain::model_values::provider_definitions()
                .iter()
                .map(|definition| {
                    ModelRef::new(
                        ProviderId::parse(definition.legacy_provider).unwrap(),
                        "unknown",
                    )
                }),
        )
        .chain([
            ModelRef::parse("dashscope-token-plan/qwen-3.7").unwrap(),
            ModelRef::parse("volcengine-image-openai/doubao-seedream-5.0-lite").unwrap(),
            ModelRef::parse("mistral/devstral-medium-latest").unwrap(),
        ]);
    for legacy in references {
        let (provider, endpoint) = built_in_provider_endpoint_identity(&legacy.provider).unwrap();
        let canonical = catalog.canonicalize_model_ref(&legacy);
        let endpoint = if provider == canonical.provider
            && endpoint == ProviderEndpointId::default_endpoint()
        {
            catalog
                .preferred_route_for_model(&canonical)
                .map(|route| route.endpoint)
                .unwrap_or(endpoint)
        } else {
            endpoint
        };
        assert_eq!(
            ModelRouteRef::parse_compatible(&legacy.as_string()).unwrap(),
            ModelRouteRef::new(provider, endpoint, canonical.model),
            "{}",
            legacy.as_string()
        );
    }
}

#[test]
fn model_policy_preserves_exact_route_metadata_without_a_configured_endpoint() {
    let catalog = RuntimeModelCatalog::default();
    let route_ref = ModelRouteRef::parse("volcengine@plan/glm-5.2").unwrap();

    let policy = catalog.resolved_model_policy(&ContextConfig::default(), Some(&route_ref));

    assert_eq!(policy.reasoning_effort_options, ["low", "medium", "high"]);
    assert_eq!(
        policy
            .evidence
            .source_for(ModelMetadataField::ReasoningEffortOptions),
        Some(holon_model_catalog::ModelMetadataOrigin::RouteBuiltin)
    );
}

#[test]
fn resolve_model_capabilities_records_active_transport_image_constraints_once() {
    let mut anthropic_policy = ResolvedRuntimeModelPolicy {
        capabilities: holon_model_catalog::ModelCapabilityFlags {
            image_generation: true,
            ..Default::default()
        },
        ..Default::default()
    };
    let anthropic_caps = resolve_model_capabilities(
        &mut anthropic_policy,
        ProviderTransportKind::AnthropicMessages,
    );
    assert!(anthropic_caps
        .intrinsic
        .output_modalities
        .contains(&holon_model_catalog::ModelModality::Image));
    assert!(!anthropic_caps.transport.image_output);
    assert!(!anthropic_caps.image_output);
    assert!(!anthropic_caps.supports(ModelRouteCapability::ImageGeneration));
    assert_eq!(
        anthropic_policy.evidence.constraints,
        [ModelMetadataConstraint {
            field: ModelMetadataField::ImageGeneration,
            kind: ModelMetadataConstraintKind::Disabled,
            source: ModelMetadataConstraintSource::TransportCapability,
            requested: "true".into(),
            effective: "false".into(),
        }],
        "case=anthropic_disables_image_output"
    );

    let mut eval_policy = ResolvedRuntimeModelPolicy {
        capabilities: holon_model_catalog::ModelCapabilityFlags {
            image_input: true,
            image_generation: true,
            ..Default::default()
        },
        ..Default::default()
    };
    for _ in 0..2 {
        let caps =
            resolve_model_capabilities(&mut eval_policy, ProviderTransportKind::AiEvaluationModel);
        assert!(!caps.image_input);
        assert!(!caps.image_output);
    }
    assert_eq!(
        eval_policy.evidence.constraints,
        [
            ModelMetadataConstraint {
                field: ModelMetadataField::ImageInput,
                kind: ModelMetadataConstraintKind::Disabled,
                source: ModelMetadataConstraintSource::TransportCapability,
                requested: "true".into(),
                effective: "false".into(),
            },
            ModelMetadataConstraint {
                field: ModelMetadataField::ImageGeneration,
                kind: ModelMetadataConstraintKind::Disabled,
                source: ModelMetadataConstraintSource::TransportCapability,
                requested: "true".into(),
                effective: "false".into(),
            },
        ],
        "case=idempotent_transport_constraints"
    );

    let mut inactive_policy = ResolvedRuntimeModelPolicy::default();
    let inactive_caps = resolve_model_capabilities(
        &mut inactive_policy,
        ProviderTransportKind::GeminiGenerateContent,
    );
    assert!(!inactive_caps.image_input);
    assert!(!inactive_caps.image_output);
    assert!(
        inactive_policy.evidence.constraints.is_empty(),
        "case=inactive_constraints_omitted"
    );
}

#[test]
fn gemini_transport_supports_vision_without_unimplemented_reasoning_controls() {
    let catalog = holon_model_catalog::BuiltInModelCatalog::new();
    let mut policy = catalog.resolve_policy(
        &ModelRef::parse("gemini/gemini-3.5-flash").unwrap(),
        &HashMap::new(),
        &HashMap::new(),
        None,
        &crate::ContextConfig::default(),
        8192,
    );

    assert!(policy.capabilities.image_input);
    assert!(policy.capabilities.supports_reasoning);
    assert!(policy.reasoning_effort_options.is_empty());

    let capabilities =
        resolve_model_capabilities(&mut policy, ProviderTransportKind::GeminiGenerateContent);
    assert!(capabilities.transport.image_input);
    assert!(capabilities.image_input);
    assert!(capabilities.supports(ModelRouteCapability::VisionObservation));
    assert!(capabilities
        .endpoint
        .accepted_parameters
        .iter()
        .all(|parameter| parameter.name != "reasoning_effort"));
}

#[test]
fn resolved_capabilities_preserve_reasoning_effort_allowed_values() {
    let mut policy = ResolvedRuntimeModelPolicy {
        reasoning_effort_options: vec!["low".into(), "high".into()],
        ..Default::default()
    };

    let capabilities =
        resolve_model_capabilities(&mut policy, ProviderTransportKind::OpenAiResponses);

    assert_eq!(
        capabilities.endpoint.accepted_parameters,
        vec![
            holon_model_catalog::ModelParameterSupport {
                name: "reasoning_effort".into(),
                allowed_values: vec!["low".into(), "high".into()],
            },
            holon_model_catalog::ModelParameterSupport {
                name: "max_output_tokens".into(),
                allowed_values: Vec::new(),
            },
        ]
    );
}

#[test]
fn model_route_ref_round_trips_slashes_and_compact_display_omits_only_default_endpoint() {
    let default_route =
        ModelRouteRef::parse("openrouter@default/anthropic/claude-3.5-sonnet").unwrap();
    assert_eq!(default_route.provider.as_str(), "openrouter");
    assert_eq!(default_route.endpoint.as_str(), "default");
    assert_eq!(default_route.model, "anthropic/claude-3.5-sonnet");
    assert_eq!(
        default_route.as_compact_display(),
        "openrouter/anthropic/claude-3.5-sonnet"
    );
    assert_eq!(
        default_route.as_string(),
        "openrouter@default/anthropic/claude-3.5-sonnet"
    );
    assert_eq!(
        serde_json::to_string(&default_route).unwrap(),
        r#""openrouter@default/anthropic/claude-3.5-sonnet""#
    );

    for (raw, expected_compact) in [
        ("volcengine@plan/glm-5.2", "volcengine@plan/glm-5.2"),
        (
            "dashscope@token-plan/qwen3.7-max",
            "dashscope@token-plan/qwen3.7-max",
        ),
    ] {
        let route = ModelRouteRef::parse(raw).unwrap();
        assert_eq!(route.as_compact_display(), expected_compact, "raw={raw}");
    }
}

#[test]
fn opencode_go_standard_refs_use_messages_and_preserve_explicit_routes() {
    for model in ["glm-5.3-flash", "minimax-m3", "gpt-6-luna", "future-model"] {
        let standard = ModelRouteRef::parse_compatible(&format!("opencode-go/{model}")).unwrap();
        assert_eq!(standard.endpoint.as_str(), "messages");
        for endpoint in ["default", "messages", "responses"] {
            let explicit = format!("opencode-go@{endpoint}/{model}");
            let route = ModelRouteRef::parse_compatible(&explicit).unwrap();
            assert_eq!(route.as_string(), explicit);
            assert_eq!(
                ModelRouteRef::parse_compatible(&route.as_compact_display()).unwrap(),
                route
            );
            let json = serde_json::to_string(&route).unwrap();
            assert_eq!(serde_json::from_str::<ModelRouteRef>(&json).unwrap(), route);
        }
    }
    for (legacy, endpoint) in [("opencode-go-messages", "messages")] {
        let route = ModelRouteRef::parse_compatible(&format!("{legacy}/glm-5.3-flash")).unwrap();
        assert_eq!(route.provider.as_str(), "opencode-go");
        assert_eq!(route.endpoint.as_str(), endpoint);
    }
    let catalog = BuiltInModelCatalog::default();
    // Static Go shells are translation opt-in without native facts, so the
    // provider has no default turn candidate offline; per-model routes stay
    // explicitly selectable.
    assert_eq!(
        catalog.preferred_route_for_provider(&ProviderId::parse("opencode-go").unwrap()),
        None
    );
}

#[test]
fn compatible_model_route_ref_normalizes_legacy_endpoints_aliases_and_serde() {
    for (case, input, provider, endpoint, model) in [
        (
            "legacy_model_with_slash",
            "openrouter/anthropic/claude-3.5-sonnet",
            "openrouter",
            "default",
            "anthropic/claude-3.5-sonnet",
        ),
        (
            "builtin_endpoint_upgrade",
            "volcengine-image-openai/doubao-seedream-5.0-lite",
            "volcengine",
            "default",
            "doubao-seedream-5.0-lite",
        ),
        (
            "legacy_plan_provider_upgrade",
            "dashscope-token-plan/qwen3.7-max",
            "dashscope",
            "token-plan",
            "qwen3.7-max",
        ),
        (
            "endpoint_preserved_across_model_alias",
            "dashscope-token-plan/qwen-3.7",
            "dashscope",
            "token-plan",
            "qwen3.7-max",
        ),
    ] {
        let route_ref = ModelRouteRef::parse_compatible(input).unwrap();
        assert_eq!(route_ref.provider.as_str(), provider, "case={case}");
        assert_eq!(route_ref.endpoint.as_str(), endpoint, "case={case}");
        assert_eq!(route_ref.model, model, "case={case}");
    }

    let deserialized: ModelRouteRef =
        serde_json::from_str(r#""anthropic/claude-sonnet-4""#).unwrap();
    assert_eq!(
        serde_json::to_string(&deserialized).unwrap(),
        r#""anthropic@default/claude-sonnet-4""#
    );
}

#[test]
fn compatible_model_route_ref_rejects_malformed_inputs_and_reports_formats() {
    for value in [
        "openai@/gpt-5.4",
        "openai@@default/gpt-5.4",
        "openai@default/",
        "not-a-model-ref",
    ] {
        let error = ModelRouteRef::parse_compatible(value)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("expected provider@endpoint/model or legacy provider/model"),
            "unexpected error for {value}: {error}"
        );
    }
}

#[test]
fn parse_fallback_entry_list_handles_json_csv_auto_and_empty_error() {
    let codex_gpt5 =
        FallbackEntry::Route(ModelRouteRef::parse("openai-codex@default/gpt-5").unwrap());
    let sonnet4 =
        FallbackEntry::Route(ModelRouteRef::parse("anthropic@default/claude-sonnet-4").unwrap());

    for (case, input, expected) in [
        (
            "json_array",
            r#"["openai-codex/gpt-5","anthropic/claude-sonnet-4"]"#,
            vec![codex_gpt5.clone(), sonnet4.clone()],
        ),
        (
            "json_auto_marker",
            r#"["auto","openai-codex/gpt-5"]"#,
            vec![FallbackEntry::Auto, codex_gpt5.clone()],
        ),
        (
            "csv_case_insensitive_auto",
            "AUTO, anthropic/claude-sonnet-4",
            vec![FallbackEntry::Auto, sonnet4.clone()],
        ),
        (
            "csv_routes",
            "openai-codex/gpt-5, anthropic/claude-sonnet-4",
            vec![codex_gpt5, sonnet4],
        ),
    ] {
        assert_eq!(
            parse_fallback_entry_list(input).unwrap(),
            expected,
            "case={case}"
        );
    }

    assert!(
        parse_fallback_entry_list("[]").is_err(),
        "case=empty_json_array"
    );
}
