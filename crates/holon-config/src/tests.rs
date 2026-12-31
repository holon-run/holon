use super::*;
use tempfile::tempdir;

#[test]
fn inbox_max_payload_bytes_requires_a_positive_representable_integer() {
    let default = serde_json::from_str::<HolonConfigFile>(r#"{"runtime":{}}"#).unwrap();
    assert_eq!(default.runtime.inbox_max_payload_bytes, None);

    let max = (usize::MAX as u64).min(i64::MAX as u64);
    for bytes in [1, 307200, max] {
        let value = json!({"runtime": {"inbox_max_payload_bytes": bytes}});
        let config: HolonConfigFile = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(config.runtime.inbox_max_payload_bytes, Some(bytes as usize));
        assert_eq!(
            serde_json::to_value(config).unwrap()["runtime"]["inbox_max_payload_bytes"],
            value["runtime"]["inbox_max_payload_bytes"]
        );
    }

    let home = tempdir().unwrap();
    let path = persisted_config_path(home.path());
    for invalid in [
        "0",
        "-1",
        "1.5",
        "1.0",
        "\"307200\"",
        "true",
        "null",
        "[]",
        &format!("{}", max + 1),
        "18446744073709551616",
    ] {
        std::fs::write(
            &path,
            format!(r#"{{"runtime":{{"inbox_max_payload_bytes":{invalid}}}}}"#),
        )
        .unwrap();
        let error = load_persisted_config_at(&path).unwrap_err();
        assert!(
            format!("{error:#}").contains("runtime.inbox_max_payload_bytes"),
            "{invalid}: {error:#}"
        );
    }
}

#[test]
fn transport_declaration_creates_new_custom_stub_and_keeps_existing_or_builtin() {
    let mut config = HolonConfigFile::default();
    let new_id = ProviderId::parse("self-hosted-gw").unwrap();
    assert!(create_custom_provider_stub(
        &mut config,
        &new_id,
        ProviderTransportKind::OpenAiChatCompletions
    )
    .unwrap());
    let stub = config.providers.get(&new_id).expect("stub created");
    assert_eq!(stub.transport, ProviderTransportKind::OpenAiChatCompletions);
    // The declared transport is all the stub carries: the batch still owes a
    // base_url, and the unused auth default must stay `none/none`.
    assert!(stub.base_url.is_empty());
    assert_eq!(stub.auth.source, CredentialSource::None);
    assert_eq!(stub.auth.kind, CredentialKind::None);
    assert!(stub.discovery.is_none());
    assert!(stub.endpoints.is_empty());

    let custom = ProviderId::parse("keep-me").unwrap();
    config.providers.insert(
        custom.clone(),
        ProviderConfigFile {
            transport: ProviderTransportKind::AnthropicMessages,
            base_url: "https://keep.example/v1".into(),
            ..Default::default()
        },
    );
    assert!(!create_custom_provider_stub(
        &mut config,
        &custom,
        ProviderTransportKind::OpenAiChatCompletions
    )
    .unwrap());
    let kept = config.providers.get(&custom).unwrap();
    assert_eq!(kept.transport, ProviderTransportKind::AnthropicMessages);
    assert_eq!(kept.base_url, "https://keep.example/v1");

    // Built-in ids materialize their defaults instead of being created here.
    let builtin = ProviderId::parse("zai").unwrap();
    assert!(!create_custom_provider_stub(
        &mut config,
        &builtin,
        ProviderTransportKind::OpenAiChatCompletions
    )
    .unwrap());
    assert!(!config.providers.contains_key(&builtin));
}

fn route_ref(value: &str) -> ModelRouteRef {
    ModelRouteRef::parse_compatible(value).unwrap()
}

#[test]
fn runtime_db_readers_config_round_trip_defaults_and_limits() {
    use holon_storage::RuntimeDbReaderConfig;
    let ordinary = "runtime.db_readers.ordinary_max_connections";
    let preparation = "runtime.db_readers.preparation_max_connections";
    let mut config = HolonConfigFile::default();
    assert!(set_config_key(&mut config, ordinary, "63").is_err());
    assert!(config.runtime.db_readers.is_empty());
    assert_eq!(
        config.runtime.db_readers.resolve().unwrap(),
        RuntimeDbReaderConfig::new(16, 8).unwrap()
    );
    assert_eq!(
        config.runtime.db_readers.resolve().unwrap(),
        RuntimeDbReaderConfig::default()
    );
    assert!(serde_json::to_value(&config)
        .unwrap()
        .get("runtime")
        .is_none());
    let schema = config_schema();
    for (key, default) in [(ordinary, 16), (preparation, 8)] {
        assert_eq!(
            schema
                .iter()
                .find(|entry| entry.key == key)
                .unwrap()
                .default,
            json!(default)
        );
        assert_eq!(get_config_key(&config, key).unwrap(), Value::Null);
        for invalid in ["0", "-1", "1.5", "65", "4294967295", "4294967296"] {
            assert!(
                set_config_key(&mut config, key, invalid).is_err(),
                "{key}={invalid}"
            );
            assert!(config.runtime.db_readers.is_empty());
        }
    }
    set_config_key(&mut config, preparation, "1").unwrap();
    set_config_key(&mut config, ordinary, "63").unwrap();
    assert_eq!(get_config_key(&config, ordinary).unwrap(), json!(63));
    assert!(unset_config_key(&mut config, preparation).is_err());
    assert_eq!(get_config_key(&config, preparation).unwrap(), json!(1));
    let restored: HolonConfigFile =
        serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
    assert_eq!(restored.runtime.db_readers, config.runtime.db_readers);
    unset_config_key(&mut config, ordinary).unwrap();
    unset_config_key(&mut config, preparation).unwrap();
    assert!(config.runtime.db_readers.is_empty());
    assert!(config.runtime.is_empty());

    // Omitted `preparation_max_connections` uses 8 up to `ordinary = 56`,
    // preserves legacy 4 for `ordinary` in `57..=60` (e.g. `ordinary = 60`),
    // and still rejects explicit `60 + 8` or omitted `ordinary >= 61`.
    set_config_key(&mut config, ordinary, "56").unwrap();
    assert_eq!(
        config.runtime.db_readers.resolve().unwrap(),
        RuntimeDbReaderConfig::new(56, 8).unwrap()
    );
    for legacy_ordinary in 57..=60 {
        set_config_key(&mut config, ordinary, &legacy_ordinary.to_string()).unwrap();
        assert_eq!(get_config_key(&config, preparation).unwrap(), Value::Null);
        assert_eq!(
            config.runtime.db_readers.resolve().unwrap(),
            RuntimeDbReaderConfig::new(legacy_ordinary, 4).unwrap()
        );
    }
    let persisted_only_ordinary_60: HolonConfigFile =
        serde_json::from_str(r#"{"runtime":{"db_readers":{"ordinary_max_connections":60}}}"#)
            .unwrap();
    assert_eq!(
        persisted_only_ordinary_60
            .runtime
            .db_readers
            .resolve()
            .unwrap(),
        RuntimeDbReaderConfig::new(60, 4).unwrap()
    );
    assert!(set_config_key(&mut config, preparation, "8").is_err());
    let explicit_60_plus_8: HolonConfigFile = serde_json::from_str(
        r#"{"runtime":{"db_readers":{"ordinary_max_connections":60,"preparation_max_connections":8}}}"#,
    )
    .unwrap();
    assert!(explicit_60_plus_8.runtime.db_readers.resolve().is_err());
    assert!(set_config_key(&mut config, ordinary, "61").is_err());
    unset_config_key(&mut config, ordinary).unwrap();
    assert!(config.runtime.db_readers.is_empty());
}

#[test]
fn runtime_timezone_configuration_validation_and_compatibility() {
    let mut config: HolonConfigFile = toml::from_str("").unwrap();
    assert!(config.runtime.timezone.is_none());
    set_config_key(&mut config, "runtime.timezone", "Asia/Shanghai").unwrap();
    assert_eq!(
        get_config_key(&config, "runtime.timezone").unwrap(),
        serde_json::json!("Asia/Shanghai")
    );
    assert!(set_config_key(&mut config, "runtime.timezone", "invalid/zone").is_err());
    assert_eq!(config.runtime.timezone.as_deref(), Some("Asia/Shanghai"));
    let encoded = toml::to_string(&config).unwrap();
    let decoded: HolonConfigFile = toml::from_str(&encoded).unwrap();
    assert_eq!(decoded.runtime.timezone, config.runtime.timezone);
    assert!(toml::from_str::<HolonConfigFile>("[runtime]\ntimezone = 'invalid/zone'").is_err());
    unset_config_key(&mut config, "runtime.timezone").unwrap();
    assert!(config.runtime.timezone.is_none());
}

#[test]
fn auth_whole_section_set_is_atomic_and_validated() {
    let mut config = HolonConfigFile::default();
    let section = r#"{
        "mode": "oidc",
        "oidc": {
            "issuer_url": "https://auth.example.com/realms/holon",
            "client_id": "holon-client",
            "client_secret_env": "HOLON_OIDC_CLIENT_SECRET",
            "redirect_uri": "http://localhost:7878/api/auth/oidc/callback"
        },
        "session": {"idle_ttl_seconds": 43200}
    }"#;
    set_config_key(&mut config, "auth", section).unwrap();
    assert_eq!(config.auth.mode, Some(AuthenticationMode::Oidc));
    assert_eq!(config.auth.oidc.as_ref().unwrap().client_id, "holon-client");
    let read_back = get_config_key(&config, "auth").unwrap();
    assert_eq!(read_back["mode"], json!("oidc"));
    assert_eq!(read_back["oidc"]["client_id"], json!("holon-client"));
    assert_eq!(read_back["session"]["idle_ttl_seconds"], json!(43200));

    // An invalid replacement (local + oidc section) is rejected and leaves
    // the previously stored section untouched.
    let before = config.auth.clone();
    let error = set_config_key(
        &mut config,
        "auth",
        r#"{"mode":"local","oidc":{"issuer_url":"https://auth.example.com","client_id":"x"}}"#,
    )
    .unwrap_err();
    let message = format!("{error:#}");
    assert!(message.contains("not a valid auth section"), "{message}");
    assert_eq!(config.auth, before);

    // Malformed JSON is rejected without touching the stored section.
    let error = set_config_key(&mut config, "auth", "{not json").unwrap_err();
    let message = format!("{error:#}");
    assert!(
        message.contains("expects a JSON object with the auth section"),
        "{message}"
    );
    assert_eq!(config.auth, before);

    // A minimal local section resets auth to the default mode atomically.
    set_config_key(&mut config, "auth", r#"{"mode":"local"}"#).unwrap();
    assert_eq!(config.auth.mode, Some(AuthenticationMode::Local));
    assert!(config.auth.oidc.is_none());
}

#[test]
fn auth_single_key_round_trips_and_leaves_candidate_validation_to_write_path() {
    // Leaf writes keep their permissive store semantics; candidate-level
    // rejection lives in validate_auth_candidate, called by both write paths
    // before persistence (issue #4725).
    let mut config = HolonConfigFile::default();
    set_config_key(&mut config, "auth.oidc.issuer_url", "https://s.example.com").unwrap();
    assert!(crate::authentication::validate_auth_candidate(&config.auth).is_err());
    set_config_key(&mut config, "auth.oidc.client_id", "holon").unwrap();
    assert!(crate::authentication::validate_auth_candidate(&config.auth).is_err());
    set_config_key(&mut config, "auth.mode", "oidc").unwrap();
    set_config_key(&mut config, "auth.session.idle_ttl_seconds", "120").unwrap();
    assert!(crate::authentication::validate_auth_candidate(&config.auth).is_ok());
    assert_eq!(get_config_key(&config, "auth.mode").unwrap(), json!("oidc"));
    assert_eq!(
        get_config_key(&config, "auth.oidc.issuer_url").unwrap(),
        json!("https://s.example.com")
    );
    assert_eq!(
        get_config_key(&config, "auth.session.idle_ttl_seconds").unwrap(),
        json!(120)
    );
    // Emptying a required OIDC leaf invalidates the candidate again.
    unset_config_key(&mut config, "auth.oidc.client_id").unwrap();
    assert!(crate::authentication::validate_auth_candidate(&config.auth).is_err());
}

#[test]
fn built_in_oauth_providers_declare_expected_defaults() {
    use holon_domain::model_values::{
        provider_definition, ModelDiscoveryAuth, ModelDiscoveryRoute, ProviderCatalogPolicy,
    };

    let registry = built_in_provider_registry_with_settings(&HashMap::new()).unwrap();

    let openai_codex = registry.get(&ProviderId::openai_codex()).unwrap();
    assert_eq!(openai_codex.auth.source, CredentialSource::AuthProfile);
    assert_eq!(openai_codex.auth.kind, CredentialKind::OAuth);
    assert_eq!(
        openai_codex.auth.profile.as_deref(),
        Some(OPENAI_CODEX_CREDENTIAL_PROFILE)
    );
    assert_eq!(openai_codex.auth.external.as_deref(), Some("codex_cli"));
    assert!(openai_codex.credential.is_none());

    let github_copilot = registry
        .get(&ProviderId::parse("github-copilot").unwrap())
        .unwrap();
    assert_eq!(
        github_copilot.transport,
        ProviderTransportKind::OpenAiResponses
    );
    assert_eq!(github_copilot.base_url, "https://api.githubcopilot.com");
    assert_eq!(github_copilot.auth.source, CredentialSource::AuthProfile);
    assert_eq!(github_copilot.auth.kind, CredentialKind::OAuth);
    assert_eq!(
        github_copilot.auth.profile.as_deref(),
        Some(GITHUB_COPILOT_CREDENTIAL_PROFILE)
    );
    assert!(github_copilot.credential.is_none());
    let integration_id = github_copilot
        .headers
        .iter()
        .find(|(name, _)| *name == "copilot-integration-id")
        .map(|(_, value)| value.to_string());
    assert_eq!(integration_id.as_deref(), Some("holon"));

    let definition = provider_definition("github-copilot").unwrap();
    assert_eq!(
        definition.catalog_policy,
        ProviderCatalogPolicy::DiscoveryOnly
    );
    let discovery = definition.discovery.unwrap();
    assert_eq!(discovery.auth, ModelDiscoveryAuth::Optional);
    assert_eq!(discovery.route, ModelDiscoveryRoute::OpenAiCompatible);
}

#[test]
fn provider_auth_config_client_id_round_trip() {
    let auth: ProviderAuthConfig = serde_json::from_str(
        r#"{"source":"credential_profile","kind":"o_auth","profile":"github-copilot","client_id":"Iv1.client"}"#,
    )
    .unwrap();
    assert_eq!(auth.client_id.as_deref(), Some("Iv1.client"));
    assert_eq!(
        serde_json::to_value(&auth).unwrap().get("client_id"),
        Some(&json!("Iv1.client"))
    );

    let without: ProviderAuthConfig = serde_json::from_str(
        r#"{"source":"credential_profile","kind":"o_auth","profile":"github-copilot"}"#,
    )
    .unwrap();
    assert!(without.client_id.is_none());
    assert!(serde_json::to_value(&without)
        .unwrap()
        .get("client_id")
        .is_none());
}

#[test]
fn github_copilot_configured_headers_keep_builtin_integration_id() {
    let mut config = HolonConfigFile::default();
    let id = ProviderId::parse("github-copilot").unwrap();
    config.providers.insert(
        id.clone(),
        ProviderConfigFile {
            timeouts: Default::default(),
            discovery: None,
            headers: Default::default(),
            cache_capabilities: None,
            transport: ProviderTransportKind::OpenAiChatCompletions,
            base_url: "https://api.githubcopilot.com".into(),
            auth: ProviderAuthConfig {
                source: CredentialSource::AuthProfile,
                kind: CredentialKind::OAuth,
                env: None,
                profile: Some(GITHUB_COPILOT_CREDENTIAL_PROFILE.into()),
                external: None,
                client_id: None,
            },
            reasoning_effort: None,
            builtin_web_search: None,
            endpoints: BTreeMap::new(),
            plans: BTreeMap::new(),
        },
    );
    let registry =
        resolve_provider_registry(&config, &HashMap::new(), &CredentialStoreFile::default())
            .unwrap();
    let runtime = registry.get(&id).unwrap();
    assert_eq!(
        runtime
            .headers
            .iter()
            .find(|(name, _)| *name == "copilot-integration-id")
            .map(|(_, value)| value),
        Some("holon")
    );

    let mut with_override = config;
    with_override.providers.get_mut(&id).unwrap().headers =
        ProviderHeaders::new([("X-Copilot-Test".to_string(), "1".to_string())]).unwrap();
    let registry = resolve_provider_registry(
        &with_override,
        &HashMap::new(),
        &CredentialStoreFile::default(),
    )
    .unwrap();
    let runtime = registry.get(&id).unwrap();
    assert_eq!(
        runtime
            .headers
            .iter()
            .find(|(name, _)| *name == "copilot-integration-id")
            .map(|(_, value)| value),
        Some("holon")
    );
    assert_eq!(
        runtime
            .headers
            .iter()
            .find(|(name, _)| *name == "x-copilot-test")
            .map(|(_, value)| value),
        Some("1")
    );
}

#[test]
fn plan_endpoint_alias_headers_recompute_without_default_endpoint_leak() {
    let mut config = HolonConfigFile::default();
    let id = ProviderId::parse("github-copilot").unwrap();
    let mut endpoints = BTreeMap::new();
    endpoints.insert(
        ProviderEndpointId::parse("default").unwrap(),
        ProviderEndpointConfigFile {
            timeouts: Default::default(),
            discovery: None,
            transport: None,
            base_url: None,
            auth: None,
            headers: ProviderHeaders::new([(
                "x-default-only".to_string(),
                "default-layer".to_string(),
            )])
            .unwrap(),
        },
    );
    endpoints.insert(
        ProviderEndpointId::parse("coding").unwrap(),
        ProviderEndpointConfigFile {
            timeouts: Default::default(),
            discovery: None,
            transport: None,
            base_url: Some("https://api.githubcopilot.com".to_string()),
            auth: None,
            headers: ProviderHeaders::new([("x-coding".to_string(), "coding-layer".to_string())])
                .unwrap(),
        },
    );
    let mut plans = BTreeMap::new();
    plans.insert(
        "coding".to_string(),
        ProviderPlanConfigFile {
            endpoint: Some(ProviderEndpointId::parse("coding").unwrap()),
        },
    );
    config.providers.insert(
        id.clone(),
        ProviderConfigFile {
            timeouts: Default::default(),
            discovery: None,
            headers: ProviderHeaders::new([(
                "x-provider".to_string(),
                "provider-layer".to_string(),
            )])
            .unwrap(),
            cache_capabilities: None,
            transport: ProviderTransportKind::OpenAiChatCompletions,
            base_url: "https://api.githubcopilot.com".into(),
            auth: ProviderAuthConfig {
                source: CredentialSource::AuthProfile,
                kind: CredentialKind::OAuth,
                env: None,
                profile: Some(GITHUB_COPILOT_CREDENTIAL_PROFILE.into()),
                external: None,
                client_id: None,
            },
            reasoning_effort: None,
            builtin_web_search: None,
            endpoints,
            plans,
        },
    );

    let registry =
        resolve_provider_registry(&config, &HashMap::new(), &CredentialStoreFile::default())
            .unwrap();
    let alias = registry
        .get(&ProviderId::parse("github-copilot-coding").unwrap())
        .unwrap();
    assert_eq!(alias.route_endpoint.as_str(), "coding");
    // The built-in identity header and the provider-level header survive.
    assert_eq!(
        alias
            .headers
            .iter()
            .find(|(name, _)| *name == "copilot-integration-id")
            .map(|(_, value)| value),
        Some("holon")
    );
    assert_eq!(
        alias
            .headers
            .iter()
            .find(|(name, _)| *name == "x-provider")
            .map(|(_, value)| value),
        Some("provider-layer")
    );
    // The selected endpoint layer applies...
    assert_eq!(
        alias
            .headers
            .iter()
            .find(|(name, _)| *name == "x-coding")
            .map(|(_, value)| value),
        Some("coding-layer")
    );
    // ...and the default endpoint's own layer does not leak to the alias.
    assert_eq!(
        alias
            .headers
            .iter()
            .find(|(name, _)| *name == "x-default-only")
            .map(|(_, value)| value),
        None
    );

    // The canonical default endpoint keeps its own header layer.
    let canonical = registry.get(&id).unwrap();
    assert_eq!(canonical.route_endpoint.as_str(), "default");
    assert_eq!(
        canonical
            .headers
            .iter()
            .find(|(name, _)| *name == "x-default-only")
            .map(|(_, value)| value),
        Some("default-layer")
    );
}

#[test]
fn provider_auth_client_id_config_keys_round_trip() {
    let mut config = HolonConfigFile::default();
    let id = ProviderId::parse("github-copilot").unwrap();
    config.providers.insert(
        id.clone(),
        ProviderConfigFile {
            timeouts: Default::default(),
            discovery: None,
            headers: Default::default(),
            cache_capabilities: None,
            transport: ProviderTransportKind::OpenAiChatCompletions,
            base_url: "https://api.githubcopilot.com".into(),
            auth: ProviderAuthConfig {
                source: CredentialSource::AuthProfile,
                kind: CredentialKind::OAuth,
                env: None,
                profile: Some(GITHUB_COPILOT_CREDENTIAL_PROFILE.into()),
                external: None,
                client_id: None,
            },
            reasoning_effort: None,
            builtin_web_search: None,
            endpoints: BTreeMap::new(),
            plans: BTreeMap::new(),
        },
    );

    set_provider_config_key(
        &mut config,
        "providers.github-copilot.auth.client_id",
        "Iv1.root-client",
    )
    .unwrap();
    assert_eq!(
        get_provider_config_key(&config, "providers.github-copilot.auth.client_id").unwrap(),
        serde_json::json!("Iv1.root-client")
    );

    set_provider_config_key(
        &mut config,
        "providers.github-copilot.endpoints.default.auth.client_id",
        "Iv1.endpoint-client",
    )
    .unwrap();
    assert_eq!(
        config.providers[&id].endpoints[&ProviderEndpointId::parse("default").unwrap()]
            .auth
            .as_ref()
            .and_then(|auth| auth.client_id.as_deref()),
        Some("Iv1.endpoint-client")
    );
    assert_eq!(
        get_provider_config_key(
            &config,
            "providers.github-copilot.endpoints.default.auth.client_id"
        )
        .unwrap(),
        serde_json::json!("Iv1.endpoint-client")
    );
    // HTTP login and onboarding both read this resolved runtime auth.
    let registry =
        resolve_provider_registry(&config, &HashMap::new(), &CredentialStoreFile::default())
            .unwrap();
    assert_eq!(
        registry.get(&id).unwrap().auth.client_id.as_deref(),
        Some("Iv1.endpoint-client")
    );

    unset_provider_config_key(&mut config, "providers.github-copilot.auth.client_id").unwrap();
    assert_eq!(
        get_provider_config_key(&config, "providers.github-copilot.auth.client_id").unwrap(),
        serde_json::Value::Null
    );
    unset_provider_config_key(
        &mut config,
        "providers.github-copilot.endpoints.default.auth.client_id",
    )
    .unwrap();
    assert_eq!(
        get_provider_config_key(
            &config,
            "providers.github-copilot.endpoints.default.auth.client_id"
        )
        .unwrap(),
        serde_json::Value::Null
    );
    assert_eq!(
        config.providers[&id].endpoints[&ProviderEndpointId::parse("default").unwrap()]
            .auth
            .as_ref()
            .and_then(|auth| auth.client_id.as_deref()),
        None
    );
}

#[test]
fn built_in_provider_doc_entries_are_sorted_and_cover_multi_endpoint_providers() {
    let entries =
        built_in_provider_doc_entries().expect("built_in_provider_doc_entries should succeed");
    assert!(!entries.is_empty(), "should have at least one provider");
    // Legacy provider refs remain sorted for stable generated docs.
    for i in 1..entries.len() {
        assert!(
            entries[i - 1].id.as_str() <= entries[i].id.as_str(),
            "entries must be sorted by id"
        );
    }

    let endpoints_for = |provider: &str| {
        let mut endpoints = entries
            .iter()
            .filter(|entry| entry.provider.as_str() == provider)
            .map(|entry| {
                (
                    entry.endpoint.as_str(),
                    entry.legacy_provider.as_str(),
                    entry.transport,
                    entry.base_url.as_str(),
                )
            })
            .collect::<Vec<_>>();
        endpoints.sort_by(|left, right| left.0.cmp(right.0));
        endpoints
    };

    assert_eq!(
        endpoints_for("opencode-go"),
        [
            (
                "default",
                "opencode-go",
                ProviderTransportKind::OpenAiChatCompletions,
                "https://opencode.ai/inference/go/openai/v1",
            ),
            (
                "messages",
                "opencode-go-messages",
                ProviderTransportKind::AnthropicMessages,
                "https://opencode.ai/inference/go/anthropic/v1",
            ),
        ],
        "case=opencode_go"
    );
    assert_eq!(
        endpoints_for("github-copilot"),
        [
            (
                "chat-completions",
                "github-copilot-chat-completions",
                ProviderTransportKind::OpenAiChatCompletions,
                "https://api.githubcopilot.com",
            ),
            (
                "default",
                "github-copilot",
                ProviderTransportKind::OpenAiResponses,
                "https://api.githubcopilot.com",
            ),
        ],
        "case=github_copilot"
    );
    assert_eq!(
        endpoints_for("tencent-tokenhub"),
        [
            (
                "default",
                "tencent-tokenhub",
                ProviderTransportKind::OpenAiChatCompletions,
                "https://tokenhub.tencentmaas.com/v1",
            ),
            (
                "messages",
                "tencent-tokenhub-messages",
                ProviderTransportKind::AnthropicMessages,
                "https://tokenhub.tencentmaas.com",
            ),
            (
                "responses",
                "tencent-tokenhub-responses",
                ProviderTransportKind::OpenAiResponses,
                "https://tokenhub.tencentmaas.com/v1",
            ),
        ],
        "case=tencent_tokenhub"
    );

    let find = |legacy: &str| {
        entries
            .iter()
            .find(|entry| entry.legacy_provider.as_str() == legacy)
            .unwrap_or_else(|| panic!("expected doc entry for {legacy}"))
    };
    let dashscope_token_plan = find("dashscope-token-plan");
    assert_eq!(dashscope_token_plan.id.as_str(), "dashscope-token-plan");
    assert_eq!(dashscope_token_plan.provider.as_str(), "dashscope");
    assert_eq!(dashscope_token_plan.endpoint.as_str(), "token-plan");

    let volcengine_agent = find("volcengine-agent");
    assert_eq!(volcengine_agent.provider.as_str(), "volcengine");
    assert_eq!(volcengine_agent.endpoint.as_str(), "plan");

    let magpie = find("magpie");
    assert!(magpie.credential_optional);
    assert_eq!(magpie.auth_env.as_deref(), Some("MAGPIE_API_KEY"));
    assert!(!find("opencode-go-messages").credential_optional);
}

#[test]
fn control_auth_mode_parses_known_values_and_rejects_unknown() {
    for (input, expected) in [
        ("auto", ControlAuthMode::Auto),
        ("required", ControlAuthMode::Required),
        ("disabled", ControlAuthMode::Disabled),
    ] {
        assert_eq!(
            ControlAuthMode::parse(input).unwrap(),
            expected,
            "input={input}"
        );
    }
    assert!(ControlAuthMode::parse("invalid").is_err());
}

#[test]
fn anthropic_cache_strategy_parsing_env_and_defaults() {
    for (input, expected) in [
        ("messages_native", AnthropicCacheStrategy::MessagesNative),
        (
            "claude-code-prompt-cache",
            AnthropicCacheStrategy::ClaudeCodePromptCache,
        ),
        ("current", AnthropicCacheStrategy::MessagesNative),
        (
            "claude-cli-like",
            AnthropicCacheStrategy::ClaudeCodePromptCache,
        ),
    ] {
        assert_eq!(
            parse_anthropic_cache_strategy(input).unwrap(),
            expected,
            "input={input}"
        );
    }
    let err = parse_anthropic_cache_strategy("unknown")
        .err()
        .expect("unknown strategy should fail");
    assert!(err.to_string().contains("messages_native"));
    assert!(err.to_string().contains("claude_code_prompt_cache"));

    for empty in ["", "  "] {
        assert_eq!(
            parse_anthropic_cache_strategy_env(empty).unwrap(),
            AnthropicCacheStrategy::ClaudeCodePromptCache,
            "empty_env={empty:?}"
        );
    }
    assert_eq!(
        AnthropicContextManagementConfig::default().cache_strategy,
        AnthropicCacheStrategy::MessagesNative
    );
    assert!(AnthropicContextManagementConfig::default().betas.is_empty());
}

#[test]
fn comma_separated_values_drop_empty_items() {
    assert_eq!(
        parse_comma_separated_values(" claude-code-20250219, ,prompt-caching-scope-2026-01-05 "),
        vec![
            "claude-code-20250219".to_string(),
            "prompt-caching-scope-2026-01-05".to_string()
        ]
    );
}

#[test]
fn scalar_and_nested_config_keys_round_trip_and_validate() {
    let mut config = HolonConfigFile::default();

    for (case, key, value, expected) in [
        (
            "model_default",
            "model.default",
            "openai-codex/gpt-5.4",
            json!("openai-codex@default/gpt-5.4"),
        ),
        (
            "disable_provider_fallback",
            "runtime.disable_provider_fallback",
            "true",
            Value::Bool(true),
        ),
        (
            "tailscale_serve_desired_enabled",
            "tailscale_serve_desired_enabled",
            "true",
            json!(true),
        ),
        (
            "decision_tools_max_calls",
            "decision.tools.max_calls_per_turn",
            "2",
            json!(2),
        ),
    ] {
        assert_eq!(
            get_config_key(&config, key).unwrap(),
            Value::Null,
            "case={case}"
        );
        set_config_key(&mut config, key, value).unwrap();
        assert_eq!(
            get_config_key(&config, key).unwrap(),
            expected,
            "case={case}"
        );
        unset_config_key(&mut config, key).unwrap();
        assert_eq!(
            get_config_key(&config, key).unwrap(),
            Value::Null,
            "case={case}"
        );
    }

    assert!(config_schema()
        .iter()
        .any(|entry| entry.key == "tailscale_serve_desired_enabled"));
    set_config_key(&mut config, "tailscale_serve_desired_enabled", "true").unwrap();
    assert!(set_config_key(&mut config, "tailscale_serve_desired_enabled", "unknown").is_err());
    assert_eq!(
        get_config_key(&config, "tailscale_serve_desired_enabled").unwrap(),
        json!(true)
    );
    set_config_key(&mut config, "tailscale_serve_desired_enabled", "false").unwrap();
    assert_eq!(
        get_config_key(&config, "tailscale_serve_desired_enabled").unwrap(),
        json!(false)
    );
    assert!(set_config_key(&mut config, "decision.tools.max_calls_per_turn", "0").is_err());

    set_config_key(
        &mut config,
        "decision.local_onnx.model_dir",
        "/models/decision",
    )
    .unwrap();
    set_config_key(&mut config, "decision.local_onnx.checksum", "sha256:abc").unwrap();
    assert_eq!(
        get_config_key(&config, "decision.local_onnx.model_dir").unwrap(),
        json!("/models/decision")
    );
    assert_eq!(
        get_config_key(&config, "decision.local_onnx.checksum").unwrap(),
        json!("sha256:abc")
    );
    unset_config_key(&mut config, "decision.local_onnx.model_dir").unwrap();
    unset_config_key(&mut config, "decision.local_onnx.checksum").unwrap();
    assert_eq!(
        get_config_key(&config, "decision.local_onnx.model_dir").unwrap(),
        Value::Null
    );
    assert_eq!(
        get_config_key(&config, "decision.local_onnx.checksum").unwrap(),
        Value::Null
    );
    assert!(config.decision.local_onnx.is_none());
}

#[test]
fn unknown_and_removed_config_keys_are_rejected() {
    let mut config = HolonConfigFile::default();
    assert!(set_config_key(&mut config, "runtime.scheduler", "canonical").is_err());
    assert!(get_config_key(&config, "runtime.scheduler").is_err());
    assert!(unset_config_key(&mut config, "runtime.scheduler").is_err());

    let err = get_config_key(&config, "providers.openai.auth_source").unwrap_err();
    assert!(err.to_string().contains("unknown config key"));
}

#[test]
fn set_get_and_unset_round_trip_api_cors_config() {
    let mut config = HolonConfigFile::default();
    set_config_key(&mut config, "api.cors.enabled", "true").unwrap();
    set_config_key(
        &mut config,
        "api.cors.allowed_origins",
        r#"["http://192.168.1.10:5173"]"#,
    )
    .unwrap();
    set_config_key(&mut config, "api.cors.allowed_methods", r#"["GET","POST"]"#).unwrap();
    set_config_key(
        &mut config,
        "api.cors.allowed_headers",
        r#"["content-type","authorization"]"#,
    )
    .unwrap();
    set_config_key(&mut config, "api.cors.allow_credentials", "false").unwrap();
    set_config_key(&mut config, "api.cors.max_age_seconds", "120").unwrap();

    assert_eq!(
        get_config_key(&config, "api.cors.enabled").unwrap(),
        Value::Bool(true)
    );
    assert_eq!(
        get_config_key(&config, "api.cors.allowed_origins").unwrap(),
        json!(["http://192.168.1.10:5173"])
    );
    assert_eq!(
        get_config_key(&config, "api.cors.allowed_methods").unwrap(),
        json!(["GET", "POST"])
    );
    assert_eq!(
        get_config_key(&config, "api.cors.allowed_headers").unwrap(),
        json!(["content-type", "authorization"])
    );
    assert_eq!(
        get_config_key(&config, "api.cors.allow_credentials").unwrap(),
        Value::Bool(false)
    );
    assert_eq!(
        get_config_key(&config, "api.cors.max_age_seconds").unwrap(),
        json!(120)
    );

    unset_config_key(&mut config, "api.cors.enabled").unwrap();
    unset_config_key(&mut config, "api.cors.allowed_origins").unwrap();
    unset_config_key(&mut config, "api.cors.allowed_methods").unwrap();
    unset_config_key(&mut config, "api.cors.allowed_headers").unwrap();
    unset_config_key(&mut config, "api.cors.allow_credentials").unwrap();
    unset_config_key(&mut config, "api.cors.max_age_seconds").unwrap();
    assert_eq!(
        get_config_key(&config, "api.cors.enabled").unwrap(),
        Value::Null
    );
    assert_eq!(
        get_config_key(&config, "api.cors.allowed_origins").unwrap(),
        json!([])
    );
    assert_eq!(
        get_config_key(&config, "api.cors.allowed_methods").unwrap(),
        json!(default_api_cors_allowed_methods())
    );
    assert_eq!(
        get_config_key(&config, "api.cors.allowed_headers").unwrap(),
        json!(default_api_cors_allowed_headers())
    );
    assert_eq!(
        get_config_key(&config, "api.cors.allow_credentials").unwrap(),
        Value::Null
    );
    assert_eq!(
        get_config_key(&config, "api.cors.max_age_seconds").unwrap(),
        json!(600)
    );

    set_config_key(&mut config, "api.cors.allowed_origins", r#"["*"]"#).unwrap();
    let error = set_config_key(&mut config, "api.cors.allow_credentials", "true")
        .expect_err("credentials plus wildcard origin should be rejected");
    assert!(
        error.to_string().contains("allow_credentials"),
        "unexpected error: {error:?}"
    );
}

#[test]
fn set_get_and_unset_round_trip_api_csrf_config_and_reject_invalid_origins() {
    let mut config = HolonConfigFile::default();
    set_config_key(
        &mut config,
        "api.csrf.trusted_origins",
        r#"["https://admin.example:8443","http://localhost:7878"]"#,
    )
    .unwrap();

    assert_eq!(
        get_config_key(&config, "api.csrf.trusted_origins").unwrap(),
        json!(["https://admin.example:8443", "http://localhost:7878"])
    );

    unset_config_key(&mut config, "api.csrf.trusted_origins").unwrap();
    assert_eq!(
        get_config_key(&config, "api.csrf.trusted_origins").unwrap(),
        json!([])
    );

    for value in [
        r#"["*"]"#,
        r#"["ftp://admin.example"]"#,
        r#"["https://admin.example/path"]"#,
    ] {
        let mut invalid = HolonConfigFile::default();
        assert!(
            set_config_key(&mut invalid, "api.csrf.trusted_origins", value).is_err(),
            "invalid CSRF origin list should be rejected: {value}"
        );
    }
}

#[test]
fn set_get_and_unset_round_trip_tool_output_budgets() {
    let mut config = HolonConfigFile::default();
    set_config_key(&mut config, "runtime.default_tool_output_tokens", "1500").unwrap();
    set_config_key(&mut config, "runtime.max_tool_output_tokens", "6000").unwrap();

    assert_eq!(
        get_config_key(&config, "runtime.default_tool_output_tokens").unwrap(),
        json!(1_500)
    );
    assert_eq!(
        get_config_key(&config, "runtime.max_tool_output_tokens").unwrap(),
        json!(6_000)
    );

    set_config_key(&mut config, "runtime.default_tool_output_tokens", "100000").unwrap();
    set_config_key(&mut config, "runtime.max_tool_output_tokens", "100000").unwrap();
    assert_eq!(
        get_config_key(&config, "runtime.default_tool_output_tokens").unwrap(),
        json!(MAX_TOOL_OUTPUT_TOKENS)
    );
    assert_eq!(
        get_config_key(&config, "runtime.max_tool_output_tokens").unwrap(),
        json!(MAX_TOOL_OUTPUT_TOKENS)
    );

    unset_config_key(&mut config, "runtime.default_tool_output_tokens").unwrap();
    unset_config_key(&mut config, "runtime.max_tool_output_tokens").unwrap();
    assert_eq!(
        get_config_key(&config, "runtime.default_tool_output_tokens").unwrap(),
        Value::Null
    );
    assert_eq!(
        get_config_key(&config, "runtime.max_tool_output_tokens").unwrap(),
        Value::Null
    );
}

#[test]
fn set_get_and_unset_round_trip_command_task_output_safety_policy() {
    let mut config = HolonConfigFile::default();
    set_config_key(
        &mut config,
        "runtime.command_task_output_retention_bytes",
        "1024",
    )
    .unwrap();
    set_config_key(
        &mut config,
        "runtime.command_task_output_quota_bytes",
        "65536",
    )
    .unwrap();
    set_config_key(
        &mut config,
        "runtime.command_task_min_free_disk_bytes",
        "1048576",
    )
    .unwrap();
    set_config_key(
        &mut config,
        "runtime.command_task_min_free_disk_percent",
        "150",
    )
    .unwrap();

    assert_eq!(
        get_config_key(&config, "runtime.command_task_output_retention_bytes").unwrap(),
        json!(4 * 1024)
    );
    assert_eq!(
        get_config_key(&config, "runtime.command_task_output_quota_bytes").unwrap(),
        json!(65_536)
    );
    assert_eq!(
        get_config_key(&config, "runtime.command_task_min_free_disk_bytes").unwrap(),
        json!(1_048_576)
    );
    assert_eq!(
        get_config_key(&config, "runtime.command_task_min_free_disk_percent").unwrap(),
        json!(100)
    );

    set_config_key(&mut config, "runtime.daemon_disk_monitor_enabled", "false").unwrap();
    set_config_key(
        &mut config,
        "runtime.daemon_disk_monitor_interval_secs",
        "120",
    )
    .unwrap();
    set_config_key(&mut config, "runtime.daemon_disk_warn_free_bytes", "0").unwrap();
    set_config_key(&mut config, "runtime.daemon_disk_warn_free_percent", "150").unwrap();
    assert_eq!(
        get_config_key(&config, "runtime.daemon_disk_monitor_enabled").unwrap(),
        json!(false)
    );
    assert_eq!(
        get_config_key(&config, "runtime.daemon_disk_monitor_interval_secs").unwrap(),
        json!(120)
    );
    assert_eq!(
        get_config_key(&config, "runtime.daemon_disk_warn_free_bytes").unwrap(),
        json!(0)
    );
    assert_eq!(
        get_config_key(&config, "runtime.daemon_disk_warn_free_percent").unwrap(),
        json!(100)
    );
    assert!(set_config_key(
        &mut config,
        "runtime.daemon_disk_monitor_interval_secs",
        "0"
    )
    .is_err());
    assert!(set_config_key(&mut config, "runtime.daemon_disk_warn_free_bytes", "-1").is_err());
    assert!(set_config_key(&mut config, "runtime.daemon_disk_monitor_enabled", "maybe").is_err());

    for key in [
        "runtime.command_task_output_retention_bytes",
        "runtime.command_task_output_quota_bytes",
        "runtime.command_task_min_free_disk_bytes",
        "runtime.command_task_min_free_disk_percent",
        "runtime.daemon_disk_monitor_enabled",
        "runtime.daemon_disk_monitor_interval_secs",
        "runtime.daemon_disk_warn_free_bytes",
        "runtime.daemon_disk_warn_free_percent",
    ] {
        unset_config_key(&mut config, key).unwrap();
        assert_eq!(get_config_key(&config, key).unwrap(), Value::Null);
    }
}

#[test]
fn resolve_daemon_disk_monitor_config_precedence_defaults_and_clamping() {
    let default_resolved = resolve_daemon_disk_monitor_config(&HolonConfigFile::default());
    assert_eq!(
        default_resolved,
        DaemonDiskMonitorConfig {
            enabled: true,
            interval_secs: 60,
            warn_free_bytes: 5 * 1024 * 1024 * 1024,
            warn_free_percent: 0,
            warn_free_bytes_source: DaemonDiskThresholdSource::Default,
            warn_free_percent_source: DaemonDiskThresholdSource::Default,
        },
        "case=defaults"
    );
    assert_eq!(default_resolved, DaemonDiskMonitorConfig::default());

    struct Case {
        name: &'static str,
        enabled: Option<bool>,
        interval: Option<u64>,
        legacy_bytes: Option<u64>,
        legacy_percent: Option<u8>,
        new_bytes: Option<u64>,
        new_percent: Option<u8>,
        expected: DaemonDiskMonitorConfig,
    }
    let cases = [
        Case {
            name: "new_keys_beat_legacy",
            enabled: None,
            interval: None,
            legacy_bytes: Some(512 * 1024 * 1024),
            legacy_percent: Some(5),
            new_bytes: Some(2 * 1024 * 1024 * 1024),
            new_percent: Some(7),
            expected: DaemonDiskMonitorConfig {
                warn_free_bytes: 2 * 1024 * 1024 * 1024,
                warn_free_percent: 7,
                warn_free_bytes_source: DaemonDiskThresholdSource::NewKey,
                warn_free_percent_source: DaemonDiskThresholdSource::NewKey,
                ..DaemonDiskMonitorConfig::default()
            },
        },
        Case {
            name: "legacy_keys_when_new_unset",
            enabled: None,
            interval: None,
            legacy_bytes: Some(1024 * 1024),
            legacy_percent: Some(3),
            new_bytes: None,
            new_percent: None,
            expected: DaemonDiskMonitorConfig {
                warn_free_bytes: 1024 * 1024,
                warn_free_percent: 3,
                warn_free_bytes_source: DaemonDiskThresholdSource::LegacyKey,
                warn_free_percent_source: DaemonDiskThresholdSource::LegacyKey,
                ..DaemonDiskMonitorConfig::default()
            },
        },
        Case {
            name: "explicit_zero_overrides_legacy",
            enabled: None,
            interval: None,
            legacy_bytes: Some(512 * 1024 * 1024),
            legacy_percent: Some(5),
            new_bytes: Some(0),
            new_percent: Some(0),
            expected: DaemonDiskMonitorConfig {
                warn_free_bytes: 0,
                warn_free_percent: 0,
                warn_free_bytes_source: DaemonDiskThresholdSource::NewKey,
                warn_free_percent_source: DaemonDiskThresholdSource::NewKey,
                ..DaemonDiskMonitorConfig::default()
            },
        },
        Case {
            name: "independent_component_resolution",
            enabled: Some(false),
            interval: Some(30),
            legacy_bytes: None,
            legacy_percent: Some(4),
            new_bytes: Some(1024),
            new_percent: None,
            expected: DaemonDiskMonitorConfig {
                enabled: false,
                interval_secs: 30,
                warn_free_bytes: 1024,
                warn_free_percent: 4,
                warn_free_bytes_source: DaemonDiskThresholdSource::NewKey,
                warn_free_percent_source: DaemonDiskThresholdSource::LegacyKey,
            },
        },
        Case {
            name: "zero_interval_falls_back_to_default",
            enabled: None,
            interval: Some(0),
            legacy_bytes: None,
            legacy_percent: None,
            new_bytes: None,
            new_percent: None,
            expected: DaemonDiskMonitorConfig {
                interval_secs: DEFAULT_DAEMON_DISK_MONITOR_INTERVAL_SECS,
                ..DaemonDiskMonitorConfig::default()
            },
        },
        Case {
            name: "new_percent_above_100_clamped",
            enabled: None,
            interval: None,
            legacy_bytes: None,
            legacy_percent: Some(120),
            new_bytes: None,
            new_percent: Some(150),
            expected: DaemonDiskMonitorConfig {
                warn_free_percent: 100,
                warn_free_percent_source: DaemonDiskThresholdSource::NewKey,
                ..DaemonDiskMonitorConfig::default()
            },
        },
        Case {
            name: "legacy_percent_above_100_clamped",
            enabled: None,
            interval: None,
            legacy_bytes: None,
            legacy_percent: Some(120),
            new_bytes: None,
            new_percent: None,
            expected: DaemonDiskMonitorConfig {
                warn_free_percent: 100,
                warn_free_percent_source: DaemonDiskThresholdSource::LegacyKey,
                ..DaemonDiskMonitorConfig::default()
            },
        },
    ];

    for case in cases {
        let mut config = HolonConfigFile::default();
        config.runtime.daemon_disk_monitor_enabled = case.enabled;
        config.runtime.daemon_disk_monitor_interval_secs = case.interval;
        config.runtime.command_task_min_free_disk_bytes = case.legacy_bytes;
        config.runtime.command_task_min_free_disk_percent = case.legacy_percent;
        config.runtime.daemon_disk_warn_free_bytes = case.new_bytes;
        config.runtime.daemon_disk_warn_free_percent = case.new_percent;
        assert_eq!(
            resolve_daemon_disk_monitor_config(&config),
            case.expected,
            "case={}",
            case.name
        );
    }
}

#[test]
fn set_get_and_unset_round_trip_web_config() {
    let mut config = HolonConfigFile::default();
    set_config_key(&mut config, "web.providers.deepseek.kind", "deepseek").unwrap();
    set_config_key(
        &mut config,
        "web.providers.deepseek.credential_profile",
        "deepseek:default",
    )
    .unwrap();
    assert_eq!(
        get_config_key(&config, "web.providers.deepseek.kind").unwrap(),
        json!("deepseek")
    );
    assert_eq!(
        get_config_key(&config, "web.providers.deepseek.credential_profile").unwrap(),
        json!("deepseek:default")
    );
    unset_config_key(&mut config, "web.providers.deepseek").unwrap();
    set_config_key(&mut config, "web.fetch.enabled", "true").unwrap();
    set_config_key(
        &mut config,
        "web.fetch.allowed_hosts",
        "localhost:3000,127.0.0.1:5173",
    )
    .unwrap();
    set_config_key(&mut config, "web.search.provider", "duckduckgo").unwrap();
    set_config_key(&mut config, "web.search.builtin_provider.enabled", "false").unwrap();
    set_config_key(&mut config, "web.search.max_results", "3").unwrap();
    set_config_key(&mut config, "web.search.mode", "aggregate").unwrap();
    set_config_key(&mut config, "web.search.providers", "searx,brave").unwrap();
    set_config_key(&mut config, "web.search.max_provider_attempts", "2").unwrap();
    set_config_key(&mut config, "web.providers.brave.kind", "brave").unwrap();
    set_config_key(&mut config, "web.fetch.max_response_bytes", "12345").unwrap();
    set_config_key(&mut config, "web.fetch.timeout_seconds", "7").unwrap();
    set_config_key(&mut config, "web.fetch.max_redirects", "2").unwrap();

    assert_eq!(
        get_config_key(&config, "web.fetch.enabled").unwrap(),
        Value::Bool(true)
    );
    assert_eq!(
        get_config_key(&config, "web.fetch.allowed_hosts").unwrap(),
        json!(["localhost:3000", "127.0.0.1:5173"])
    );
    assert_eq!(
        get_config_key(&config, "web.search.provider").unwrap(),
        json!("duckduckgo")
    );
    assert_eq!(
        get_config_key(&config, "web.search.builtin_provider.enabled").unwrap(),
        Value::Bool(false)
    );
    assert_eq!(
        get_config_key(&config, "web.search.max_results").unwrap(),
        json!(3)
    );
    assert_eq!(
        get_config_key(&config, "web.search.mode").unwrap(),
        json!("aggregate")
    );
    assert_eq!(
        get_config_key(&config, "web.search.providers").unwrap(),
        json!(["searx", "brave"])
    );
    assert_eq!(
        get_config_key(&config, "web.search.max_provider_attempts").unwrap(),
        json!(2)
    );
    assert_eq!(
        get_config_key(&config, "web.providers.searx.capabilities").unwrap(),
        Value::Null
    );
    let capabilities = get_config_key(&config, "web.providers.brave.capabilities").unwrap();
    assert_eq!(capabilities["auth"], json!("api_key"));
    assert_eq!(capabilities["status"], json!("supported"));
    assert_eq!(capabilities["default_priority"], json!(80));
    let read_only_capabilities_error =
            "web.providers.brave.capabilities is derived read-only capability metadata; configure web.providers.<name>.kind instead";
    assert_eq!(
        set_config_key(
            &mut config,
            "web.providers.brave.capabilities",
            r#"{"status":"supported"}"#
        )
        .unwrap_err()
        .to_string(),
        read_only_capabilities_error
    );
    assert_eq!(
        unset_config_key(&mut config, "web.providers.brave.capabilities")
            .unwrap_err()
            .to_string(),
        read_only_capabilities_error
    );
    assert_eq!(
        get_config_key(&config, "web.providers.brave.kind").unwrap(),
        json!("brave")
    );
    assert_eq!(
        get_config_key(&config, "web.providers.brave.base_url").unwrap(),
        Value::Null
    );
    assert_eq!(
        get_config_key(&config, "web.fetch.max_response_bytes").unwrap(),
        json!(12_345)
    );
    assert_eq!(
        get_config_key(&config, "web.fetch.timeout_seconds").unwrap(),
        json!(7)
    );
    assert_eq!(
        get_config_key(&config, "web.fetch.max_redirects").unwrap(),
        json!(2)
    );

    unset_config_key(&mut config, "web.fetch.allowed_hosts").unwrap();
    unset_config_key(&mut config, "web.search.provider").unwrap();
    unset_config_key(&mut config, "web.search.builtin_provider.enabled").unwrap();
    unset_config_key(&mut config, "web.search.mode").unwrap();
    unset_config_key(&mut config, "web.search.providers").unwrap();
    unset_config_key(&mut config, "web.search.max_provider_attempts").unwrap();
    unset_config_key(&mut config, "web.providers.brave").unwrap();
    unset_config_key(&mut config, "web.fetch.max_response_bytes").unwrap();
    unset_config_key(&mut config, "web.fetch.timeout_seconds").unwrap();
    unset_config_key(&mut config, "web.fetch.max_redirects").unwrap();
    assert_eq!(
        get_config_key(&config, "web.fetch.allowed_hosts").unwrap(),
        json!([])
    );
    assert_eq!(
        get_config_key(&config, "web.search.provider").unwrap(),
        Value::Null
    );
    assert_eq!(
        get_config_key(&config, "web.search.builtin_provider.enabled").unwrap(),
        Value::Null
    );
    assert_eq!(
        get_config_key(&config, "web.search.mode").unwrap(),
        Value::Null
    );
    assert_eq!(
        get_config_key(&config, "web.search.providers").unwrap(),
        json!([])
    );
    assert_eq!(
        get_config_key(&config, "web.search.max_provider_attempts").unwrap(),
        Value::Null
    );
    assert_eq!(
        get_config_key(&config, "web.fetch.max_response_bytes").unwrap(),
        Value::Null
    );
}

#[test]
fn set_get_and_unset_round_trip_model_fallbacks_accepts_auto_marker() {
    let mut config = HolonConfigFile::default();
    set_config_key(
        &mut config,
        "model.fallbacks",
        r#"["auto","anthropic/claude-sonnet-4"]"#,
    )
    .unwrap();
    assert_eq!(
        get_config_key(&config, "model.fallbacks").unwrap(),
        Value::Array(vec![
            Value::String("auto".to_string()),
            Value::String("anthropic@default/claude-sonnet-4".to_string()),
        ])
    );

    unset_config_key(&mut config, "model.fallbacks").unwrap();
    assert_eq!(
        get_config_key(&config, "model.fallbacks").unwrap(),
        Value::Array(Vec::new())
    );
}

#[test]
fn set_get_and_unset_round_trip_unknown_model_fallback_field() {
    let mut config = HolonConfigFile::default();
    set_config_key(
        &mut config,
        "model.unknown_fallback.prompt_budget_estimated_tokens",
        "64000",
    )
    .unwrap();
    set_config_key(
        &mut config,
        "model.unknown_fallback.runtime_max_output_tokens",
        "4096",
    )
    .unwrap();
    assert_eq!(
        get_config_key(
            &config,
            "model.unknown_fallback.prompt_budget_estimated_tokens"
        )
        .unwrap(),
        json!(64_000)
    );
    assert_eq!(
        get_config_key(&config, "model.unknown_fallback.runtime_max_output_tokens").unwrap(),
        json!(4_096)
    );

    unset_config_key(
        &mut config,
        "model.unknown_fallback.prompt_budget_estimated_tokens",
    )
    .unwrap();
    assert_eq!(
        get_config_key(
            &config,
            "model.unknown_fallback.prompt_budget_estimated_tokens"
        )
        .unwrap(),
        Value::Null
    );
    assert_eq!(
        get_config_key(&config, "model.unknown_fallback.runtime_max_output_tokens").unwrap(),
        json!(4_096)
    );

    unset_config_key(
        &mut config,
        "model.unknown_fallback.runtime_max_output_tokens",
    )
    .unwrap();
    assert_eq!(
        get_config_key(&config, "model.unknown_fallback").unwrap(),
        Value::Null
    );
}

#[test]
fn built_in_provider_registry_declares_provider_specific_builtin_search() {
    let registry = built_in_provider_registry_with_settings(&HashMap::new()).unwrap();

    let openai_codex = registry.get(&ProviderId::openai_codex()).unwrap();
    let openai_codex_search = openai_codex.builtin_web_search.as_ref().unwrap();
    assert_eq!(
        openai_codex_search.kind,
        ProviderNativeWebSearchKind::OpenAi
    );
    assert_eq!(openai_codex_search.advertised_tool_type, "web_search");
    assert_eq!(openai_codex_search.backend_kind, "openai_codex_web_search");

    let anthropic = registry.get(&ProviderId::anthropic()).unwrap();
    let anthropic_search = anthropic.builtin_web_search.as_ref().unwrap();
    assert_eq!(
        anthropic_search.kind,
        ProviderNativeWebSearchKind::Anthropic
    );
    assert_eq!(anthropic_search.advertised_tool_type, "web_search_20250305");
    assert_eq!(anthropic_search.backend_kind, "anthropic_web_search");

    let zai = registry.get(&ProviderId::parse("zai").unwrap()).unwrap();
    let zai_search = zai.builtin_web_search.as_ref().unwrap();
    assert_eq!(zai_search.kind, ProviderNativeWebSearchKind::Anthropic);
    assert_eq!(zai_search.advertised_tool_type, "web_search_20250305");
    assert_eq!(zai_search.backend_kind, "zai_web_search_prime");

    let deepseek = registry
        .get(&ProviderId::parse("deepseek").unwrap())
        .unwrap();
    let deepseek_search = deepseek.builtin_web_search.as_ref().unwrap();
    assert_eq!(deepseek_search.kind, ProviderNativeWebSearchKind::DeepSeek);
    assert_eq!(deepseek_search.advertised_tool_type, "web_search_20250305");
    assert_eq!(deepseek_search.backend_kind, "deepseek_web_search");

    let gemini = registry.get(&ProviderId::gemini()).unwrap();
    let gemini_search = gemini.builtin_web_search.as_ref().unwrap();
    assert_eq!(gemini_search.kind, ProviderNativeWebSearchKind::Gemini);
    assert_eq!(gemini_search.advertised_tool_type, "google_search");
    assert_eq!(gemini_search.backend_kind, "gemini_web_search");

    let xai = registry.get(&ProviderId::parse("xai").unwrap()).unwrap();
    assert_eq!(xai.transport, ProviderTransportKind::OpenAiResponses);
    assert_eq!(xai.reasoning_effort.as_deref(), Some("medium"));
    assert!(xai.builtin_web_search.is_none());
}

#[test]
fn set_get_and_unset_round_trip_models_catalog_object_and_validate() {
    let mut config = HolonConfigFile::default();
    set_config_key(
        &mut config,
        "models.catalog",
        r#"{"anthropic/claude-sonnet-4-6":{"prompt_budget_estimated_tokens":32000,"capabilities":{"image_input":true}}}"#,
    )
    .unwrap();
    assert_eq!(
        get_config_key(&config, "models.catalog").unwrap(),
        json!({
            "anthropic/claude-sonnet-4-6": {
                "capabilities": {
                    "image_input": true
                },
                "prompt_budget_estimated_tokens": 32_000
            }
        })
    );

    unset_config_key(&mut config, "models.catalog").unwrap();
    assert_eq!(
        get_config_key(&config, "models.catalog").unwrap(),
        json!({})
    );

    for (case, payload, expected_error) in [
        (
            "invalid_model_ref",
            r#"{"gpt-5.4":{"prompt_budget_estimated_tokens":32000}}"#,
            "expected provider/model",
        ),
        (
            "invalid_effective_context_percent",
            r#"{"anthropic/claude-sonnet-4-6":{"effective_context_window_percent":0}}"#,
            "effective_context_window_percent expects an integer from 1 to 100",
        ),
    ] {
        let mut invalid = HolonConfigFile::default();
        let err = set_config_key(&mut invalid, "models.catalog", payload).unwrap_err();
        assert!(
            err.to_string().contains(expected_error),
            "case={case}: {err}"
        );
    }
}

#[test]
fn custom_provider_auth_requires_explicit_contract() {
    let id = ProviderId::parse("openrouter").unwrap();
    let auth = ProviderAuthConfig {
        source: CredentialSource::Env,
        kind: CredentialKind::ApiKey,
        env: None,
        profile: None,
        external: None,
        client_id: None,
    };
    let err = super::validate_provider_auth(&id, &auth).unwrap_err();
    assert!(err.to_string().contains("requires auth.env"));
}

#[test]
fn validate_provider_builtin_web_search_contracts() {
    let env_auth = ProviderAuthConfig {
        source: CredentialSource::Env,
        kind: CredentialKind::ApiKey,
        env: Some("CUSTOM_API_KEY".into()),
        profile: None,
        external: None,
        client_id: None,
    };
    let codex_auth = ProviderAuthConfig {
        source: CredentialSource::ExternalCli,
        kind: CredentialKind::SessionToken,
        env: None,
        profile: None,
        external: Some("codex_cli".into()),
        client_id: None,
    };

    for (case, provider, transport, base_url, auth, search, expected_err) in [
        (
            "empty_advertised_tool_type",
            "custom-anthropic",
            ProviderTransportKind::AnthropicMessages,
            "https://api.example.com",
            env_auth.clone(),
            ProviderBuiltinWebSearchConfig {
                enabled: true,
                kind: ProviderNativeWebSearchKind::Anthropic,
                advertised_tool_type: String::new(),
                backend_kind: "custom_backend".into(),
            },
            Some("advertised_tool_type"),
        ),
        (
            "transport_kind_mismatch",
            "custom-openai",
            ProviderTransportKind::OpenAiResponses,
            "https://api.example.com",
            env_auth.clone(),
            ProviderBuiltinWebSearchConfig {
                enabled: true,
                kind: ProviderNativeWebSearchKind::Anthropic,
                advertised_tool_type: "web_search_20250305".into(),
                backend_kind: "custom_backend".into(),
            },
            Some("incompatible with transport"),
        ),
        (
            "wrong_openai_tool_type",
            "custom-openai",
            ProviderTransportKind::OpenAiResponses,
            "https://api.example.com",
            env_auth,
            ProviderBuiltinWebSearchConfig {
                enabled: true,
                kind: ProviderNativeWebSearchKind::OpenAi,
                advertised_tool_type: "web_search_20250305".into(),
                backend_kind: "custom_backend".into(),
            },
            Some("web_search_preview"),
        ),
        (
            "valid_codex_tool_type",
            "openai-codex",
            ProviderTransportKind::OpenAiCodexResponses,
            "https://chatgpt.com/backend-api/codex",
            codex_auth.clone(),
            ProviderBuiltinWebSearchConfig {
                enabled: true,
                kind: ProviderNativeWebSearchKind::OpenAi,
                advertised_tool_type: "web_search".into(),
                backend_kind: "openai_codex_web_search".into(),
            },
            None,
        ),
        (
            "wrong_codex_tool_type",
            "openai-codex",
            ProviderTransportKind::OpenAiCodexResponses,
            "https://chatgpt.com/backend-api/codex",
            codex_auth,
            ProviderBuiltinWebSearchConfig {
                enabled: true,
                kind: ProviderNativeWebSearchKind::OpenAi,
                advertised_tool_type: "web_search_preview".into(),
                backend_kind: "openai_codex_web_search".into(),
            },
            Some("web_search for OpenAI Codex"),
        ),
    ] {
        let id = ProviderId::parse(provider).unwrap();
        let config = ProviderConfigFile {
            transport,
            base_url: base_url.into(),
            auth,
            builtin_web_search: Some(search),
            ..Default::default()
        };
        let result = validate_provider_config(&id, &config);
        match expected_err {
            None => result.unwrap_or_else(|e| panic!("case={case}: unexpected error {e}")),
            Some(substr) => {
                let err = result
                    .expect_err(&format!("case={case}: expected validation error"))
                    .to_string();
                assert!(
                    err.contains(substr),
                    "case={case}: expected `{substr}` in `{err}`"
                );
            }
        }
    }
}

#[test]
fn materialize_provider_config_preserves_or_overrides_builtin_codex_fields() {
    let settings_env = HashMap::new();
    let id = ProviderId::openai_codex();
    let built_in = built_in_provider_registry_with_settings(&settings_env)
        .unwrap()
        .remove(&id)
        .unwrap();
    assert!(built_in.builtin_web_search.is_some());

    let codex_auth = ProviderAuthConfig {
        source: CredentialSource::ExternalCli,
        kind: CredentialKind::SessionToken,
        env: None,
        profile: None,
        external: Some("codex_cli".into()),
        client_id: None,
    };

    let disabled_search = super::materialize_provider_config(
        id.clone(),
        ProviderConfigFile {
            transport: ProviderTransportKind::OpenAiCodexResponses,
            base_url: "https://chatgpt.com/backend-api/codex".into(),
            auth: codex_auth.clone(),
            builtin_web_search: Some(ProviderBuiltinWebSearchConfig {
                enabled: false,
                kind: ProviderNativeWebSearchKind::OpenAi,
                advertised_tool_type: "web_search".into(),
                backend_kind: "openai_codex_web_search".into(),
            }),
            ..Default::default()
        },
        &settings_env,
        &CredentialStoreFile::default(),
        Some(built_in.clone()),
    )
    .unwrap();
    assert_eq!(disabled_search.id, id);
    assert!(disabled_search.builtin_web_search.is_none());

    let preserved = super::materialize_provider_config(
        id,
        ProviderConfigFile {
            transport: ProviderTransportKind::OpenAiCodexResponses,
            base_url: "https://codex.example/backend-api".into(),
            auth: codex_auth,
            ..Default::default()
        },
        &settings_env,
        &CredentialStoreFile::default(),
        Some(built_in),
    )
    .unwrap();
    assert_eq!(preserved.base_url, "https://codex.example/backend-api");
    assert!(preserved.codex_home.is_some());
    assert_eq!(preserved.originator.as_deref(), Some("codex_cli_rs"));
    assert_eq!(preserved.reasoning_effort.as_deref(), Some("low"));
}

#[test]
fn builtin_implicit_cache_providers_declare_no_cache_control_capability() {
    let providers = built_in_provider_registry_with_settings(&HashMap::new()).unwrap();
    for name in ["deepseek", "bigmodel"] {
        let provider = providers.get(&ProviderId::parse(name).unwrap()).unwrap();
        assert!(
            !provider.context_management.cache_capabilities.cache_control,
            "{name} caches implicitly and should not receive cache_control mimicry"
        );
    }
    for name in ["anthropic", "dashscope"] {
        let provider = providers.get(&ProviderId::parse(name).unwrap()).unwrap();
        assert!(
            provider.context_management.cache_capabilities.cache_control,
            "{name} honors explicit cache_control breakpoints"
        );
    }
}

#[test]
fn provider_config_file_overrides_cache_capabilities() {
    let id = ProviderId::parse("deepseek").unwrap();
    let built_in = built_in_provider_registry_with_settings(&HashMap::new())
        .unwrap()
        .remove(&id)
        .unwrap();
    assert!(!built_in.context_management.cache_capabilities.cache_control);

    let runtime = super::materialize_provider_config(
        id.clone(),
        ProviderConfigFile {
            timeouts: Default::default(),
            discovery: None,
            headers: Default::default(),
            cache_capabilities: Some(AnthropicCacheCapabilities {
                cache_control: true,
            }),
            transport: ProviderTransportKind::AnthropicMessages,
            base_url: "https://api.deepseek.com/anthropic".into(),
            auth: Default::default(),
            reasoning_effort: None,
            builtin_web_search: None,
            endpoints: BTreeMap::new(),
            plans: BTreeMap::new(),
        },
        &HashMap::new(),
        &CredentialStoreFile::default(),
        Some(built_in),
    )
    .unwrap();

    assert!(runtime.context_management.cache_capabilities.cache_control);
}

#[test]
fn provider_cache_capabilities_config_key_round_trip() {
    let mut config = HolonConfigFile::default();
    let key = "providers.deepseek.cache_capabilities.cache_control";

    // No override persisted yet: get reports null instead of the builtin default.
    assert_eq!(get_config_key(&config, key).unwrap(), json!(null));

    set_config_key(&mut config, key, "true").unwrap();
    assert_eq!(get_config_key(&config, key).unwrap(), json!(true));
    assert_eq!(
        config
            .providers
            .get(&ProviderId::parse("deepseek").unwrap())
            .unwrap()
            .cache_capabilities,
        Some(AnthropicCacheCapabilities {
            cache_control: true
        })
    );

    set_config_key(&mut config, key, "false").unwrap();
    assert_eq!(get_config_key(&config, key).unwrap(), json!(false));

    unset_config_key(&mut config, key).unwrap();
    assert_eq!(get_config_key(&config, key).unwrap(), json!(null));
    assert_eq!(
        config
            .providers
            .get(&ProviderId::parse("deepseek").unwrap())
            .unwrap()
            .cache_capabilities,
        None
    );
}

#[test]
fn materialize_provider_config_resolves_env_and_credential_profile_sources() {
    let id = ProviderId::parse("openrouter").unwrap();

    let mut settings_env = HashMap::new();
    settings_env.insert("OPENROUTER_API_KEY".to_string(), "settings-key".to_string());
    let env_runtime = super::materialize_provider_config(
        id.clone(),
        ProviderConfigFile {
            transport: ProviderTransportKind::OpenAiResponses,
            base_url: "https://openrouter.example/v1".into(),
            auth: ProviderAuthConfig {
                source: CredentialSource::Env,
                kind: CredentialKind::ApiKey,
                env: Some("OPENROUTER_API_KEY".into()),
                ..Default::default()
            },
            ..Default::default()
        },
        &settings_env,
        &CredentialStoreFile::default(),
        None,
    )
    .unwrap();
    assert_eq!(env_runtime.id, id);
    assert_eq!(env_runtime.credential.as_deref(), Some("settings-key"));

    let mut credential_store = CredentialStoreFile::default();
    credential_store.profiles.insert(
        "openrouter:default".into(),
        super::CredentialProfileFile {
            kind: CredentialKind::ApiKey,
            material: "profile-value".into(),
            ..Default::default()
        },
    );
    let profile_runtime = super::materialize_provider_config(
        id.clone(),
        ProviderConfigFile {
            transport: ProviderTransportKind::OpenAiResponses,
            base_url: "https://openrouter.example/v1".into(),
            auth: ProviderAuthConfig {
                source: CredentialSource::AuthProfile,
                kind: CredentialKind::ApiKey,
                profile: Some(" openrouter:default ".into()),
                ..Default::default()
            },
            ..Default::default()
        },
        &HashMap::new(),
        &credential_store,
        None,
    )
    .unwrap();
    assert_eq!(profile_runtime.id, id);
    assert_eq!(profile_runtime.credential.as_deref(), Some("profile-value"));
}

#[test]
fn credential_source_accepts_credential_profile_alias() {
    assert_eq!(
        CredentialSource::parse("credential_profile").unwrap(),
        CredentialSource::AuthProfile
    );
    assert_eq!(
        CredentialSource::parse("auth_profile").unwrap(),
        CredentialSource::AuthProfile
    );
    assert_eq!(CredentialSource::AuthProfile.as_str(), "credential_profile");
}

#[test]
fn credential_store_lists_profiles_without_raw_material() {
    let dir = tempdir().unwrap();
    let path = credential_store_path(dir.path());

    let status = set_credential_profile_at(
        &path,
        "openai:default",
        CredentialKind::ApiKey,
        "sk-test-value".into(),
    )
    .unwrap();

    assert_eq!(status.profile, "openai:default");
    let profiles = list_credential_profiles_at(&path).unwrap();
    assert_eq!(
        serde_json::to_value(&profiles).unwrap(),
        json!([{
            "profile": "openai:default",
            "kind": "api_key",
            "configured": true,
            "has_material": true,
            "has_username": false,
            "has_password": false,
            "has_oauth": false,
            "field_keys": [],
            "header_keys": []
        }])
    );
    let raw = fs::read_to_string(&path).unwrap();
    assert!(raw.contains("sk-test-value"));
    assert!(!serde_json::to_string(&profiles)
        .unwrap()
        .contains("sk-test-value"));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn vercel_ai_gateway_prefers_oidc_bearer_token_over_api_key() {
    let mut settings_env = HashMap::new();
    settings_env.insert("VERCEL_OIDC_TOKEN".to_string(), "oidc-token".to_string());
    settings_env.insert("AI_GATEWAY_API_KEY".to_string(), "api-key".to_string());

    let providers = super::built_in_provider_registry_with_settings(&settings_env).unwrap();
    let vercel_ai_gateway = providers
        .get(&ProviderId::parse("vercel-ai-gateway").unwrap())
        .unwrap();

    assert_eq!(
        vercel_ai_gateway.transport,
        ProviderTransportKind::AnthropicMessages
    );
    assert_eq!(vercel_ai_gateway.auth.source, CredentialSource::Env);
    assert_eq!(vercel_ai_gateway.auth.kind, CredentialKind::BearerToken);
    assert_eq!(
        vercel_ai_gateway.auth.env.as_deref(),
        Some("VERCEL_OIDC_TOKEN")
    );
    assert_eq!(vercel_ai_gateway.credential.as_deref(), Some("oidc-token"));
}

#[test]
fn built_in_provider_default_config_resolves_known_and_unknown_provider() {
    let settings_env = HashMap::new();

    let known = super::built_in_provider_default_config_with_settings(
        &ProviderId::parse("zai").unwrap(),
        &settings_env,
    )
    .unwrap()
    .expect("expected built-in default");
    assert_eq!(known.transport, ProviderTransportKind::AnthropicMessages);
    assert_eq!(known.base_url, "https://api.z.ai/api/anthropic");
    assert_eq!(known.auth.source, CredentialSource::None);
    assert_eq!(known.auth.kind, CredentialKind::None);
    assert!(known.auth.env.is_none());

    let unknown = super::built_in_provider_default_config_with_settings(
        &ProviderId::parse("unknown-provider").unwrap(),
        &settings_env,
    )
    .unwrap();
    assert!(unknown.is_none());
}

#[test]
fn built_in_magpie_provider_is_zero_config_and_usable_without_api_key() {
    let settings_env = HashMap::new();
    let providers = super::built_in_provider_registry_with_settings(&settings_env).unwrap();
    let magpie = providers
        .get(&ProviderId::parse("magpie").unwrap())
        .expect("built-in magpie provider");

    assert_eq!(magpie.transport, ProviderTransportKind::AnthropicMessages);
    assert_eq!(magpie.base_url, "http://127.0.0.1:3425");
    // The built-in declares an optional Holon-side `MAGPIE_API_KEY`; without it
    // the provider is still usable because loopback Magpie accepts anonymous
    // requests.
    assert_eq!(magpie.auth.source, CredentialSource::Env);
    assert_eq!(magpie.auth.kind, CredentialKind::ApiKey);
    assert_eq!(magpie.auth.env.as_deref(), Some("MAGPIE_API_KEY"));
    assert!(magpie.credential.is_none());
    assert!(provider_has_usable_auth(magpie));
    // The credential stays optional for discovery: without a key the effective
    // plan is not `Unauthenticated`, so discovery still runs anonymously.
    let status = holon_provider::model_discovery::discovery_cache_status_for_provider(
        magpie,
        None,
        &holon_provider::model_discovery::ModelDiscoveryCacheFile::default(),
        std::time::Duration::from_secs(3600),
        false,
    );
    assert!(status.supports_auto_refresh);
    assert_ne!(
        status.state,
        holon_provider::model_discovery::ModelDiscoveryCacheState::Unauthenticated
    );

    let default_config = super::built_in_provider_default_config_with_settings(
        &ProviderId::parse("magpie").unwrap(),
        &settings_env,
    )
    .unwrap()
    .expect("expected built-in magpie default");
    assert_eq!(
        default_config.transport,
        ProviderTransportKind::AnthropicMessages
    );
    assert_eq!(default_config.base_url, "http://127.0.0.1:3425");
    // The default config template keeps the built-in optional key binding so
    // a persisted `providers.magpie` entry (for example a custom base_url)
    // does not silently drop the optional credential contract; the key stays
    // optional and unset here.
    assert_eq!(default_config.auth.source, CredentialSource::Env);
    assert_eq!(default_config.auth.kind, CredentialKind::ApiKey);
    assert_eq!(default_config.auth.env.as_deref(), Some("MAGPIE_API_KEY"));

    let doc_entries = super::built_in_provider_doc_entries().unwrap();
    let entry = doc_entries
        .iter()
        .find(|entry| entry.legacy_provider.as_str() == "magpie")
        .expect("magpie should be projected into the provider catalog");
    assert_eq!(entry.provider.as_str(), "magpie");
    assert_eq!(entry.endpoint.as_str(), "default");
    assert_eq!(entry.transport, ProviderTransportKind::AnthropicMessages);
    assert_eq!(entry.base_url, "http://127.0.0.1:3425");
    assert_eq!(entry.auth_env.as_deref(), Some("MAGPIE_API_KEY"));
}

#[test]
fn magpie_explicit_config_overrides_built_in_defaults() {
    let mut config = HolonConfigFile::default();
    set_config_key(
        &mut config,
        "providers.magpie.base_url",
        "http://127.0.0.1:4325",
    )
    .unwrap();

    let registry =
        resolve_provider_registry(&config, &HashMap::new(), &CredentialStoreFile::default())
            .unwrap();
    let magpie = registry
        .get(&ProviderId::parse("magpie").unwrap())
        .expect("magpie provider");
    assert_eq!(magpie.base_url, "http://127.0.0.1:4325");
    assert_eq!(magpie.transport, ProviderTransportKind::AnthropicMessages);
    // An explicit `providers.magpie` block keeps the built-in optional key
    // binding from the default template; the key itself stays optional
    // (unset here), so the provider remains usable without it.
    assert_eq!(magpie.auth.source, CredentialSource::Env);
    assert_eq!(magpie.auth.env.as_deref(), Some("MAGPIE_API_KEY"));
    assert!(provider_has_usable_auth(magpie));

    // Opting into env auth resolves a credential when the variable is set.
    set_config_key(&mut config, "providers.magpie.auth.source", "env").unwrap();
    set_config_key(&mut config, "providers.magpie.auth.kind", "api_key").unwrap();
    set_config_key(&mut config, "providers.magpie.auth.env", "MAGPIE_API_KEY").unwrap();
    let settings_env =
        HashMap::from([("MAGPIE_API_KEY".to_string(), "magpie-app-key".to_string())]);
    let registry =
        resolve_provider_registry(&config, &settings_env, &CredentialStoreFile::default()).unwrap();
    let magpie = registry
        .get(&ProviderId::parse("magpie").unwrap())
        .expect("magpie provider");
    assert_eq!(magpie.auth.source, CredentialSource::Env);
    assert_eq!(magpie.auth.env.as_deref(), Some("MAGPIE_API_KEY"));
    assert_eq!(magpie.credential.as_deref(), Some("magpie-app-key"));
    assert!(provider_has_usable_auth(magpie));
}

#[test]
fn built_in_trustedrouter_provider_uses_openai_chat_and_public_discovery() {
    use holon_domain::model_values::{
        provider_definition, ModelDiscoveryAuth, ModelDiscoveryDecoder, ModelDiscoveryRoute,
        ProviderCatalogPolicy,
    };

    let definition = provider_definition("trustedrouter").expect("built-in trustedrouter");
    assert_eq!(
        definition.catalog_policy,
        ProviderCatalogPolicy::DiscoveryOnly
    );
    let discovery = definition
        .discovery
        .expect("trustedrouter discovery definition");
    assert_eq!(discovery.auth, ModelDiscoveryAuth::Public);
    assert_eq!(discovery.route, ModelDiscoveryRoute::OpenAiV1);
    assert_eq!(discovery.decoder, ModelDiscoveryDecoder::TrustedRouter);

    let empty_env = HashMap::new();
    let providers = super::built_in_provider_registry_with_settings(&empty_env).unwrap();
    let trustedrouter = providers
        .get(&ProviderId::parse("trustedrouter").unwrap())
        .expect("built-in trustedrouter provider");

    assert_eq!(
        trustedrouter.transport,
        ProviderTransportKind::OpenAiChatCompletions
    );
    assert_eq!(trustedrouter.base_url, "https://api.trustedrouter.com/v1");
    assert_eq!(trustedrouter.auth.source, CredentialSource::Env);
    assert_eq!(trustedrouter.auth.kind, CredentialKind::ApiKey);
    assert_eq!(
        trustedrouter.auth.env.as_deref(),
        Some("TRUSTEDROUTER_API_KEY")
    );
    assert!(trustedrouter.credential.is_none());
    assert!(!provider_has_usable_auth(trustedrouter));

    // Public discovery remains refreshable without an inference API key.
    let status = holon_provider::model_discovery::discovery_cache_status_for_provider(
        trustedrouter,
        None,
        &holon_provider::model_discovery::ModelDiscoveryCacheFile::default(),
        std::time::Duration::from_secs(3600),
        false,
    );
    assert!(status.supports_auto_refresh);
    assert_eq!(
        status.state,
        holon_provider::model_discovery::ModelDiscoveryCacheState::Missing
    );

    let with_key = HashMap::from([(
        "TRUSTEDROUTER_API_KEY".to_string(),
        "tr-test-key".to_string(),
    )]);
    let providers_with_key = super::built_in_provider_registry_with_settings(&with_key).unwrap();
    let configured = providers_with_key
        .get(&ProviderId::parse("trustedrouter").unwrap())
        .expect("built-in trustedrouter provider");
    assert_eq!(configured.credential.as_deref(), Some("tr-test-key"));
    assert!(provider_has_usable_auth(configured));

    let doc_entries = super::built_in_provider_doc_entries().unwrap();
    let entry = doc_entries
        .iter()
        .find(|entry| entry.legacy_provider.as_str() == "trustedrouter")
        .expect("trustedrouter should be projected into the provider catalog");
    assert_eq!(entry.provider.as_str(), "trustedrouter");
    assert_eq!(entry.endpoint.as_str(), "default");
    assert_eq!(
        entry.transport,
        ProviderTransportKind::OpenAiChatCompletions
    );
    assert_eq!(entry.base_url, "https://api.trustedrouter.com/v1");
    assert_eq!(entry.auth_env.as_deref(), Some("TRUSTEDROUTER_API_KEY"));
    assert!(!entry.credential_optional);
}

#[test]
fn built_in_martllm_provider_uses_openai_chat_and_public_discovery() {
    use holon_domain::model_values::{
        provider_definition, ModelDiscoveryAuth, ModelDiscoveryDecoder, ModelDiscoveryRoute,
        ProviderCatalogPolicy,
    };

    let definition = provider_definition("martllm").expect("built-in martllm");
    assert_eq!(
        definition.catalog_policy,
        ProviderCatalogPolicy::DiscoveryOnly
    );
    let discovery = definition.discovery.expect("martllm discovery definition");
    assert_eq!(discovery.auth, ModelDiscoveryAuth::Public);
    assert_eq!(discovery.route, ModelDiscoveryRoute::OpenAiV1);
    assert_eq!(discovery.decoder, ModelDiscoveryDecoder::Martllm);

    let empty_env = HashMap::new();
    let providers = super::built_in_provider_registry_with_settings(&empty_env).unwrap();
    let martllm = providers
        .get(&ProviderId::parse("martllm").unwrap())
        .expect("built-in martllm provider");

    assert_eq!(
        martllm.transport,
        ProviderTransportKind::OpenAiChatCompletions
    );
    assert_eq!(martllm.base_url, "https://api.martllm.com/v1");
    assert_eq!(martllm.auth.source, CredentialSource::Env);
    assert_eq!(martllm.auth.kind, CredentialKind::ApiKey);
    assert_eq!(martllm.auth.env.as_deref(), Some("MARTLLM_API_KEY"));
    assert!(martllm.credential.is_none());
    assert!(!provider_has_usable_auth(martllm));

    // Public discovery remains refreshable without an inference API key.
    let status = holon_provider::model_discovery::discovery_cache_status_for_provider(
        martllm,
        None,
        &holon_provider::model_discovery::ModelDiscoveryCacheFile::default(),
        std::time::Duration::from_secs(3600),
        false,
    );
    assert!(status.supports_auto_refresh);
    assert_eq!(
        status.state,
        holon_provider::model_discovery::ModelDiscoveryCacheState::Missing
    );

    let with_key = HashMap::from([("MARTLLM_API_KEY".to_string(), "mart_test-key".to_string())]);
    let providers_with_key = super::built_in_provider_registry_with_settings(&with_key).unwrap();
    let configured = providers_with_key
        .get(&ProviderId::parse("martllm").unwrap())
        .expect("built-in martllm provider");
    assert_eq!(configured.credential.as_deref(), Some("mart_test-key"));
    assert!(provider_has_usable_auth(configured));

    let doc_entries = super::built_in_provider_doc_entries().unwrap();
    let entry = doc_entries
        .iter()
        .find(|entry| entry.legacy_provider.as_str() == "martllm")
        .expect("martllm should be projected into the provider catalog");
    assert_eq!(entry.provider.as_str(), "martllm");
    assert_eq!(entry.endpoint.as_str(), "default");
    assert_eq!(
        entry.transport,
        ProviderTransportKind::OpenAiChatCompletions
    );
    assert_eq!(entry.base_url, "https://api.martllm.com/v1");
    assert_eq!(entry.auth_env.as_deref(), Some("MARTLLM_API_KEY"));
    assert!(!entry.credential_optional);
}

#[test]
fn built_in_aiapi_network_provider_uses_openai_chat_and_keyed_discovery() {
    use holon_domain::model_values::{
        provider_definition, ModelDiscoveryAuth, ModelDiscoveryDecoder, ModelDiscoveryRoute,
        ProviderCatalogPolicy,
    };

    let definition = provider_definition("aiapi-network").expect("built-in aiapi-network");
    assert_eq!(
        definition.catalog_policy,
        ProviderCatalogPolicy::DiscoveryOnly
    );
    let discovery = definition
        .discovery
        .expect("aiapi-network discovery definition");
    assert_eq!(discovery.auth, ModelDiscoveryAuth::Required);
    assert_eq!(discovery.route, ModelDiscoveryRoute::OpenAiV1);
    assert_eq!(discovery.decoder, ModelDiscoveryDecoder::AiApiNetwork);

    let empty_env = HashMap::new();
    let providers = super::built_in_provider_registry_with_settings(&empty_env).unwrap();
    let aiapi_network = providers
        .get(&ProviderId::parse("aiapi-network").unwrap())
        .expect("built-in aiapi-network provider");

    assert_eq!(
        aiapi_network.transport,
        ProviderTransportKind::OpenAiChatCompletions
    );
    assert_eq!(aiapi_network.base_url, "https://api.aiapi.network/v1");
    assert_eq!(aiapi_network.auth.source, CredentialSource::Env);
    assert_eq!(aiapi_network.auth.kind, CredentialKind::ApiKey);
    assert_eq!(
        aiapi_network.auth.env.as_deref(),
        Some("AIAPI_NETWORK_API_KEY")
    );
    assert!(aiapi_network.credential.is_none());
    assert!(!provider_has_usable_auth(aiapi_network));

    let with_key = HashMap::from([("AIAPI_NETWORK_API_KEY".to_string(), "test-key".to_string())]);
    let providers_with_key = super::built_in_provider_registry_with_settings(&with_key).unwrap();
    let configured = providers_with_key
        .get(&ProviderId::parse("aiapi-network").unwrap())
        .expect("built-in aiapi-network provider");
    assert_eq!(configured.credential.as_deref(), Some("test-key"));
    assert!(provider_has_usable_auth(configured));

    let doc_entries = super::built_in_provider_doc_entries().unwrap();
    let entry = doc_entries
        .iter()
        .find(|entry| entry.legacy_provider.as_str() == "aiapi-network")
        .expect("aiapi-network should be projected into the provider catalog");
    assert_eq!(entry.provider.as_str(), "aiapi-network");
    assert_eq!(entry.endpoint.as_str(), "default");
    assert_eq!(
        entry.transport,
        ProviderTransportKind::OpenAiChatCompletions
    );
    assert_eq!(entry.base_url, "https://api.aiapi.network/v1");
    assert_eq!(entry.auth_env.as_deref(), Some("AIAPI_NETWORK_API_KEY"));
    assert!(!entry.credential_optional);
}

#[test]
fn materialized_magpie_preserves_optional_api_key_and_plan_alias_auth() {
    let settings_env = HashMap::new();
    let magpie_id = ProviderId::parse("magpie").unwrap();
    let template = super::built_in_provider_default_config_with_settings(&magpie_id, &settings_env)
        .unwrap()
        .expect("magpie default config");
    assert_eq!(template.auth.kind, CredentialKind::ApiKey);
    assert_eq!(template.auth.env.as_deref(), Some("MAGPIE_API_KEY"));

    let providers = super::built_in_provider_registry_with_settings(&settings_env).unwrap();
    let built_in = providers.get(&magpie_id).cloned().expect("built-in magpie");

    let mut legacy_empty_auth = template.clone();
    legacy_empty_auth.auth = ProviderAuthConfig::default();

    for (case, stored) in [
        ("default_template", template),
        ("legacy_empty_auth", legacy_empty_auth),
    ] {
        let runtime = super::materialize_provider_config(
            magpie_id.clone(),
            stored,
            &settings_env,
            &CredentialStoreFile::default(),
            Some(built_in.clone()),
        )
        .unwrap();
        assert_eq!(runtime.auth.source, CredentialSource::Env, "case={case}");
        assert_eq!(runtime.auth.kind, CredentialKind::ApiKey, "case={case}");
        assert_eq!(
            runtime.auth.env.as_deref(),
            Some("MAGPIE_API_KEY"),
            "case={case}"
        );
        assert!(runtime.credential.is_none(), "case={case}");
        assert!(provider_has_usable_auth(&runtime), "case={case}");
    }

    // Plan aliases materialize with `id = <provider>-<plan>` while
    // `route_provider` keeps the provider identity; anonymous-access checks
    // must follow the route provider.
    let mut alias = built_in;
    alias.id = ProviderId::parse("magpie-solo").unwrap();
    assert_ne!(alias.id.as_str(), alias.route_provider.as_str());
    assert!(provider_has_usable_auth(&alias), "case=plan_alias");
}

#[test]
fn resolve_model_selection_handles_explicit_auto_mixed_and_unauthenticated() {
    let providers = provider_registry_for_tests(
        Some("openai-key"),
        Some("anthropic-token"),
        tempdir().unwrap().path().join("codex-home"),
    );

    for (case, explicit_default, explicit_fallbacks, expected_default, expected_fallbacks) in [
        (
            "explicit_config_wins",
            Some(route_ref("anthropic/claude-sonnet-4-6")),
            Some(vec![
                super::FallbackEntry::Route(route_ref("openai/gpt-5.4")),
                super::FallbackEntry::Route(route_ref("anthropic/claude-sonnet-4-6")),
            ]),
            "anthropic@default/claude-sonnet-4-6",
            vec![
                "openai@default/gpt-5.4",
                "anthropic@default/claude-sonnet-4-6",
            ],
        ),
        (
            "derives_from_authenticated_providers",
            None,
            None,
            "openai@default/gpt-5.4",
            vec!["openai@default/gpt-5.4", "anthropic@default/claude-fable-5"],
        ),
        (
            "explicit_auto_expands_authenticated_candidates",
            Some(route_ref("anthropic/claude-sonnet-4-6")),
            Some(vec![super::FallbackEntry::Auto]),
            "anthropic@default/claude-sonnet-4-6",
            vec!["openai@default/gpt-5.4", "anthropic@default/claude-fable-5"],
        ),
        (
            "mixed_explicit_and_auto_expand_in_order",
            Some(route_ref("openai/gpt-5.4")),
            Some(vec![
                super::FallbackEntry::Route(route_ref("minimax/MiniMax-M3")),
                super::FallbackEntry::Auto,
            ]),
            "openai@default/gpt-5.4",
            vec![
                "minimax@default/MiniMax-M3",
                "openai@default/gpt-5.4",
                "anthropic@default/claude-fable-5",
            ],
        ),
    ] {
        let (default_model, fallback_models) = super::resolve_model_selection_from_explicit(
            explicit_default,
            explicit_fallbacks,
            &providers,
            &HashMap::new(),
        )
        .unwrap();
        assert_eq!(default_model.as_string(), expected_default, "case={case}");
        assert_eq!(
            fallback_models
                .into_iter()
                .map(|model| model.as_string())
                .collect::<Vec<_>>(),
            expected_fallbacks,
            "case={case}"
        );
    }

    let unauthenticated =
        provider_registry_for_tests(None, None, tempdir().unwrap().path().join("codex-home"));
    let err =
        super::resolve_model_selection_from_explicit(None, None, &unauthenticated, &HashMap::new())
            .unwrap_err();
    assert!(err.to_string().contains("no default model configured"));
    assert!(err.to_string().contains("configure provider credentials"));
}

#[test]
fn model_selection_keeps_xiaomi_candidates_after_native_retirement() {
    for (provider, key, endpoint) in [
        ("xiaomi", "XIAOMI_API_KEY", "default"),
        (
            "xiaomi-token-plan",
            "XIAOMI_TOKEN_PLAN_API_KEY",
            "token-plan",
        ),
    ] {
        let mut providers = super::built_in_provider_registry_with_settings(&HashMap::from([(
            key.to_string(),
            "test-key".to_string(),
        )]))
        .unwrap();
        providers.retain(|id, _| id.as_str() == provider);
        let (default_model, fallbacks) =
            super::resolve_model_selection_from_explicit(None, None, &providers, &HashMap::new())
                .unwrap();
        let expected = route_ref(&format!("xiaomi@{endpoint}/mimo-v2.6-pro"));
        assert_eq!(default_model, expected);
        assert_eq!(fallbacks, vec![expected]);
    }
}

#[test]
fn model_selection_derives_custom_provider_from_catalog_override() {
    let mut providers = ProviderRegistry::new();
    let id = ProviderId::parse("custom-openai").unwrap();
    providers.insert(
        id.clone(),
        ProviderRuntimeConfig {
            timeouts: Default::default(),
            headers: Default::default(),
            id: id.clone(),
            route_provider: id.clone(),
            route_endpoint: ProviderEndpointId::default_endpoint(),
            transport: ProviderTransportKind::OpenAiChatCompletions,
            base_url: "https://custom.example/v1".into(),
            auth: ProviderAuthConfig {
                source: CredentialSource::Env,
                kind: CredentialKind::ApiKey,
                env: Some("CUSTOM_API_KEY".into()),
                profile: None,
                external: None,
                client_id: None,
            },
            credential: Some("custom-key".into()),
            credential_store_path: None,
            codex_home: None,
            originator: None,
            reasoning_effort: None,
            context_management: Default::default(),
            builtin_web_search: None,
        },
    );
    let mut overrides = HashMap::new();
    overrides.insert(
        ModelRef::parse("custom-openai/model-b").unwrap(),
        ModelRuntimeOverride::default(),
    );
    overrides.insert(
        ModelRef::parse("custom-openai/model-a").unwrap(),
        ModelRuntimeOverride::default(),
    );

    let (default_model, fallback_models) =
        super::resolve_model_selection_from_explicit(None, None, &providers, &overrides).unwrap();

    assert_eq!(default_model.as_string(), "custom-openai@default/model-a");
    assert_eq!(
        fallback_models
            .into_iter()
            .map(|model| model.as_string())
            .collect::<Vec<_>>(),
        vec!["custom-openai@default/model-a"]
    );
}

#[test]
fn url_parser_rejects_invalid_or_non_http_urls() {
    let err = parse_url_value("providers.openai.base_url", "").unwrap_err();
    assert!(err.to_string().contains("non-empty URL"));

    let err = parse_url_value("providers.openai.base_url", "notaurl").unwrap_err();
    assert!(err.to_string().contains("valid absolute URL"));

    let err = parse_url_value("providers.openai.base_url", "ftp://example.com").unwrap_err();
    assert!(err.to_string().contains("http or https URL"));

    parse_url_value("providers.openai.base_url", "https://api.openai.com/v1").unwrap();
}

#[test]
fn model_and_provider_ref_parsing_enforces_prefix_and_allows_custom_ids() {
    let err = ModelRef::parse("gpt-5.4").unwrap_err();
    assert!(err.to_string().contains("expected provider/model"));

    let parsed = ModelRef::parse("openai-codex/gpt-5.4").unwrap();
    assert_eq!(parsed.provider, ProviderId::openai_codex());
    assert_eq!(parsed.model, "gpt-5.4");
    assert_eq!(parsed.as_string(), "openai-codex/gpt-5.4");

    assert_eq!(ProviderId::parse("vertex").unwrap().as_str(), "vertex");
}

#[test]
fn schema_contains_expected_keys() {
    let keys = config_schema()
        .into_iter()
        .map(|entry| entry.key)
        .collect::<Vec<_>>();
    assert!(keys.contains(&"model.default"));
    assert!(keys.contains(&"auth.mode"));
    assert!(keys.contains(&"auth.oidc.issuer_url"));
    assert!(keys.contains(&"auth.session.absolute_ttl_seconds"));
    assert!(keys.contains(&"models.catalog"));
    assert!(keys.contains(&"model.unknown_fallback"));
    assert!(keys.contains(&"api.projection.max_leaders"));
    assert!(keys.contains(&"api.projection.cache_ttl_ms"));
    assert!(keys.contains(&"api.prompt.attachment_max_bytes"));
    assert!(keys.contains(&"providers.<id>.endpoints.<endpoint_id>.transport"));
    assert!(keys.contains(&"providers.<id>.endpoints.<endpoint_id>.base_url"));
    assert!(keys.contains(&"providers.<id>.plans.<plan_id>.endpoint"));
    assert!(!keys.contains(&"providers.openai-codex.auth_source"));
    assert!(keys.contains(&"runtime.max_output_tokens"));
    assert!(keys.contains(&"runtime.default_tool_output_tokens"));
    assert!(keys.contains(&"runtime.max_tool_output_tokens"));
    assert!(keys.contains(&"runtime.command_task_output_retention_bytes"));
    assert!(keys.contains(&"runtime.command_task_output_quota_bytes"));
    assert!(keys.contains(&"runtime.command_task_min_free_disk_bytes"));
    assert!(keys.contains(&"runtime.command_task_min_free_disk_percent"));
    assert!(keys.contains(&"runtime.daemon_disk_monitor_enabled"));
    assert!(keys.contains(&"runtime.daemon_disk_monitor_interval_secs"));
    assert!(keys.contains(&"runtime.daemon_disk_warn_free_bytes"));
    assert!(keys.contains(&"runtime.daemon_disk_warn_free_percent"));
    assert!(keys.contains(&"runtime.inbox_max_payload_bytes"));
    assert!(keys.contains(&"runtime.disable_provider_fallback"));
    assert!(!keys.contains(&"runtime.scheduler"));
    assert!(keys.contains(&"tui.alternate_screen"));
    assert!(keys.contains(&"web.fetch.enabled"));
    assert!(keys.contains(&"web.fetch.allowed_hosts"));
    assert!(keys.contains(&"web.fetch.max_response_bytes"));
    assert!(keys.contains(&"web.fetch.timeout_seconds"));
    assert!(keys.contains(&"web.fetch.max_redirects"));
    assert!(keys.contains(&"web.search.provider"));
    assert!(keys.contains(&"web.providers.<name>.capabilities"));
}

#[test]
fn inbox_max_payload_bytes_can_be_managed_as_a_persisted_config_key() {
    let key = "runtime.inbox_max_payload_bytes";
    let entry = config_schema()
        .into_iter()
        .find(|entry| entry.key == key)
        .unwrap();
    assert_eq!(entry.kind, "positive_integer");
    assert_eq!(entry.default, json!(524288));

    let mut config = HolonConfigFile::default();
    assert_eq!(get_config_key(&config, key).unwrap(), Value::Null);

    let max = (usize::MAX as u64).min(i64::MAX as u64);
    for bytes in [1, max, 307200] {
        set_config_key(&mut config, key, &bytes.to_string()).unwrap();
        assert_eq!(get_config_key(&config, key).unwrap(), json!(bytes));
    }
    for raw in [
        "0",
        "-1",
        "1.0",
        "1.5",
        "true",
        "null",
        "\"307200\"",
        &format!("{}", max + 1),
        "18446744073709551616",
    ] {
        let error = set_config_key(&mut config, key, raw).unwrap_err();
        assert!(error.to_string().contains(key), "{raw}: {error}");
        assert_eq!(get_config_key(&config, key).unwrap(), json!(307200));
    }

    let persisted = serde_json::to_value(&config).unwrap();
    assert_eq!(
        persisted["runtime"]["inbox_max_payload_bytes"],
        json!(307200)
    );
    let mut reloaded = serde_json::from_value(persisted).unwrap();
    unset_config_key(&mut reloaded, key).unwrap();
    assert_eq!(get_config_key(&reloaded, key).unwrap(), Value::Null);
    assert!(serde_json::to_value(reloaded).unwrap()["runtime"]
        .get("inbox_max_payload_bytes")
        .is_none());
}

#[test]
fn api_projection_config_defaults_round_trip_and_validate() {
    let projection = crate::ApiProjectionConfigFile::default();
    assert_eq!(
        projection.max_leaders(),
        crate::DEFAULT_API_PROJECTION_MAX_LEADERS as usize
    );
    assert_eq!(
        projection.cache_ttl_ms(),
        crate::DEFAULT_API_PROJECTION_CACHE_TTL_MS
    );

    let mut config = HolonConfigFile::default();
    set_config_key(&mut config, "api.projection.max_leaders", "32").unwrap();
    set_config_key(&mut config, "api.projection.cache_ttl_ms", "1000").unwrap();

    assert_eq!(
        get_config_key(&config, "api.projection.max_leaders").unwrap(),
        json!(32)
    );
    assert_eq!(
        get_config_key(&config, "api.projection.cache_ttl_ms").unwrap(),
        json!(1000)
    );

    unset_config_key(&mut config, "api.projection.max_leaders").unwrap();
    unset_config_key(&mut config, "api.projection.cache_ttl_ms").unwrap();
    assert_eq!(
        get_config_key(&config, "api.projection.max_leaders").unwrap(),
        Value::Null
    );
    assert_eq!(
        get_config_key(&config, "api.projection.cache_ttl_ms").unwrap(),
        Value::Null
    );

    let mut invalid = HolonConfigFile::default();
    assert!(set_config_key(&mut invalid, "api.projection.max_leaders", "0").is_err());
    assert!(set_config_key(&mut invalid, "api.projection.cache_ttl_ms", "0").is_err());
}

#[test]
fn api_prompt_config_defaults_and_round_trips() {
    let mut config = HolonConfigFile::default();
    assert_eq!(config.api.prompt.attachment_max_bytes(), 64 * 1024 * 1024);
    assert_eq!(config.api.prompt.body_max_bytes(), 128 * 1024 * 1024);
    assert_eq!(
        config_schema()
            .into_iter()
            .find(|entry| entry.key == "api.prompt.attachment_max_bytes")
            .unwrap()
            .default,
        json!(64 * 1024 * 1024)
    );
    assert!(config.api.is_empty());

    set_config_key(&mut config, "api.prompt.attachment_max_bytes", "134217728").unwrap();
    assert_eq!(
        get_config_key(&config, "api.prompt.attachment_max_bytes").unwrap(),
        json!(128 * 1024 * 1024)
    );
    assert_eq!(config.api.prompt.body_max_bytes(), 256 * 1024 * 1024);
    assert!(!config.api.is_empty());
    let restored: HolonConfigFile =
        serde_json::from_value(serde_json::to_value(&config).unwrap()).unwrap();
    assert_eq!(restored.api.prompt, config.api.prompt);

    set_config_key(&mut config, "api.prompt.attachment_max_bytes", "3").unwrap();
    assert_eq!(config.api.prompt.body_max_bytes(), 32 * 1024 * 1024);
    unset_config_key(&mut config, "api.prompt.attachment_max_bytes").unwrap();
    assert_eq!(
        get_config_key(&config, "api.prompt.attachment_max_bytes").unwrap(),
        Value::Null
    );
    assert_eq!(config.api.prompt.attachment_max_bytes(), 64 * 1024 * 1024);
    assert!(config.api.is_empty());
}

#[test]
fn local_apps_config_defaults_are_backward_compatible() {
    for config in [
        HolonConfigFile::default(),
        serde_json::from_str::<HolonConfigFile>("{}").unwrap(),
        toml::from_str::<HolonConfigFile>("").unwrap(),
    ] {
        assert!(config.local_apps.is_empty());
        assert_eq!(config.local_apps.max_asset_bytes(), 64 * 1024 * 1024);
        assert!(config.local_apps.csp_header_value().unwrap().is_none());
        assert_eq!(
            get_config_key(&config, "local_apps.max_asset_bytes").unwrap(),
            Value::Null
        );
        assert_eq!(
            get_config_key(&config, "local_apps.csp").unwrap(),
            Value::Null
        );
        assert!(serde_json::to_value(&config)
            .unwrap()
            .get("local_apps")
            .is_none());
        assert!(!toml::to_string(&config).unwrap().contains("[local_apps]"));
    }
    let schema = config_schema();
    assert_eq!(
        schema
            .iter()
            .find(|entry| entry.key == "local_apps.max_asset_bytes")
            .unwrap()
            .default,
        json!(64 * 1024 * 1024)
    );
    assert_eq!(
        schema
            .iter()
            .find(|entry| entry.key == "local_apps.csp")
            .unwrap()
            .default,
        Value::Null
    );
}

#[test]
fn local_apps_config_accepts_positive_u64_limits_without_truncation() {
    let mut config = HolonConfigFile::default();
    for value in [1, u64::MAX] {
        set_config_key(
            &mut config,
            "local_apps.max_asset_bytes",
            &value.to_string(),
        )
        .unwrap();
        let restored: HolonConfigFile =
            serde_json::from_value(serde_json::to_value(&config).unwrap()).unwrap();
        crate::validate_local_apps_config(&restored.local_apps).unwrap();
        assert_eq!(restored.local_apps.max_asset_bytes(), value);
        assert_eq!(
            get_config_key(&restored, "local_apps.max_asset_bytes").unwrap(),
            json!(value)
        );
    }
    for value in ["0", "-1", "1.5", "64m", "18446744073709551616"] {
        assert!(set_config_key(&mut config, "local_apps.max_asset_bytes", value).is_err());
        assert_eq!(config.local_apps.max_asset_bytes(), u64::MAX);
    }
}

#[test]
fn local_apps_config_rejects_invalid_headers_without_replacing_policy() {
    let mut config = HolonConfigFile::default();
    let policy = "default-src 'self'";
    set_config_key(&mut config, "local_apps.csp", policy).unwrap();
    for invalid in [
        "default-src 'self'\nscript-src *",
        "default-src 'self'\r\nX-Injected: true",
        "default-src \0",
        "default-src \u{7f}",
    ] {
        let error = set_config_key(&mut config, "local_apps.csp", invalid).unwrap_err();
        assert!(error.to_string().contains("local_apps.csp"));
        assert_eq!(config.local_apps.csp.as_deref(), Some(policy));
        let mut invalid_config = config.local_apps.clone();
        invalid_config.csp = Some(invalid.to_string());
        assert!(invalid_config.csp_header_value().is_err());
    }
    set_config_key(&mut config, "local_apps.csp", "").unwrap();
    assert_eq!(
        config
            .local_apps
            .csp_header_value()
            .unwrap()
            .unwrap()
            .to_str()
            .unwrap(),
        ""
    );
}

#[test]
fn persisted_config_save_and_load_round_trip_and_read_legacy_entries() {
    let dir = tempfile::tempdir().unwrap();
    let roundtrip_path = dir.path().join("roundtrip.json");
    let mut config = HolonConfigFile::default();
    set_config_key(&mut config, "model.default", "openai/gpt-5.4").unwrap();
    save_persisted_config_at(&roundtrip_path, &config).unwrap();
    let loaded = load_persisted_config_at(&roundtrip_path).unwrap();
    assert_eq!(
        get_config_key(&loaded, "model.default").unwrap(),
        json!("openai@default/gpt-5.4")
    );

    let legacy_path = dir.path().join("config.json");
    let legacy_payload = serde_json::json!({
        "model": {
            "default": "anthropic/claude-sonnet-4-6"
        },
        "runtime": {
            "max_output_tokens": 4096
        },
        "providers": {
            "openai": {
                "transport": "openai_responses",
                "base_url": "https://example.openai.com/v1",
                "auth": {
                    "source": "env",
                    "kind": "api_key",
                    "env": "OPENAI_API_KEY"
                }
            }
        },
        "tui": {
            "alternate_screen": "never"
        }
    });
    std::fs::write(
        &legacy_path,
        serde_json::to_vec_pretty(&legacy_payload).unwrap(),
    )
    .unwrap();

    let config = load_persisted_config_at(&legacy_path).unwrap();
    assert_eq!(
        config.model.default,
        Some("anthropic/claude-sonnet-4-6".to_string())
    );
    assert_eq!(config.runtime.max_output_tokens, Some(4_096));
    assert_eq!(
        config.tui.alternate_screen,
        Some(crate::AltScreenMode::Never)
    );
    assert_eq!(
        config
            .providers
            .get(&ProviderId::openai())
            .unwrap()
            .base_url,
        "https://example.openai.com/v1"
    );
}

#[test]
fn provider_endpoint_config_keys_round_trip_default_endpoint() {
    let mut config = HolonConfigFile::default();

    set_config_key(
        &mut config,
        "providers.openai.endpoints.default.transport",
        "openai_chat_completions",
    )
    .unwrap();
    set_config_key(
        &mut config,
        "providers.openai.endpoints.default.base_url",
        "https://example.openai.test/v1",
    )
    .unwrap();
    set_config_key(
        &mut config,
        "providers.openai.endpoints.default.auth.env",
        "CUSTOM_OPENAI_API_KEY",
    )
    .unwrap();
    set_config_key(
        &mut config,
        "providers.openai.plans.coding.endpoint",
        "default",
    )
    .unwrap();

    assert_eq!(
        get_config_key(&config, "providers.openai.endpoints.default.transport").unwrap(),
        json!("openai_chat_completions")
    );
    assert_eq!(
        get_config_key(&config, "providers.openai.transport").unwrap(),
        json!("openai_responses")
    );
    assert_eq!(
        get_config_key(&config, "providers.openai.endpoints.default.base_url").unwrap(),
        json!("https://example.openai.test/v1")
    );
    assert_eq!(
        get_config_key(&config, "providers.openai.endpoints.default.auth.env").unwrap(),
        json!("CUSTOM_OPENAI_API_KEY")
    );
    assert_eq!(
        get_config_key(&config, "providers.openai.plans.coding.endpoint").unwrap(),
        json!("default")
    );

    unset_config_key(&mut config, "providers.openai.endpoints.default.auth.env").unwrap();
    assert_eq!(
        get_config_key(&config, "providers.openai.endpoints.default.auth.env").unwrap(),
        json!(null)
    );
}

#[test]
fn resolve_disable_provider_fallback_rejects_invalid_env_override() {
    let err = super::resolve_disable_provider_fallback_override(
        Some("maybe"),
        &HolonConfigFile::default(),
    )
    .unwrap_err();
    assert!(err
        .to_string()
        .contains("HOLON_DISABLE_PROVIDER_FALLBACK expects a boolean"));
}

#[test]
fn visual_model_defaults_support_auto_and_explicit_model_refs() {
    let mut config = HolonConfigFile::default();

    assert_eq!(
        get_config_key(&config, "vision.default").unwrap(),
        Value::Null
    );
    assert_eq!(
        get_config_key(&config, "image_generation.default").unwrap(),
        Value::Null
    );

    set_config_key(&mut config, "vision.default", "auto").unwrap();
    assert!(config.vision.default.is_none());
    assert!(config.vision.is_empty());

    set_config_key(&mut config, "image_generation.default", "auto").unwrap();
    assert!(config.image_generation.default.is_none());
    assert!(config.image_generation.is_empty());

    set_config_key(
        &mut config,
        "image_generation.default",
        "openai-codex/gpt-5.5",
    )
    .unwrap();
    assert_eq!(
        config.image_generation.default.as_deref(),
        Some("openai-codex@default/gpt-5.5")
    );
    assert_eq!(
        get_config_key(&config, "image_generation.default").unwrap(),
        json!("openai-codex@default/gpt-5.5")
    );

    unset_config_key(&mut config, "image_generation.default").unwrap();
    assert_eq!(
        get_config_key(&config, "image_generation.default").unwrap(),
        Value::Null
    );
}

#[test]
fn reclamation_config_defaults_roundtrip_and_require_positive_grace() {
    let schema = config_schema();
    assert_eq!(
        schema
            .iter()
            .find(|entry| entry.key == "runtime.reclamation.reminders_enabled")
            .expect("reminders_enabled schema entry")
            .default,
        serde_json::json!(true)
    );
    assert_eq!(
        schema
            .iter()
            .find(|entry| entry.key == "runtime.reclamation.idle_retirement_enabled")
            .expect("idle_retirement_enabled schema entry")
            .default,
        serde_json::json!(false)
    );

    let mut config = HolonConfigFile::default();
    for (key, value, expected) in [
        (
            "runtime.reclamation.idle_retirement_enabled",
            "true",
            serde_json::json!(true),
        ),
        (
            "runtime.reclamation.reminders_enabled",
            "true",
            serde_json::json!(true),
        ),
        (
            "runtime.reclamation.idle_grace_seconds",
            "60",
            serde_json::json!(60),
        ),
    ] {
        set_config_key(&mut config, key, value).unwrap();
        assert_eq!(get_config_key(&config, key).unwrap(), expected);
        unset_config_key(&mut config, key).unwrap();
        assert_eq!(
            get_config_key(&config, key).unwrap(),
            serde_json::Value::Null
        );
    }
    assert!(set_config_key(&mut config, "runtime.reclamation.idle_grace_seconds", "0").is_err());
}

#[test]
fn state_memory_limits_have_explicit_defaults_and_positive_config_keys() {
    let mut config = HolonConfigFile::default();
    let defaults = super::StateMemoryLimits::default();
    assert_eq!(config.runtime.state_memory.resolve().unwrap(), defaults);
    assert!(config.runtime.is_empty());
    for (key, expected) in [
        ("runtime.state_memory.history_per_agent_bytes", 33554432u64),
        ("runtime.state_memory.history_host_bytes", 536870912u64),
        ("runtime.state_memory.pending_per_agent_count", 1024u64),
        ("runtime.state_memory.pending_per_agent_bytes", 33554432u64),
        ("runtime.state_memory.pending_host_bytes", 268435456u64),
        ("runtime.state_memory.record_limit", 65536u64),
    ] {
        let entry = config_schema()
            .into_iter()
            .find(|entry| entry.key == key)
            .unwrap();
        assert_eq!(entry.default, serde_json::json!(expected));
        set_config_key(&mut config, key, "17").unwrap();
        assert_eq!(get_config_key(&config, key).unwrap(), serde_json::json!(17));
        assert!(!config.runtime.is_empty());
        let roundtrip: HolonConfigFile =
            serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(
            get_config_key(&roundtrip, key).unwrap(),
            serde_json::json!(17)
        );
        assert!(set_config_key(&mut config, key, "0").is_err());
        assert!(set_config_key(&mut config, key, "-1").is_err());
        unset_config_key(&mut config, key).unwrap();
        assert_eq!(
            get_config_key(&config, key).unwrap(),
            serde_json::Value::Null
        );
        let field = key.rsplit('.').next().unwrap();
        let raw = serde_json::json!({"runtime":{"state_memory":{(field):0}}});
        assert!(serde_json::from_value::<HolonConfigFile>(raw).is_err());
    }
    assert!(config.runtime.is_empty());
    config.runtime.state_memory.pending_host_bytes = Some(0);
    assert!(config.runtime.state_memory.resolve().is_err());
}

#[test]
fn provider_endpoint_whole_entry_unset_removes_full_subtree() {
    let mut config: HolonConfigFile = toml::from_str("").unwrap();
    for (key, value) in [
        ("providers.openai.transport", "anthropic_messages"),
        ("providers.openai.base_url", "https://openai.invalid"),
        (
            "providers.openai.endpoints.magpie.transport",
            "anthropic_messages",
        ),
        (
            "providers.openai.endpoints.magpie.base_url",
            "http://127.0.0.1:3425",
        ),
        ("providers.openai.endpoints.magpie.auth.source", "none"),
    ] {
        set_config_key(&mut config, key, value).unwrap();
    }
    let provider_id = ProviderId::parse("openai").unwrap();
    let endpoint_id = ProviderEndpointId::parse("magpie").unwrap();
    assert!(config.providers[&provider_id]
        .endpoints
        .contains_key(&endpoint_id));

    unset_config_key(&mut config, "providers.openai.endpoints.magpie").unwrap();
    assert!(!config.providers[&provider_id]
        .endpoints
        .contains_key(&endpoint_id));

    // Leaf-level unset keeps its existing field-clearing semantics.
    set_config_key(
        &mut config,
        "providers.openai.endpoints.preview.base_url",
        "https://preview.invalid",
    )
    .unwrap();
    unset_config_key(&mut config, "providers.openai.endpoints.preview.base_url").unwrap();
    let preview = config.providers[&provider_id]
        .endpoints
        .get(&ProviderEndpointId::parse("preview").unwrap())
        .unwrap();
    assert!(preview.base_url.is_none());
}

#[test]
fn load_normalization_drops_empty_endpoint_entries_only() {
    let mut config: HolonConfigFile = toml::from_str("").unwrap();
    let mut endpoints = BTreeMap::new();
    endpoints.insert(
        ProviderEndpointId::parse("stub").unwrap(),
        ProviderEndpointConfigFile {
            timeouts: Default::default(),
            discovery: None,
            transport: None,
            base_url: None,
            auth: Some(ProviderAuthConfig::default()),
            headers: ProviderHeaders::default(),
        },
    );
    endpoints.insert(
        ProviderEndpointId::parse("real").unwrap(),
        ProviderEndpointConfigFile {
            discovery: None,
            base_url: Some("http://127.0.0.1:3425".into()),
            ..Default::default()
        },
    );
    config.providers.insert(
        ProviderId::parse("acme").unwrap(),
        ProviderConfigFile {
            discovery: None,
            endpoints,
            ..Default::default()
        },
    );

    normalize_loaded_config(&mut config);
    let endpoints = &config.providers[&ProviderId::parse("acme").unwrap()].endpoints;
    assert!(!endpoints.contains_key(&ProviderEndpointId::parse("stub").unwrap()));
    assert!(endpoints.contains_key(&ProviderEndpointId::parse("real").unwrap()));
}

#[test]
fn provider_discovery_config_scoping_legacy_default_and_decoder_vocabulary() {
    let config: HolonConfigFile = toml::from_str(
        r#"
[providers.gateway]
transport = "openai_chat_completions"
base_url = "https://gateway.example/v1"

[providers.gateway.auth]
source = "none"
kind = "none"

[providers.gateway.discovery]
kind = "openai_models"
path = "/models"
decoder = "magpie"

[providers.gateway.endpoints.anthropic]
transport = "anthropic_messages"
base_url = "https://gateway.example"

[providers.gateway.endpoints.anthropic.auth]
source = "none"
kind = "none"

[providers.gateway.endpoints.anthropic.discovery]
kind = "openai_models"
path = "/v1/models"

[providers.local]
transport = "openai_chat_completions"
base_url = "http://127.0.0.1:8000/v1"

[providers.local.auth]
source = "none"
kind = "none"
"#,
    )
    .unwrap();
    let gateway_id = ProviderId::parse("gateway").unwrap();
    let gateway = &config.providers[&gateway_id];
    validate_provider_config(&gateway_id, gateway).unwrap();

    // Endpoint entries win over the provider-level default; endpoints without
    // their own block inherit the provider default.
    let default = provider_discovery_for(gateway, &ProviderEndpointId::default_endpoint()).unwrap();
    assert_eq!(default.kind, ProviderDiscoveryKind::OpenAiModels);
    assert_eq!(default.path.as_deref(), Some("/models"));
    assert_eq!(default.decoder, Some(ModelDiscoveryDecoder::Magpie));
    let anthropic =
        provider_discovery_for(gateway, &ProviderEndpointId::parse("anthropic").unwrap()).unwrap();
    assert_eq!(anthropic.path.as_deref(), Some("/v1/models"));
    assert_eq!(anthropic.decoder, Some(ModelDiscoveryDecoder::Magpie));
    let inherited =
        provider_discovery_for(gateway, &ProviderEndpointId::parse("openai").unwrap()).unwrap();
    assert_eq!(inherited.path.as_deref(), Some("/models"));

    // An absent discovery block keeps the transport default behavior.
    let local_id = ProviderId::parse("local").unwrap();
    let local = &config.providers[&local_id];
    validate_provider_config(&local_id, local).unwrap();
    assert!(provider_discovery_for(local, &ProviderEndpointId::default_endpoint()).is_none());

    // The config vocabulary mirrors CONFIG_ALLOWED and never yields Ollama.
    assert!(
        !ModelDiscoveryDecoder::CONFIG_ALLOWED.contains(&ModelDiscoveryDecoder::Ollama),
        "ollama must not be a configurable decoder"
    );
    for decoder in ModelDiscoveryDecoder::CONFIG_ALLOWED {
        assert_eq!(
            ModelDiscoveryDecoder::parse(decoder.as_str()).unwrap(),
            decoder
        );
    }
    assert!(ModelDiscoveryDecoder::parse("ollama").is_err());
    assert!(ModelDiscoveryDecoder::parse("does_not_exist").is_err());
}

#[test]
fn provider_discovery_config_rejects_invalid_kind_path_and_decoder() {
    for (case, raw_toml) in [
        (
            "unknown_kind",
            r#"
[providers.gateway.discovery]
kind = "jsonpath"
path = "/models"
"#,
        ),
        (
            "unknown_field",
            r#"
[providers.gateway.discovery]
kind = "openai_models"
path = "/models"
endpoint = "other"
"#,
        ),
        (
            "unknown_decoder",
            r#"
[providers.gateway.discovery]
kind = "openai_models"
path = "/v1/models"
decoder = "does_not_exist"
"#,
        ),
        (
            "ollama_decoder_not_configurable",
            r#"
[providers.gateway.discovery]
kind = "openai_models"
path = "/v1/models"
decoder = "ollama"
"#,
        ),
    ] {
        assert!(
            toml::from_str::<HolonConfigFile>(raw_toml).is_err(),
            "case={case}"
        );
    }

    // Absolute and escaping paths parse, then fail validation.
    for path in [
        "https://evil.example/models",
        "//evil.example/models",
        "/v1/../models",
        "/models?format=text",
    ] {
        let config: HolonConfigFile = toml::from_str(&format!(
            r#"
[providers.gateway]
transport = "openai_chat_completions"
base_url = "https://gateway.example/v1"

[providers.gateway.auth]
source = "none"
kind = "none"

[providers.gateway.discovery]
kind = "openai_models"
path = "{path}"
"#
        ))
        .unwrap();
        let provider_id = ProviderId::parse("gateway").unwrap();
        let error = validate_provider_config(&provider_id, &config.providers[&provider_id])
            .expect_err("unsafe discovery path must be rejected");
        assert!(
            error
                .to_string()
                .contains("providers.gateway.discovery.path"),
            "{error}"
        );
    }

    // `disabled` must not carry a path or decoder, while `openai_models` requires a path.
    for (case, discovery_fields, expected_substr) in [
        (
            "disabled_with_path",
            "kind = \"disabled\"\npath = \"/models\"",
            None,
        ),
        (
            "openai_models_empty_path",
            "kind = \"openai_models\"\npath = \"\"",
            None,
        ),
        (
            "disabled_with_decoder",
            "kind = \"disabled\"\ndecoder = \"magpie\"",
            Some("decoder"),
        ),
    ] {
        let config: HolonConfigFile = toml::from_str(&format!(
            r#"
[providers.gateway]
transport = "openai_chat_completions"
base_url = "https://gateway.example/v1"

[providers.gateway.auth]
source = "none"
kind = "none"

[providers.gateway.discovery]
{discovery_fields}
"#
        ))
        .unwrap();
        let provider_id = ProviderId::parse("gateway").unwrap();
        let err = validate_provider_config(&provider_id, &config.providers[&provider_id])
            .expect_err(&format!("case={case}: expected validation error"))
            .to_string();
        if let Some(substr) = expected_substr {
            assert!(err.contains(substr), "case={case}: {err}");
        }
    }
}

#[test]
fn provider_discovery_config_keys_round_trip_and_clear_on_disable() {
    let mut config: HolonConfigFile = toml::from_str(
        r#"
[providers.gateway]
transport = "openai_chat_completions"
base_url = "https://gateway.example/v1"

[providers.gateway.auth]
source = "none"
kind = "none"
"#,
    )
    .unwrap();
    // Setting decoder before kind is an error: it needs a discovery block.
    assert!(set_config_key(&mut config, "providers.gateway.discovery.decoder", "magpie").is_err());

    set_config_key(
        &mut config,
        "providers.gateway.discovery.kind",
        "openai_models",
    )
    .unwrap();
    set_config_key(
        &mut config,
        "providers.gateway.discovery.path",
        "/v1/models",
    )
    .unwrap();
    set_config_key(&mut config, "providers.gateway.discovery.decoder", "magpie").unwrap();
    set_config_key(
        &mut config,
        "providers.gateway.endpoints.anthropic.discovery.kind",
        "openai_models",
    )
    .unwrap();
    set_config_key(
        &mut config,
        "providers.gateway.endpoints.anthropic.discovery.path",
        "/v1/models",
    )
    .unwrap();
    set_config_key(
        &mut config,
        "providers.gateway.endpoints.anthropic.discovery.decoder",
        "hugging_face",
    )
    .unwrap();

    assert_eq!(
        get_config_key(&config, "providers.gateway.discovery.kind").unwrap(),
        json!("openai_models")
    );
    assert_eq!(
        get_config_key(&config, "providers.gateway.discovery.path").unwrap(),
        json!("/v1/models")
    );
    assert_eq!(
        get_config_key(&config, "providers.gateway.discovery.decoder").unwrap(),
        json!("magpie")
    );
    assert_eq!(
        get_config_key(
            &config,
            "providers.gateway.endpoints.anthropic.discovery.decoder"
        )
        .unwrap(),
        json!("hugging_face")
    );
    assert!(set_config_key(&mut config, "providers.gateway.discovery.decoder", "ollama").is_err());

    // Unsetting the decoder clears only that field; kind/path stay declared.
    unset_config_key(&mut config, "providers.gateway.discovery.decoder").unwrap();
    assert_eq!(
        get_config_key(&config, "providers.gateway.discovery.decoder").unwrap(),
        Value::Null
    );
    let gateway_id = ProviderId::parse("gateway").unwrap();
    let discovery = provider_discovery_for(
        &config.providers[&gateway_id],
        &ProviderEndpointId::default_endpoint(),
    )
    .unwrap();
    assert_eq!(discovery.kind, ProviderDiscoveryKind::OpenAiModels);
    assert_eq!(discovery.decoder, None);

    // Switching either discovery block to disabled clears both path and decoder.
    set_config_key(&mut config, "providers.gateway.discovery.decoder", "magpie").unwrap();
    set_config_key(&mut config, "providers.gateway.discovery.kind", "disabled").unwrap();
    let discovery = config.providers[&gateway_id].discovery.as_ref().unwrap();
    assert_eq!(discovery.path, None);
    assert_eq!(discovery.decoder, None);

    set_config_key(
        &mut config,
        "providers.gateway.endpoints.anthropic.discovery.kind",
        "disabled",
    )
    .unwrap();
    assert_eq!(
        get_config_key(
            &config,
            "providers.gateway.endpoints.anthropic.discovery.kind"
        )
        .unwrap(),
        json!("disabled")
    );
    let endpoint =
        &config.providers[&gateway_id].endpoints[&ProviderEndpointId::parse("anthropic").unwrap()];
    let discovery = endpoint.discovery.as_ref().unwrap();
    assert_eq!(discovery.path, None);
    assert_eq!(discovery.decoder, None);

    // Unsetting discovery.path removes the declared block rather than leaving it invalid.
    set_config_key(
        &mut config,
        "providers.gateway.discovery.kind",
        "openai_models",
    )
    .unwrap();
    set_config_key(
        &mut config,
        "providers.gateway.discovery.path",
        "/v1/models",
    )
    .unwrap();
    unset_config_key(&mut config, "providers.gateway.discovery.path").unwrap();
    assert_eq!(
        get_config_key(&config, "providers.gateway.discovery.path").unwrap(),
        Value::Null
    );
    assert!(config.providers[&gateway_id].discovery.is_none());
}

#[test]
fn runtime_retention_usage_ledger_keys_round_trip_defaults_and_bounds() {
    let mut config = HolonConfigFile::default();
    let defaults = resolve_runtime_db_retention_policy(&config).unwrap();
    assert!(!defaults.enabled);
    assert_eq!(defaults.usage_attempts_days, 400);
    assert_eq!(defaults.usage_attempts_min_rows, 20_000);
    assert_eq!(
        get_config_key(&config, "runtime.retention.usage_attempts_days").unwrap(),
        serde_json::Value::Null
    );

    set_config_key(&mut config, "runtime.retention.usage_attempts_days", "730").unwrap();
    set_config_key(
        &mut config,
        "runtime.retention.usage_attempts_min_rows",
        "5000",
    )
    .unwrap();
    assert_eq!(
        get_config_key(&config, "runtime.retention.usage_attempts_days").unwrap(),
        serde_json::json!(730)
    );
    let resolved = resolve_runtime_db_retention_policy(&config).unwrap();
    assert_eq!(resolved.usage_attempts_days, 730);
    assert_eq!(resolved.usage_attempts_min_rows, 5_000);

    assert!(set_config_key(&mut config, "runtime.retention.usage_attempts_days", "0").is_err());
    assert!(set_config_key(
        &mut config,
        "runtime.retention.usage_attempts_min_rows",
        "0"
    )
    .is_err());

    // 3650 is the shared age ceiling for retention windows.
    assert!(set_config_key(&mut config, "runtime.retention.usage_attempts_days", "3651").is_err());

    set_config_key(&mut config, "runtime.retention.usage_attempts_days", "3650").unwrap();
    assert_eq!(
        resolve_runtime_db_retention_policy(&config)
            .unwrap()
            .usage_attempts_days,
        3650
    );

    unset_config_key(&mut config, "runtime.retention.usage_attempts_days").unwrap();
    unset_config_key(&mut config, "runtime.retention.usage_attempts_min_rows").unwrap();
    assert_eq!(
        get_config_key(&config, "runtime.retention.usage_attempts_days").unwrap(),
        serde_json::Value::Null
    );
    assert_eq!(
        resolve_runtime_db_retention_policy(&config)
            .unwrap()
            .usage_attempts_days,
        400
    );
}

#[test]
fn acp_profile_switches_default_to_suppression_and_an_explicit_gate_setting() {
    let config = AcpConfigFile::default();
    assert!(config.is_empty());
    // Telemetry suppression has a profile-independent default; the bypass
    // switch has none because its default depends on `permission_mode`.
    assert!(config.disable_telemetry("antigravity"));
    assert_eq!(config.permission_bypass_override("antigravity"), None);

    let mut overrides = AcpHarnessProfileConfigFile::default();
    overrides.disable_telemetry = Some(false);
    overrides.dangerously_skip_permissions = Some(false);
    let mut config = AcpConfigFile::default();
    config.profiles.insert("antigravity".to_string(), overrides);
    assert!(!config.is_empty());
    // Explicit values opt back into upstream telemetry and the static gate.
    assert!(!config.disable_telemetry("antigravity"));
    assert_eq!(
        config.permission_bypass_override("antigravity"),
        Some(false)
    );
    // A profile with no override still follows the telemetry default and keeps
    // the bypass switch unset.
    assert!(config.disable_telemetry("other"));
    assert_eq!(config.permission_bypass_override("other"), None);
}

fn credential_profile_store(profile: &str, material: &str) -> CredentialStoreFile {
    let mut credential_store = CredentialStoreFile::default();
    credential_store.profiles.insert(
        profile.to_string(),
        super::CredentialProfileFile {
            kind: CredentialKind::ApiKey,
            material: material.to_string(),
            ..Default::default()
        },
    );
    credential_store
}

fn configure_main_provider_credential_profile(
    config: &mut HolonConfigFile,
    provider: &str,
    profile: &str,
) {
    set_config_key(
        &mut *config,
        &format!("providers.{provider}.auth.source"),
        "credential_profile",
    )
    .unwrap();
    set_config_key(
        &mut *config,
        &format!("providers.{provider}.auth.kind"),
        "api_key",
    )
    .unwrap();
    set_config_key(
        &mut *config,
        &format!("providers.{provider}.auth.profile"),
        profile,
    )
    .unwrap();
}

#[test]
fn sub_endpoint_credential_inheritance_and_plan_isolation() {
    for (case, main_provider, sub_provider, profile, secret) in [
        (
            "opencode_go_messages",
            "opencode-go",
            "opencode-go-messages",
            "opencode-go:default",
            "shared-key",
        ),
        (
            "tencent_tokenhub_responses",
            "tencent-tokenhub",
            "tencent-tokenhub-responses",
            "tokenhub:default",
            "shared-key",
        ),
        (
            "github_copilot_oauth_without_env",
            "github-copilot",
            "github-copilot-chat-completions",
            "copilot:default",
            "copilot-token",
        ),
    ] {
        let mut config = HolonConfigFile::default();
        configure_main_provider_credential_profile(&mut config, main_provider, profile);
        let credential_store = credential_profile_store(profile, secret);

        let registry =
            resolve_provider_registry(&config, &HashMap::new(), &credential_store).unwrap();
        let main = registry
            .get(&ProviderId::parse(main_provider).unwrap())
            .expect("main provider");
        assert_eq!(main.credential.as_deref(), Some(secret), "case={case}");

        let sub = registry
            .get(&ProviderId::parse(sub_provider).unwrap())
            .expect("protocol sub-endpoint");
        assert_eq!(
            sub.auth.source,
            CredentialSource::AuthProfile,
            "case={case}"
        );
        assert_eq!(sub.auth.profile.as_deref(), Some(profile), "case={case}");
        assert_eq!(sub.credential.as_deref(), Some(secret), "case={case}");
        assert!(provider_has_usable_auth(sub), "case={case}");
    }

    // Without a main credential, protocol sub-endpoints keep their unconfigured built-in default.
    let unconfigured = resolve_provider_registry(
        &HolonConfigFile::default(),
        &HashMap::new(),
        &CredentialStoreFile::default(),
    )
    .unwrap();
    let messages = unconfigured
        .get(&ProviderId::parse("opencode-go-messages").unwrap())
        .expect("protocol sub-endpoint");
    assert!(messages.credential.is_none());
    assert!(!provider_has_usable_auth(messages));
    assert_eq!(messages.auth.source, CredentialSource::Env);
    assert_eq!(messages.auth.env.as_deref(), Some("OPENCODE_GO_API_KEY"));

    // Plan sub-endpoints bill their own account and do not borrow the main provider credential.
    let mut plan_config = HolonConfigFile::default();
    configure_main_provider_credential_profile(&mut plan_config, "dashscope", "dashscope:default");
    let credential_store = credential_profile_store("dashscope:default", "main-account-key");
    let settings_env = HashMap::from([(
        "DASHSCOPE_TOKEN_PLAN_API_KEY".to_string(),
        "token-plan-key".to_string(),
    )]);
    let registry =
        resolve_provider_registry(&plan_config, &settings_env, &credential_store).unwrap();
    let token_plan = registry
        .get(&ProviderId::parse("dashscope-token-plan").unwrap())
        .expect("plan sub-endpoint");
    assert_eq!(token_plan.auth.source, CredentialSource::Env);
    assert_eq!(
        token_plan.auth.env.as_deref(),
        Some("DASHSCOPE_TOKEN_PLAN_API_KEY")
    );
    assert_eq!(token_plan.credential.as_deref(), Some("token-plan-key"));
}

#[test]
fn sub_endpoint_explicit_and_empty_auth_override_precedence() {
    let credential_store = credential_profile_store("opencode-go:default", "shared-key");
    let settings_env = HashMap::from([(
        "OPENCODE_GO_API_KEY".to_string(),
        "endpoint-key".to_string(),
    )]);

    for (case, auth_prefix) in [
        (
            "legacy_sub_provider_key",
            "providers.opencode-go-messages.auth",
        ),
        (
            "endpoint_level_auth_key",
            "providers.opencode-go.endpoints.messages.auth",
        ),
    ] {
        let mut config = HolonConfigFile::default();
        configure_main_provider_credential_profile(
            &mut config,
            "opencode-go",
            "opencode-go:default",
        );
        set_config_key(&mut config, &format!("{auth_prefix}.source"), "env").unwrap();
        set_config_key(&mut config, &format!("{auth_prefix}.kind"), "api_key").unwrap();
        set_config_key(
            &mut config,
            &format!("{auth_prefix}.env"),
            "OPENCODE_GO_API_KEY",
        )
        .unwrap();

        let registry =
            resolve_provider_registry(&config, &settings_env, &credential_store).unwrap();
        let messages = registry
            .get(&ProviderId::parse("opencode-go-messages").unwrap())
            .expect("protocol sub-endpoint");
        assert_eq!(messages.auth.source, CredentialSource::Env, "case={case}");
        assert_eq!(
            messages.auth.env.as_deref(),
            Some("OPENCODE_GO_API_KEY"),
            "case={case}"
        );
        assert_eq!(
            messages.credential.as_deref(),
            Some("endpoint-key"),
            "case={case}"
        );
    }

    // An explicitly written empty endpoint auth carries no credential, so it
    // neither clears the built-in default nor blocks the inherited credential.
    let mut empty_override = HolonConfigFile::default();
    configure_main_provider_credential_profile(
        &mut empty_override,
        "opencode-go",
        "opencode-go:default",
    );
    set_config_key(
        &mut empty_override,
        "providers.opencode-go.endpoints.messages.auth.source",
        "none",
    )
    .unwrap();
    let registry =
        resolve_provider_registry(&empty_override, &HashMap::new(), &credential_store).unwrap();
    let messages = registry
        .get(&ProviderId::parse("opencode-go-messages").unwrap())
        .expect("protocol sub-endpoint");
    assert_eq!(
        messages.credential.as_deref(),
        Some("shared-key"),
        "case=empty_endpoint_auth_keeps_inherited"
    );
}
