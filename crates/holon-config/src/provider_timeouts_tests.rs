use super::*;
use holon_domain::model_values::MAX_PROVIDER_TIMEOUT_SECS;

#[test]
fn toml_and_json_parse_provider_and_endpoint_timeouts_and_preserve_on_normalization() {
    let config: HolonConfigFile = toml::from_str(
        r#"
[providers.llamacpp]
transport = "anthropic_messages"
base_url = "http://127.0.0.1:9931"

[providers.llamacpp.auth]
source = "none"
kind = "none"

[providers.llamacpp.timeouts]
text_headers_secs = 720
idle_ms = 450000

[providers.llamacpp.endpoints.slow.timeouts]
text_headers_secs = 1200
total_secs = 1800

[providers.llamacpp.plans.slow]
endpoint = "slow"
"#,
    )
    .unwrap();

    let llamacpp_id = ProviderId::parse("llamacpp").unwrap();
    let slow_ep = ProviderEndpointId::parse("slow").unwrap();
    validate_provider_config(&llamacpp_id, &config.providers[&llamacpp_id]).unwrap();

    // An endpoint containing only `timeouts` must NOT be dropped as empty on load.
    let mut normalized = config.clone();
    normalize_loaded_config(&mut normalized);
    assert!(normalized.providers[&llamacpp_id]
        .endpoints
        .contains_key(&slow_ep));

    // Roundtrip through JSON keeps all configured fields and omits unset ones.
    let json = serde_json::to_string(&normalized).unwrap();
    let decoded: HolonConfigFile = serde_json::from_str(&json).unwrap();
    assert_eq!(
        decoded.providers[&llamacpp_id].timeouts,
        ProviderTimeoutsConfig {
            text_headers_secs: Some(720),
            idle_ms: Some(450_000),
            ..Default::default()
        }
    );
    assert_eq!(
        decoded.providers[&llamacpp_id].endpoints[&slow_ep].timeouts,
        ProviderTimeoutsConfig {
            text_headers_secs: Some(1200),
            total_secs: Some(1800),
            ..Default::default()
        }
    );
}

#[test]
fn config_file_rejects_zero_invalid_and_overflow_timeouts_with_field_location() {
    let base_toml = |body: &str| {
        format!(
            r#"
[providers.llamacpp]
transport = "anthropic_messages"
base_url = "http://127.0.0.1:9931"

[providers.llamacpp.auth]
source = "none"
kind = "none"

{body}
"#
        )
    };

    for (field, raw) in [
        ("connect_secs", "0"),
        ("request_secs", "-5"),
        ("text_headers_secs", "\"600\""),
        ("body_secs", "1.5"),
        ("idle_ms", "0"),
        ("total_secs", "false"),
        ("connect_secs", &(MAX_PROVIDER_TIMEOUT_SECS + 1).to_string()),
        ("idle_ms", "18446744073709551616"), // u64::MAX + 1 overflows representable u64
    ] {
        let toml_text = base_toml(&format!("[providers.llamacpp.timeouts]\n{field} = {raw}"));
        let error = toml::from_str::<HolonConfigFile>(&toml_text)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(field),
            "TOML error for {field}={raw} must locate field, got: {error}"
        );
    }

    // Endpoint-level invalid value also locates the field.
    let endpoint_toml = base_toml("[providers.llamacpp.endpoints.slow.timeouts]\ntotal_secs = 0");
    let error = toml::from_str::<HolonConfigFile>(&endpoint_toml)
        .unwrap_err()
        .to_string();
    assert!(error.contains("total_secs"), "got: {error}");

    // Programmatic ProviderConfigFile validation locates the full dotted path.
    let provider_id = ProviderId::parse("llamacpp").unwrap();
    let bad_provider = ProviderConfigFile {
        transport: ProviderTransportKind::AnthropicMessages,
        base_url: "http://127.0.0.1:9931".into(),
        auth: ProviderAuthConfig::default(),
        timeouts: ProviderTimeoutsConfig {
            connect_secs: Some(0),
            ..Default::default()
        },
        ..Default::default()
    };
    let error = validate_provider_config(&provider_id, &bad_provider)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("providers.llamacpp.timeouts.connect_secs"),
        "got: {error}"
    );

    let bad_endpoint = ProviderConfigFile {
        transport: ProviderTransportKind::AnthropicMessages,
        base_url: "http://127.0.0.1:9931".into(),
        auth: ProviderAuthConfig::default(),
        endpoints: BTreeMap::from([(
            ProviderEndpointId::parse("slow").unwrap(),
            ProviderEndpointConfigFile {
                timeouts: ProviderTimeoutsConfig {
                    request_secs: Some(u64::MAX),
                    ..Default::default()
                },
                ..Default::default()
            },
        )]),
        ..Default::default()
    };
    let error = validate_provider_config(&provider_id, &bad_endpoint)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("providers.llamacpp.endpoints.slow.timeouts.request_secs"),
        "got: {error}"
    );
}

#[test]
fn resolve_provider_registry_layers_builtin_provider_and_endpoint_timeouts_without_default_leak() {
    let settings_env = HashMap::new();
    let credentials = CredentialStoreFile::default();

    // Unconfigured built-in registry: only llamacpp carries a built-in override.
    let defaults =
        resolve_provider_registry(&HolonConfigFile::default(), &settings_env, &credentials)
            .unwrap();
    assert_eq!(
        defaults[&ProviderId::parse("llamacpp").unwrap()].timeouts,
        ProviderTimeoutsConfig {
            text_headers_secs: Some(600),
            ..Default::default()
        }
    );
    for id in [
        "anthropic",
        "openai",
        "openai-codex",
        "gemini",
        "ollama",
        "magpie",
        "litellm",
    ] {
        assert_eq!(
            defaults[&ProviderId::parse(id).unwrap()].timeouts,
            ProviderTimeoutsConfig::EMPTY,
            "built-in {id} must have no timeout overrides"
        );
    }

    // Sparse overrides across provider, default endpoint, plan endpoint, and built-in sub-endpoint.
    let stored: HolonConfigFile = toml::from_str(
        r#"
[providers.llamacpp]
transport = "anthropic_messages"
base_url = "http://127.0.0.1:9931"

[providers.llamacpp.auth]
source = "none"
kind = "none"

[providers.llamacpp.timeouts]
connect_secs = 15
idle_ms = 450000

[providers.llamacpp.endpoints.default.timeouts]
total_secs = 900

[providers.llamacpp.endpoints.slow]
base_url = "http://127.0.0.1:9932"

[providers.llamacpp.endpoints.slow.timeouts]
text_headers_secs = 1200

[providers.llamacpp.plans.slow]
endpoint = "slow"

[providers.opencode-go]
transport = "openai_chat_completions"
base_url = "https://opencode.ai/zen/go/v1"

[providers.opencode-go.auth]
source = "none"
kind = "none"

[providers.opencode-go.timeouts]
connect_secs = 20
body_secs = 240

[providers.opencode-go.endpoints.messages.timeouts]
text_headers_secs = 150
"#,
    )
    .unwrap();

    let registry = resolve_provider_registry(&stored, &settings_env, &credentials).unwrap();

    // llamacpp@default inherits built-in text_headers_secs=600, provider connect/idle, and default endpoint total_secs=900.
    let llamacpp_default = &registry[&ProviderId::parse("llamacpp").unwrap()];
    assert_eq!(
        llamacpp_default.timeouts,
        ProviderTimeoutsConfig {
            connect_secs: Some(15),
            request_secs: None,
            text_headers_secs: Some(600),
            body_secs: None,
            idle_ms: Some(450_000),
            total_secs: Some(900),
        }
    );

    // llamacpp@slow inherits provider connect/idle and overrides text_headers_secs=1200,
    // WITHOUT leaking default endpoint's total_secs=900!
    let llamacpp_slow = &registry[&ProviderId::parse("llamacpp-slow").unwrap()];
    assert_eq!(
        llamacpp_slow.timeouts,
        ProviderTimeoutsConfig {
            connect_secs: Some(15),
            request_secs: None,
            text_headers_secs: Some(1200),
            body_secs: None,
            idle_ms: Some(450_000),
            total_secs: None,
        }
    );

    // Built-in sub-endpoint opencode-go@messages inherits provider connect/body and overrides text_headers_secs=150.
    let go_messages = &registry[&ProviderId::parse("opencode-go-messages").unwrap()];
    assert_eq!(
        go_messages.timeouts,
        ProviderTimeoutsConfig {
            connect_secs: Some(20),
            request_secs: None,
            text_headers_secs: Some(150),
            body_secs: Some(240),
            idle_ms: None,
            total_secs: None,
        }
    );

    // Cloud providers not configured remain untouched.
    assert_eq!(
        registry[&ProviderId::parse("anthropic").unwrap()].timeouts,
        ProviderTimeoutsConfig::EMPTY
    );
}

#[test]
fn deepseek_responses_route_inherits_provider_timeouts_without_default_endpoint_leak() {
    let stored: HolonConfigFile = toml::from_str(
        r#"
[providers.deepseek]
transport = "anthropic_messages"
base_url = "https://api.deepseek.com/anthropic"

[providers.deepseek.auth]
source = "env"
kind = "api_key"
env = "DEEPSEEK_API_KEY"

[providers.deepseek.timeouts]
connect_secs = 20
idle_ms = 240000

[providers.deepseek.endpoints.default.timeouts]
total_secs = 500

[providers.deepseek.endpoints.responses.timeouts]
text_headers_secs = 180
"#,
    )
    .unwrap();
    let settings_env = HashMap::from([("DEEPSEEK_API_KEY".to_string(), "sk-test".to_string())]);
    let registry =
        resolve_provider_registry(&stored, &settings_env, &CredentialStoreFile::default()).unwrap();
    let default_model = ModelRouteRef::parse("deepseek@default/deepseek-chat").unwrap();
    let discovery_cache = holon_provider::model_discovery::ModelDiscoveryCacheFile::default();
    let overrides = HashMap::new();
    struct TestCatalogSource<'a> {
        cfg: ModelCatalogConfig<'a>,
    }
    impl ModelCatalogSource for TestCatalogSource<'_> {
        fn model_catalog_config(&self) -> ModelCatalogConfig<'_> {
            self.cfg
        }
    }
    let catalog = RuntimeModelCatalog::from_config(&TestCatalogSource {
        cfg: ModelCatalogConfig {
            stored_config: &stored,
            default_model: &default_model,
            fallback_models: &[],
            vision_model: None,
            image_generation_model: None,
            vision_candidate_models: &[],
            disable_provider_fallback: false,
            providers: &registry,
            model_discovery_cache: &discovery_cache,
            validated_model_overrides: &overrides,
            validated_unknown_model_fallback: None,
            explicitly_refreshed_providers: None,
            runtime_max_output_tokens: 8192,
        },
    });
    let route_ref = ModelRouteRef::parse("deepseek@responses/deepseek-chat").unwrap();
    let resolved = catalog
        .try_resolve_explicit_model_metadata(&ContextConfig::default(), &route_ref)
        .unwrap();
    assert_eq!(
        resolved.endpoint.runtime_config.timeouts,
        ProviderTimeoutsConfig {
            connect_secs: Some(20),
            request_secs: None,
            text_headers_secs: Some(180),
            body_secs: None,
            idle_ms: Some(240_000),
            total_secs: None,
        }
    );
}
