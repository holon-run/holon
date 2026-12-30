use std::{
    collections::HashMap,
    path::PathBuf,
    time::{Duration, Instant},
};

use holon_config::{
    built_in_provider_registry_with_settings, provider_registry_for_tests, ModelRef, ModelRouteRef,
    ProviderId,
};
use holon_model_catalog::{BuiltInModelMetadata, ModelMetadataSource, ModelRuntimeOverride};
use holon_provider::model_discovery::ProviderModelDiscoveryCache;

use super::RuntimeModelCatalog;
use crate::tests::support::TestConfig;

fn test_config(openai_key: Option<&str>) -> TestConfig {
    let mut config = TestConfig::new(
        "openai/gpt-5.4",
        &["anthropic/claude-sonnet-4-6"],
        openai_key,
        Some("anthropic-token"),
        false,
    );
    config.providers =
        provider_registry_for_tests(openai_key, Some("anthropic-token"), PathBuf::new());
    config
}

fn resolved_model_availability(config: &TestConfig) -> Vec<super::ResolvedModelAvailability> {
    super::resolved_model_availability(&config.into())
}

fn resolved_model_providers(config: &TestConfig) -> Vec<super::ModelProviderEntry> {
    super::resolved_model_providers(&config.into())
}

fn resolved_route_availability(
    config: &TestConfig,
    route: &ModelRouteRef,
) -> Option<super::ResolvedModelAvailability> {
    super::resolved_route_availability(&config.into(), route)
}

fn resolved_provider_models(config: &TestConfig, provider: &str) -> Vec<super::ProviderModelEntry> {
    super::resolved_provider_models(&config.into(), provider)
}

fn resolved_model_providers_from_availability_for_runtime(
    config: Option<&TestConfig>,
    models: &[super::ResolvedModelAvailability],
) -> Vec<super::ModelProviderEntry> {
    super::resolved_model_providers_from_availability_for_runtime(
        config.map(Into::into).as_ref(),
        models,
    )
}

fn provider_doctor(config: &TestConfig) -> serde_json::Value {
    super::provider_doctor(
        &config.into(),
        || serde_json::Value::Null,
        || serde_json::Value::Null,
    )
}

#[test]
fn opencode_go_responses_only_models_stay_members_without_native_routes() {
    // #4789: no `opencode-go@responses` endpoint is registered, so the
    // Responses protocol must not confirm native metadata. Responses-only
    // models stay members without native limits, the `@responses` route
    // stays unresolvable, and listings must not show a phantom duplicate
    // `model_ref` entry falling back to `@default`.
    let mut fixture = test_config(None);
    let built_ins = built_in_provider_registry_with_settings(&HashMap::new()).unwrap();
    for legacy_provider in ["opencode-go", "opencode-go-messages"] {
        let provider = ProviderId::parse(legacy_provider).unwrap();
        fixture
            .providers
            .insert(provider.clone(), built_ins.get(&provider).unwrap().clone());
    }
    let opencode = ProviderId::parse("opencode-go").unwrap();
    let responses_only = [
        "grok-4.7",
        "gpt-6-luna",
        "gpt-5.6-luna",
        "muse-spark-1.2-contributor",
        "muse-spark-1.3-contributor",
    ];
    // Discovery cache as the fixed decoder records it: the listing
    // declares only the Responses protocol, which is not confirmable, so
    // the entries carry membership without an endpoint or native limits.
    fixture.model_discovery_cache.providers.insert(
        holon_provider::model_discovery::ModelDiscoveryCacheKey::new(
            opencode.clone(),
            holon_config::ProviderEndpointId::default_endpoint(),
        ),
        ProviderModelDiscoveryCache {
            provider: opencode.clone(),
            fetched_at: "2026-01-01T00:00:00Z".parse().unwrap(),
            source_url: Some("https://opencode.ai/inference/go/v1/models".into()),
            response_hash: Some("sha256:test".into()),
            models: responses_only
                .iter()
                .map(|id| BuiltInModelMetadata {
                    advertised_metadata: None,
                    model_ref: ModelRef::parse(&format!("opencode-go/{id}")).unwrap(),
                    display_name: (*id).into(),
                    description: "Remote discovered OpenCode Go model.".into(),
                    context_window_tokens: None,
                    effective_context_window_percent: 95,
                    auto_compact_token_limit: None,
                    default_max_output_tokens: None,
                    max_output_tokens_upper_limit: None,
                    default_verbosity: None,
                    tool_output_truncation_estimated_tokens: None,
                    capabilities: Default::default(),
                    reasoning_effort_options: Vec::new(),
                    source: ModelMetadataSource::RemoteDiscovered,
                    endpoint: None,
                })
                .collect(),
        },
    );

    let entries = resolved_provider_models(&fixture, "opencode-go");
    for id in responses_only {
        let model_entries: Vec<_> = entries.iter().filter(|entry| entry.id == id).collect();
        assert_eq!(
            model_entries.len(),
            1,
            "{id} must appear exactly once in `config models list`"
        );
        let entry = model_entries[0];
        assert_eq!(entry.metadata_source, "remote_discovered", "{id}");
        assert_eq!(
            entry.policy.source,
            ModelMetadataSource::RemoteDiscovered,
            "{id}"
        );
        assert_eq!(entry.policy.context_window_tokens, None, "{id}");
        assert_eq!(entry.policy.max_output_tokens_upper_limit, None, "{id}");
        assert_eq!(
            entry.policy.capabilities,
            holon_model_catalog::ModelCapabilityFlags::default(),
            "{id}"
        );
    }
    assert!(
        entries
            .windows(2)
            .all(|pair| pair[0].model_ref != pair[1].model_ref),
        "no two entries may share a model_ref"
    );

    let catalog = RuntimeModelCatalog::from_config(&fixture);
    let context = fixture.context.clone();
    assert!(
        catalog
            .resolve_explicit_model_route(
                &context,
                &ModelRouteRef::parse("opencode-go@responses/grok-4.7").unwrap(),
                holon_config::ModelRouteCapability::Turn,
            )
            .is_none(),
        "the unregistered responses endpoint must stay unresolvable"
    );
    // The reviewed translated path still resolves responses-only members.
    let translated = catalog
        .resolve_model_route(
            &context,
            &ModelRef::parse("opencode-go/grok-4.7").unwrap(),
            holon_config::ModelRouteCapability::Turn,
        )
        .expect("translated messages route should resolve");
    assert_eq!(translated.endpoint.provider.as_str(), "opencode-go");
    assert_eq!(translated.endpoint.endpoint.as_str(), "messages");
}

#[test]
fn resolved_model_availability_marks_configured_model_ready() {
    let fixture = test_config(Some("openai-key"));
    let models = resolved_model_availability(&fixture);
    let openai = models
        .iter()
        .find(|entry| entry.model == "openai/gpt-5.4")
        .expect("openai model entry");

    assert!(openai.provider_configured);
    assert!(openai.credential_configured);
    assert!(openai.available);
    assert_eq!(openai.provider_source.as_deref(), Some("built_in"));
    assert_eq!(openai.metadata_source, "conservative_builtin");
    assert_eq!(
        openai.policy.source,
        ModelMetadataSource::ConservativeBuiltin
    );
    let catalog = RuntimeModelCatalog::from_config(&fixture);
    let route = catalog
        .resolve_explicit_model_metadata(&fixture.context.clone(), &fixture.default_model)
        .expect("default OpenAI route should resolve");
    assert_eq!(openai.policy, route.policy);
    assert_eq!(
        openai.resolved_capabilities.as_ref(),
        Some(&route.capabilities)
    );
}

#[test]
fn resolved_route_availability_matches_full_sweep_entry() {
    let fixture = test_config(Some("openai-key"));
    let models = resolved_model_availability(&fixture);
    let mut routes = vec![fixture.default_model.clone()];
    routes.extend(fixture.fallback_models.iter().cloned());

    for route in routes {
        let single = resolved_route_availability(&fixture, &route).expect("route entry");
        let sweep = models
            .iter()
            .find(|entry| {
                entry.model == route.model_ref().as_string()
                    && entry.provider == route.provider.as_str()
                    && entry.endpoint == route.endpoint.as_str()
            })
            .expect("sweep entry");
        assert_eq!(&single, sweep);
    }
}

#[test]
fn resolved_route_availability_skips_routes_outside_the_sweep() {
    let fixture = test_config(Some("openai-key"));
    let unknown =
        ModelRouteRef::parse_compatible("openai/not-a-catalog-model-3776").expect("route");

    assert!(resolved_route_availability(&fixture, &unknown).is_none());
}

fn add_discovered_models(config: &mut TestConfig, count: usize) {
    let models = (0..count)
        .map(|index| BuiltInModelMetadata {
            advertised_metadata: None,
            model_ref: ModelRef::new(ProviderId::openai(), format!("bench-model-{index:04}")),
            display_name: format!("Bench Model {index:04}"),
            description: "synthetic discovery entry for #3776 attribution".into(),
            context_window_tokens: Some(128_000),
            effective_context_window_percent: 100,
            auto_compact_token_limit: None,
            default_max_output_tokens: Some(8_192),
            max_output_tokens_upper_limit: Some(16_384),
            default_verbosity: None,
            tool_output_truncation_estimated_tokens: None,
            capabilities: Default::default(),
            reasoning_effort_options: Vec::new(),
            source: ModelMetadataSource::RemoteDiscovered,
            endpoint: None,
        })
        .collect();
    config.model_discovery_cache.providers.insert(
        holon_provider::model_discovery::ModelDiscoveryCacheKey::new(
            ProviderId::openai(),
            holon_provider::config::ProviderEndpointId::default_endpoint(),
        ),
        ProviderModelDiscoveryCache {
            provider: ProviderId::openai(),
            fetched_at: chrono::Utc::now(),
            source_url: None,
            response_hash: None,
            models,
        },
    );
}

fn median_duration(iterations: usize, mut run: impl FnMut()) -> Duration {
    let mut samples = (0..iterations)
        .map(|_| {
            let started = Instant::now();
            run();
            started.elapsed()
        })
        .collect::<Vec<_>>();
    samples.sort();
    samples[samples.len() / 2]
}

/// Phase 0 attribution for #3776. Ignored by default because it only
/// prints timings; run explicitly with:
/// `cargo test --lib benchmark_model_availability_sweep -- --ignored --nocapture`
#[test]
#[ignore = "#3776 phase 0 attribution, manual run"]
fn benchmark_model_availability_sweep() {
    const DISCOVERED_MODELS: usize = 1_024;

    let mut fixture = test_config(Some("openai-key"));
    add_discovered_models(&mut fixture, DISCOVERED_MODELS);
    let config = &fixture;

    let catalog_build = median_duration(5, || {
        std::hint::black_box(RuntimeModelCatalog::from_config(config));
    });
    let routes = RuntimeModelCatalog::from_config(config).available_model_routes();
    let sweep = median_duration(3, || {
        std::hint::black_box(resolved_model_availability(config));
    });
    let single_route = median_duration(5, || {
        std::hint::black_box(resolved_route_availability(config, &config.default_model));
    });
    let models = resolved_model_availability(config);
    let serialization = median_duration(3, || {
        std::hint::black_box(
            serde_json::to_vec(&serde_json::json!({
                "available_models": RuntimeModelCatalog::from_config(config)
                    .available_models(),
                "model_availability": models,
            }))
            .expect("serialize availability"),
        );
    });
    let body = serde_json::to_vec(&serde_json::json!({
        "available_models": RuntimeModelCatalog::from_config(config).available_models(),
        "model_availability": models,
    }))
    .expect("serialize availability");

    println!("route_count={}", routes.len());
    println!("discovered_models={DISCOVERED_MODELS}");
    println!("catalog_build_ms={:.3}", catalog_build.as_secs_f64() * 1e3);
    println!("sweep_ms={:.3}", sweep.as_secs_f64() * 1e3);
    println!("single_route_ms={:.3}", single_route.as_secs_f64() * 1e3);
    println!(
        "legacy_per_route_catalog_rebuilds_ms={:.3}",
        catalog_build.as_secs_f64() * routes.len() as f64 * 1e3
    );
    println!("serialization_ms={:.3}", serialization.as_secs_f64() * 1e3);
    println!("payload_bytes={}", body.len());
}

#[test]
fn resolved_model_availability_reports_missing_credential() {
    let fixture = test_config(None);
    let models = resolved_model_availability(&fixture);
    let openai = models
        .iter()
        .find(|entry| entry.model == "openai/gpt-5.4")
        .expect("openai model entry");

    assert!(openai.provider_configured);
    assert!(!openai.credential_configured);
    assert!(!openai.available);
    assert_eq!(
        openai.unavailable_reason.as_deref(),
        Some("credential_missing")
    );
    assert_eq!(openai.failure_disposition.as_deref(), Some("fail_fast"));
}

#[test]
fn resolved_model_availability_preserves_external_cli_config_errors() {
    let mut fixture = test_config(Some("openai-key"));
    fixture
        .providers
        .get_mut(&ProviderId::openai_codex())
        .expect("openai codex provider")
        .codex_home = None;

    let models = resolved_model_availability(&fixture);
    let codex = models
        .iter()
        .find(|entry| entry.model == "openai-codex/gpt-6-sol")
        .expect("openai codex model entry");

    assert!(codex.provider_configured);
    assert!(!codex.available);
    assert_ne!(
        codex.unavailable_reason.as_deref(),
        Some("credential_missing")
    );
    assert!(codex
        .unavailable_reason
        .as_deref()
        .unwrap_or_default()
        .contains("codex_home"));
}

#[test]
fn resolved_model_availability_includes_config_catalog_models() {
    let mut fixture = test_config(Some("openai-key"));
    let config = &mut fixture;
    config.validated_model_overrides.insert(
        ModelRef::new(ProviderId::openai(), "custom-model"),
        ModelRuntimeOverride {
            display_name: Some("Custom Model".into()),
            runtime_max_output_tokens: Some(1024),
            ..Default::default()
        },
    );

    let models = resolved_model_availability(&config);
    let custom = models
        .iter()
        .find(|entry| entry.model == "openai/custom-model")
        .expect("custom model entry");

    assert_eq!(custom.display_name, "Custom Model");
    assert_eq!(custom.metadata_source, "config_override");
    assert!(custom.available);
    assert_eq!(custom.policy.runtime_max_output_tokens, 1024);
}

#[test]
fn resolved_model_providers_groups_models_by_provider() {
    let fixture = test_config(Some("openai-key"));
    let providers = resolved_model_providers(&fixture);
    let openai = providers
        .iter()
        .find(|entry| entry.id == "openai")
        .expect("openai provider entry");

    assert!(openai.provider_configured);
    assert!(openai.credential_configured);
    assert_eq!(openai.default_model.as_deref(), Some("gpt-5.4"));
    assert!(openai.model_count > 0);
    assert_eq!(
        openai.availability,
        holon_domain::ModelProviderAvailability::Available
    );
}

#[test]
fn resolved_model_providers_keep_display_names_for_empty_configured_groups() {
    let fixture = test_config(Some("openai-key"));
    let providers = resolved_model_providers_from_availability_for_runtime(Some(&fixture), &[]);
    let openai = providers
        .iter()
        .find(|entry| entry.id == "openai")
        .expect("configured openai provider entry");

    assert_eq!(openai.model_count, 0);
    assert_eq!(openai.display_name.as_deref(), Some("openai"));
}

#[test]
fn resolved_provider_models_returns_models_for_one_provider() {
    let fixture = test_config(Some("openai-key"));
    let models = resolved_provider_models(&fixture, "openai");
    let openai = models
        .iter()
        .find(|entry| entry.model_ref == "openai@default/gpt-5.4")
        .expect("openai model entry");

    assert_eq!(openai.provider, "openai");
    assert_eq!(openai.id, "gpt-5.4");
    assert!(openai.selectable);
    assert_eq!(
        openai.availability,
        holon_domain::ModelAvailability::Available
    );
    assert!(openai
        .supported_parameters
        .iter()
        .any(|parameter| parameter == "reasoning_effort"));
    assert!(openai
        .supported_parameters
        .iter()
        .any(|parameter| parameter == "max_output_tokens"));
    let reasoning_effort = openai
        .parameter_contracts
        .iter()
        .find(|parameter| parameter.name == "reasoning_effort")
        .expect("resolved reasoning effort contract");
    assert_eq!(
        reasoning_effort.allowed_values,
        vec!["low", "medium", "high", "xhigh"]
    );
}

#[test]
fn media_discovery_builds_the_operation_not_an_agent_turn() {
    let mut fixture = test_config(Some("openai-key"));
    fixture.validated_model_overrides.insert(
        ModelRef::parse("openai/gpt-image-2").unwrap(),
        ModelRuntimeOverride {
            capabilities: Some(holon_model_catalog::ModelCapabilityOverride {
                agent_turn: Some(false),
                ..Default::default()
            }),
            ..Default::default()
        },
    );
    let models = resolved_provider_models(&fixture, "openai");
    let image = models
        .iter()
        .find(|entry| entry.id == "gpt-image-2")
        .unwrap();
    assert!(!image.selectable);
    assert_eq!(
        image.media.image_output,
        super::super::media::MediaSupport::Supported
    );
    assert!(image.media.generate_image.call_selectable);
    assert_eq!(image.model_ref, "openai@default/gpt-image-2");
    let contract = image.media.image_generation_contract.as_ref().unwrap();
    assert_eq!(contract.route, image.model_ref);
    let providers = resolved_model_providers(&fixture);
    let openai = providers.iter().find(|entry| entry.id == "openai").unwrap();
    assert!(openai.media.generate_image_selectable_models > 0);
    assert_eq!(
        openai.media.image_output,
        super::super::media::MediaSupport::Supported
    );
}

#[test]
fn media_discovery_keeps_capability_when_credentials_are_missing() {
    let fixture = test_config(None);
    let models = resolved_provider_models(&fixture, "openai");
    let image = models
        .iter()
        .find(|entry| entry.id == "gpt-image-2")
        .unwrap();
    assert_eq!(
        image.media.image_output,
        super::super::media::MediaSupport::Supported
    );
    assert!(!image.media.generate_image.call_selectable);
    assert_eq!(
        image.media.generate_image.unavailable_reason.as_deref(),
        Some("credential_missing")
    );
    assert!(image.media.image_generation_contract.is_some());
}

#[test]
fn gpt_6_3_astra_generate_image_discovery_keeps_codex_gated() {
    let fixture = test_config(Some("openai-key"));
    let openai_models = resolved_provider_models(&fixture, "openai");
    let openai_astra = openai_models
        .iter()
        .find(|entry| entry.model_ref == "openai@default/gpt-6.3-astra")
        .expect("openai@default/gpt-6.3-astra entry");
    assert_eq!(openai_astra.metadata_source, "built_in_catalog");
    assert_eq!(
        openai_astra.media.image_output,
        super::super::media::MediaSupport::Supported
    );
    assert!(openai_astra.media.generate_image.call_selectable);
    assert_eq!(openai_astra.media.generate_image.unavailable_reason, None);

    let codex_models = resolved_provider_models(&fixture, "openai-codex");
    let codex_astra = codex_models
        .iter()
        .find(|entry| entry.model_ref == "openai-codex@default/gpt-6.3-astra")
        .expect("openai-codex@default/gpt-6.3-astra entry");
    assert_eq!(
        codex_astra.media.image_output,
        super::super::media::MediaSupport::Unsupported
    );
    assert!(!codex_astra.media.generate_image.call_selectable);
    assert_eq!(
        codex_astra
            .media
            .generate_image
            .unavailable_reason
            .as_deref(),
        Some("media_capability_mismatch")
    );
}

#[test]
fn resolved_provider_models_includes_codex_reasoning_contract_models() {
    struct CodexContractCase {
        case: &'static str,
        model_ref: &'static str,
        id: &'static str,
        parallel_tool_calls: Option<bool>,
        agent_turn: Option<bool>,
    }

    let cases = [
        CodexContractCase {
            case: "astra",
            model_ref: "openai-codex@default/gpt-6-astra",
            id: "gpt-6-astra",
            parallel_tool_calls: Some(true),
            agent_turn: None,
        },
        CodexContractCase {
            case: "sol",
            model_ref: "openai-codex@default/gpt-6-sol",
            id: "gpt-6-sol",
            parallel_tool_calls: None,
            agent_turn: Some(true),
        },
    ];

    for CodexContractCase {
        case,
        model_ref,
        id,
        parallel_tool_calls,
        agent_turn,
    } in cases
    {
        let fixture = test_config(Some("openai-key"));
        let models = resolved_provider_models(&fixture, "openai-codex");
        let entry = models
            .iter()
            .find(|entry| entry.model_ref == model_ref)
            .unwrap_or_else(|| panic!("case={}: Codex model entry", case));

        assert_eq!(entry.provider, "openai-codex", "case={case}: provider");
        assert_eq!(entry.id, id, "case={case}: id");
        assert_eq!(
            entry.metadata_source, "built_in_catalog",
            "case={case}: metadata_source"
        );
        assert_eq!(
            entry.policy.context_window_tokens,
            Some(272_000),
            "case={case}: context_window_tokens"
        );
        if let Some(expected) = parallel_tool_calls {
            assert_eq!(
                entry.policy.capabilities.parallel_tool_calls, expected,
                "case={case}: parallel_tool_calls"
            );
        }
        if let Some(expected) = agent_turn {
            assert_eq!(
                entry.policy.capabilities.agent_turn, expected,
                "case={case}: agent_turn"
            );
        }
        assert!(
            entry.policy.capabilities.image_input,
            "case={case}: image_input"
        );
        assert!(
            entry.policy.capabilities.image_generation,
            "case={case}: image_generation"
        );
        assert!(
            entry.policy.capabilities.interactive_exec,
            "case={case}: interactive_exec"
        );
        assert!(
            entry.policy.capabilities.supports_reasoning,
            "case={case}: supports_reasoning"
        );
        assert_eq!(
            entry.policy.reasoning_effort_options,
            vec!["low", "medium", "high", "xhigh", "max"],
            "case={case}: reasoning_effort_options"
        );
        let reasoning_effort = entry
            .parameter_contracts
            .iter()
            .find(|parameter| parameter.name == "reasoning_effort")
            .unwrap_or_else(|| panic!("case={}: reasoning effort contract", case));
        assert_eq!(
            reasoning_effort.allowed_values,
            vec!["low", "medium", "high", "xhigh", "max"],
            "case={case}: allowed_values"
        );
    }
}

#[test]
fn resolved_model_projection_preserves_canonical_provider_endpoint_and_route_provider() {
    let mut fixture = test_config(Some("openai-key"));
    let route_provider = ProviderId::parse("volcengine").unwrap();
    let built_ins =
        holon_config::built_in_provider_registry_with_settings(&std::collections::HashMap::from([
            (
                "VOLCENGINE_API_KEY".to_string(),
                "volcengine-key".to_string(),
            ),
        ]))
        .unwrap();
    fixture.providers.insert(
        route_provider.clone(),
        built_ins.get(&route_provider).unwrap().clone(),
    );
    fixture.image_generation_model = Some(
        holon_config::ModelRouteRef::parse_compatible("volcengine/doubao-seedream-5.0-lite")
            .unwrap(),
    );

    let availability = resolved_model_availability(&fixture);
    let seedream = availability
        .iter()
        .find(|entry| entry.model == "volcengine/doubao-seedream-5.0-lite")
        .expect("canonical Volcengine model");
    assert_eq!(seedream.provider, "volcengine");
    assert_eq!(seedream.provider_family, "volcengine");
    assert_eq!(seedream.endpoint, "default");
    assert_eq!(seedream.route_provider, "volcengine");
    assert!(seedream.policy.capabilities.image_generation);

    let providers = resolved_model_providers(&fixture);
    let volcengine = providers
        .iter()
        .find(|entry| entry.provider_family == "volcengine" && entry.endpoint == "default")
        .expect("Volcengine default provider");
    assert_eq!(volcengine.id, "volcengine");
    assert_eq!(volcengine.route_provider, "volcengine");

    let models = resolved_provider_models(&fixture, "volcengine");
    assert!(models.iter().any(|entry| {
        entry.model_ref == "volcengine@default/doubao-seedream-5.0-lite"
            && entry.provider_family == "volcengine"
            && entry.endpoint == "default"
            && entry.route_provider == "volcengine"
    }));
}

#[test]
fn resolved_model_availability_expands_same_model_across_default_and_plan_endpoints() {
    let mut fixture = test_config(Some("openai-key"));
    let built_ins =
        holon_config::built_in_provider_registry_with_settings(&std::collections::HashMap::from([
            (
                "DASHSCOPE_API_KEY".to_string(),
                "dashscope-default-key".to_string(),
            ),
            (
                "DASHSCOPE_TOKEN_PLAN_API_KEY".to_string(),
                "dashscope-plan-key".to_string(),
            ),
        ]))
        .unwrap();
    let default_provider = ProviderId::parse("dashscope").unwrap();
    let plan_provider = ProviderId::parse("dashscope-token-plan").unwrap();
    fixture.providers.insert(
        default_provider.clone(),
        built_ins.get(&default_provider).unwrap().clone(),
    );
    fixture.providers.insert(
        plan_provider.clone(),
        built_ins.get(&plan_provider).unwrap().clone(),
    );

    let availability = resolved_model_availability(&fixture);

    // A model that exists on both default and token-plan should produce
    // separate availability entries for each endpoint.
    let default_entries: Vec<_> = availability
        .iter()
        .filter(|entry| entry.endpoint == "default" && entry.provider_family == "dashscope")
        .collect();
    let plan_entries: Vec<_> = availability
        .iter()
        .filter(|entry| entry.endpoint == "token-plan" && entry.provider_family == "dashscope")
        .collect();
    assert!(
        !default_entries.is_empty(),
        "dashscope default endpoint should have models"
    );
    assert!(
        !plan_entries.is_empty(),
        "dashscope token-plan endpoint should have models"
    );

    // Verify the same canonical model appears on both endpoints if it's in both catalogs.
    let default_models: std::collections::HashSet<_> =
        default_entries.iter().map(|e| e.model.as_str()).collect();
    let plan_models: std::collections::HashSet<_> =
        plan_entries.iter().map(|e| e.model.as_str()).collect();
    let shared = default_models.intersection(&plan_models).count();
    // At least some models should be shared between the two endpoints,
    // proving that canonical-model dedup no longer collapses routes.
    assert!(
        shared > 0,
        "expected shared models across endpoints, got none"
    );
}

#[test]
fn resolved_model_availability_preserves_volcengine_plan_vision_capability() {
    let mut fixture = test_config(Some("openai-key"));
    let built_ins =
        holon_config::built_in_provider_registry_with_settings(&std::collections::HashMap::from([
            (
                "VOLCENGINE_AGENT_API_KEY".to_string(),
                "volcengine-plan-key".to_string(),
            ),
        ]))
        .unwrap();
    let route_provider = ProviderId::parse("volcengine-agent").unwrap();
    fixture.providers.insert(
        route_provider.clone(),
        built_ins.get(&route_provider).unwrap().clone(),
    );

    let availability = resolved_model_availability(&fixture);
    let pro = availability
        .iter()
        .find(|entry| {
            entry.model == "volcengine/doubao-seed-2-0-pro-260215" && entry.endpoint == "plan"
        })
        .expect("Volcengine plan Doubao Pro availability");

    assert!(pro.available);
    assert_eq!(pro.route_provider, "volcengine-agent");
    assert!(pro.policy.capabilities.supports_reasoning);
    assert!(pro.policy.capabilities.image_input);
    assert!(pro
        .resolved_capabilities
        .as_ref()
        .is_some_and(|capabilities| capabilities.image_input));
}

#[test]
fn provider_doctor_includes_chain_model_availability() {
    let fixture = test_config(Some("openai-key"));
    let doctor = provider_doctor(&fixture);
    let models = doctor["model_availability"]
        .as_array()
        .expect("model availability array");

    assert!(models
        .iter()
        .any(|entry| entry["model"].as_str() == Some("openai/gpt-5.4")
            && entry["available"].as_bool() == Some(true)));
}

#[test]
fn provider_doctor_warns_for_remote_cleartext_unauthenticated_endpoint() {
    let mut fixture = test_config(Some("openai-key"));
    let ollama_id = ProviderId::parse("ollama").unwrap();
    let mut built_ins = built_in_provider_registry_with_settings(&HashMap::new()).unwrap();
    fixture
        .providers
        .insert(ollama_id.clone(), built_ins.remove(&ollama_id).unwrap());
    fixture.default_model = ModelRouteRef::parse_compatible("ollama/qwen3.8:latest").unwrap();
    let ollama = fixture
        .providers
        .get_mut(&ollama_id)
        .expect("ollama provider");
    ollama.base_url = "http://192.0.2.10:11434".into();

    let doctor = provider_doctor(&fixture);
    let warning = doctor["providers"][0]["settings"]["security_warnings"][0]
        .as_str()
        .expect("security warning");
    assert!(warning.contains("remote, cleartext HTTP, and unauthenticated"));
}

/// Regression for #4788: the `opencode-go:messages` view lost its
/// discovered models because the catalog treated the `StaticOnly`
/// sub-endpoint as a discovery blocker. Discovery is a route-provider
/// level property, so the messages view keeps the listing entries the
/// main `opencode-go` entry discovered.
#[test]
fn opencode_go_messages_view_serves_route_provider_discovered_models() {
    let mut fixture = test_config(Some("openai-key"));
    let opencode = ProviderId::parse("opencode-go").unwrap();
    let sub_endpoint = ProviderId::parse("opencode-go-messages").unwrap();
    let built_ins = built_in_provider_registry_with_settings(&HashMap::new()).unwrap();
    for provider in [&opencode, &sub_endpoint] {
        fixture
            .providers
            .insert(provider.clone(), built_ins.get(provider).unwrap().clone());
    }
    // A route reference to the main entry opts the route provider into
    // automatic discovery.
    fixture.default_model =
        ModelRouteRef::parse_compatible("opencode-go@default/qwen4-max").unwrap();

    let messages_endpoint = holon_provider::config::ProviderEndpointId::parse("messages").unwrap();
    let models = [
        ("qwen4-max", 1_000_000usize, 262_144u32),
        ("claude-haiku-5-5", 1_000_000, 128_000),
        ("kimi-k3.1-pro", 262_144, 65_536),
        ("gpt-6.2-sol", 400_000, 128_000),
        ("glm-5.3", 200_000, 65_536),
        ("glm-5.3-air", 128_000, 32_768),
    ]
    .into_iter()
    .map(|(id, context, output)| BuiltInModelMetadata {
        advertised_metadata: None,
        model_ref: ModelRef::new(opencode.clone(), id.to_string()),
        display_name: id.to_string(),
        description: "Remote discovered OpenCode Go model.".into(),
        context_window_tokens: Some(context),
        effective_context_window_percent: 95,
        auto_compact_token_limit: None,
        default_max_output_tokens: None,
        max_output_tokens_upper_limit: Some(output),
        default_verbosity: None,
        tool_output_truncation_estimated_tokens: None,
        capabilities: Default::default(),
        reasoning_effort_options: Vec::new(),
        source: ModelMetadataSource::RemoteDiscovered,
        endpoint: Some(messages_endpoint.clone()),
    })
    .collect();
    fixture.model_discovery_cache.providers.insert(
        holon_provider::model_discovery::ModelDiscoveryCacheKey::new(
            opencode.clone(),
            holon_provider::config::ProviderEndpointId::default_endpoint(),
        ),
        ProviderModelDiscoveryCache {
            provider: opencode.clone(),
            fetched_at: chrono::Utc::now(),
            source_url: Some("https://opencode.ai/inference/go/v1/models".into()),
            response_hash: Some("sha256:test".into()),
            models,
        },
    );

    let messages = resolved_provider_models(&fixture, "opencode-go:messages");
    let remote = messages
        .iter()
        .filter(|entry| entry.metadata_source == "remote_discovered")
        .count();
    assert!(
        remote >= 6,
        "the messages view keeps its route-provider discovered models, found {remote}"
    );
    let qwen = messages
        .iter()
        .find(|entry| entry.id == "qwen4-max")
        .expect("qwen4-max visible on the messages view");
    assert_eq!(qwen.endpoint, "messages");
    assert_eq!(qwen.metadata_source, "remote_discovered");
    assert_eq!(qwen.policy.context_window_tokens, Some(1_000_000));
    assert_eq!(qwen.policy.max_output_tokens_upper_limit, Some(262_144));
    let haiku = messages
        .iter()
        .find(|entry| entry.id == "claude-haiku-5-5")
        .expect("claude-haiku-5-5 visible on the messages view");
    assert_eq!(haiku.policy.context_window_tokens, Some(1_000_000));
    assert_eq!(haiku.policy.max_output_tokens_upper_limit, Some(128_000));

    let providers = resolved_model_providers(&fixture);
    let messages_provider = providers
        .iter()
        .find(|entry| entry.id == "opencode-go:messages")
        .expect("opencode-go:messages provider group");
    assert!(
        messages_provider.discovered_model_count > 0,
        "the messages provider group reports discovered models"
    );
}
