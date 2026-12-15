use super::*;
use crate::{
    CredentialProfileFile, CredentialStoreFile, WebCommandProviderConfigFile, WebProviderConfigFile,
};
use std::collections::BTreeMap;

fn credential_store_with(profile: &str, material: &str) -> CredentialStoreFile {
    let mut profiles = BTreeMap::new();
    profiles.insert(
        profile.to_string(),
        CredentialProfileFile {
            kind: crate::CredentialKind::ApiKey,
            material: material.to_string(),
            ..Default::default()
        },
    );
    CredentialStoreFile { profiles }
}

fn provider_file(kind: WebProviderKind) -> WebProviderConfigFile {
    WebProviderConfigFile {
        kind,
        base_url: None,
        engine_id: None,
        credential_profile: None,
        model_route: None,
        command: None,
        output: None,
        limits: Default::default(),
    }
}

const INVALID_PROVIDER_BASE_URLS: &[&str] = &[
    "not a url",
    "file:///etc/passwd",
    "https://user:secret@example.com",
    "https://example.com?secret=1",
    "https://example.com/#secret",
];

#[test]
fn materialize_resolves_api_key_only_from_matching_api_key_profile() {
    let mut session_store = CredentialStoreFile::default();
    session_store.profiles.insert(
        "session_token".to_string(),
        crate::CredentialProfileFile {
            kind: crate::CredentialKind::SessionToken,
            material: "some-session-hash".to_string(),
            ..Default::default()
        },
    );

    for (case, kind, profile, store, expected_key) in [
        (
            "matching_api_key_profile",
            WebProviderKind::Brave,
            Some("brave_key"),
            credential_store_with("brave_key", "test-api-key-123"),
            "test-api-key-123",
        ),
        (
            "no_credential_profile",
            WebProviderKind::Tavily,
            None,
            CredentialStoreFile::default(),
            "",
        ),
        (
            "missing_credential_profile",
            WebProviderKind::Brave,
            Some("missing_profile"),
            credential_store_with("other", "irrelevant"),
            "",
        ),
        (
            "non_api_key_credential_kind",
            WebProviderKind::Brave,
            Some("session_token"),
            session_store,
            "",
        ),
    ] {
        let mut provider = provider_file(kind);
        provider.credential_profile = profile.map(str::to_string);
        let file = crate::WebConfigFile {
            providers: BTreeMap::from([("target".to_string(), provider)]),
            ..Default::default()
        };
        let config = materialize_web_config(&file, &store).unwrap();
        let resolved = config.providers.get("target").unwrap();
        assert_eq!(resolved.kind, kind, "case={case}");
        assert_eq!(resolved.api_key, expected_key, "case={case}");
    }
}

#[test]
fn web_search_normalizes_primary_provider_id() {
    let file = crate::WebSearchConfigFile {
        provider: Some("  openai-native  ".to_string()),
        ..Default::default()
    };
    let search = WebSearchConfig::from_file(&file).unwrap();
    assert_eq!(search.provider, "openai-native");

    let mut config = WebConfig::default();
    config.search.provider = " openai-native ".to_string();
    config.providers.insert(
        "openai-native".to_string(),
        WebProviderConfig {
            kind: WebProviderKind::OpenAiNative,
            base_url: None,
            engine_id: None,
            api_key: String::new(),
            model_route: None,
            command: None,
            output: None,
            limits: WebProviderLimitsConfig::default(),
        },
    );
    assert_eq!(
        config.native_search_provider(),
        Some(("openai-native".to_string(), WebProviderKind::OpenAiNative))
    );
}

#[test]
fn materialize_and_try_from_reject_invalid_provider_field_combinations() {
    let cmd_missing_mapping = {
        let mut provider = provider_file(WebProviderKind::Command);
        provider.command = Some(WebCommandProviderConfigFile {
            argv: vec!["search".to_string()],
        });
        provider
    };
    let brave_with_command = {
        let mut provider = provider_file(WebProviderKind::Brave);
        provider.command = Some(WebCommandProviderConfigFile {
            argv: vec!["search".to_string()],
        });
        provider
    };
    let brave_with_limits = {
        let mut provider = provider_file(WebProviderKind::Brave);
        provider.limits.timeout_ms = Some(1000);
        provider
    };
    let google_blank_engine = {
        let mut provider = provider_file(WebProviderKind::Google);
        provider.engine_id = Some("   ".to_string());
        provider
    };
    let brave_with_engine = {
        let mut provider = provider_file(WebProviderKind::Brave);
        provider.engine_id = Some("engine-cx-123".to_string());
        provider
    };

    for (case, name, provider, expected_error) in [
        (
            "command_missing_output_mapping",
            "cmd",
            cmd_missing_mapping,
            "requires output.mapping",
        ),
        (
            "non_command_with_command_argv",
            "brave",
            brave_with_command,
            "must not configure command.argv",
        ),
        (
            "non_command_with_command_limits",
            "brave",
            brave_with_limits,
            "must not configure command limits",
        ),
        (
            "google_without_engine_id",
            "google",
            provider_file(WebProviderKind::Google),
            "kind=google requires engine_id",
        ),
        (
            "google_with_blank_engine_id",
            "google",
            google_blank_engine,
            "kind=google requires engine_id",
        ),
        (
            "non_google_with_engine_id",
            "brave",
            brave_with_engine,
            "must not configure engine_id",
        ),
    ] {
        let mut file = crate::WebConfigFile::default();
        file.providers.insert(name.to_string(), provider);

        let materialize_err = materialize_web_config(&file, &CredentialStoreFile::default())
            .unwrap_err()
            .to_string();
        assert!(
            materialize_err.contains(expected_error),
            "case={case} (materialize): {materialize_err}"
        );

        let try_from_err = WebConfig::try_from(&file).unwrap_err().to_string();
        assert!(
            try_from_err.contains(expected_error),
            "case={case} (try_from): {try_from_err}"
        );
    }
}

#[test]
fn materialize_carries_google_engine_id_and_api_key() {
    let mut file = crate::WebConfigFile::default();
    let mut provider = provider_file(WebProviderKind::Google);
    provider.engine_id = Some("017576662512468239146:omuauf_lfve".to_string());
    provider.credential_profile = Some("google_key".to_string());
    file.providers.insert("google".to_string(), provider);
    let store = credential_store_with("google_key", "test-api-key-123");

    let config = materialize_web_config(&file, &store).unwrap();

    let provider = config.providers.get("google").unwrap();
    assert_eq!(provider.kind, WebProviderKind::Google);
    assert_eq!(
        provider.engine_id.as_deref(),
        Some("017576662512468239146:omuauf_lfve")
    );
    assert_eq!(provider.api_key, "test-api-key-123");
}

#[test]
fn web_provider_kind_serde_and_capability_metadata() {
    for (kind, wire_name, expected_auth, expected_region_lang, expected_status) in [
        (
            WebProviderKind::Google,
            "google",
            WebProviderAuthClass::ApiKey,
            true,
            WebProviderSupportStatus::Supported,
        ),
        (
            WebProviderKind::DeepSeek,
            "deepseek",
            WebProviderAuthClass::ApiKey,
            false,
            WebProviderSupportStatus::Supported,
        ),
        (
            WebProviderKind::Searxng,
            "searxng",
            WebProviderAuthClass::SelfHosted,
            true,
            WebProviderSupportStatus::Supported,
        ),
        (
            WebProviderKind::Brave,
            "brave",
            WebProviderAuthClass::ApiKey,
            true,
            WebProviderSupportStatus::Supported,
        ),
        (
            WebProviderKind::SearchApi,
            "searchapi",
            WebProviderAuthClass::ApiKey,
            true,
            WebProviderSupportStatus::Supported,
        ),
        (
            WebProviderKind::Tapline,
            "tapline",
            WebProviderAuthClass::ApiKey,
            false,
            WebProviderSupportStatus::Supported,
        ),
        (
            WebProviderKind::OpenAiNative,
            "open_ai_native",
            WebProviderAuthClass::NativeProvider,
            false,
            WebProviderSupportStatus::NativeOnly,
        ),
        (
            WebProviderKind::Command,
            "command",
            WebProviderAuthClass::None,
            false,
            WebProviderSupportStatus::Supported,
        ),
    ] {
        assert_eq!(kind.as_str(), wire_name, "case={wire_name}");
        assert_eq!(
            serde_json::to_value(kind).unwrap(),
            wire_name,
            "case={wire_name}"
        );
        assert_eq!(
            serde_json::from_value::<WebProviderKind>(serde_json::json!(wire_name)).unwrap(),
            kind,
            "case={wire_name}"
        );
        let caps = kind.capabilities();
        assert_eq!(caps.auth, expected_auth, "case={wire_name}");
        assert_eq!(
            caps.supports_region_or_language, expected_region_lang,
            "case={wire_name}"
        );
        assert_eq!(caps.status, expected_status, "case={wire_name}");
    }

    let google = WebProviderKind::Google.capabilities();
    assert_eq!(google.cost_class, WebProviderCostClass::Paid);
    assert!(!google.supports_full_content);
    assert!(!google.supports_domain_filter);
    assert_eq!(WebProviderKind::Brave.capabilities().default_priority, 80);
}

#[test]
fn web_provider_endpoint_url_contracts_normalize_and_redact_invalid_urls() {
    let mut deepseek =
        WebProviderConfig::from_file("deepseek", &provider_file(WebProviderKind::DeepSeek))
            .unwrap();
    assert_eq!(
        deepseek_tool_url(&deepseek, "fetch").unwrap().as_str(),
        "https://api.deepseek.com/v1/tools/fetch"
    );
    for base in [
        "https://api.deepseek.com",
        "https://api.deepseek.com/",
        "https://api.deepseek.com/v1",
        "https://api.deepseek.com/v1/",
    ] {
        deepseek.base_url = Some(base.into());
        assert_eq!(
            deepseek_tool_url(&deepseek, "search").unwrap().as_str(),
            "https://api.deepseek.com/v1/tools/search",
            "case=deepseek_base:{base}"
        );
    }
    for base in INVALID_PROVIDER_BASE_URLS {
        deepseek.base_url = Some((*base).into());
        let error = deepseek_tool_url(&deepseek, "fetch")
            .unwrap_err()
            .to_string();
        assert!(!error.contains("secret"), "case=deepseek_invalid:{base}");
    }

    let mut tavily =
        WebProviderConfig::from_file("tavily", &provider_file(WebProviderKind::Tavily)).unwrap();
    assert_eq!(
        tavily_extract_url(&tavily).unwrap().as_str(),
        "https://api.tavily.com/extract"
    );
    for (base, expected) in [
        ("https://api.tavily.com", "https://api.tavily.com/extract"),
        ("https://api.tavily.com/", "https://api.tavily.com/extract"),
        (
            "https://proxy.internal/tavily",
            "https://proxy.internal/tavily/extract",
        ),
        (
            "https://proxy.internal/tavily/",
            "https://proxy.internal/tavily/extract",
        ),
    ] {
        tavily.base_url = Some(base.into());
        assert_eq!(
            tavily_extract_url(&tavily).unwrap().as_str(),
            expected,
            "case=tavily_base:{base}"
        );
    }
    for base in INVALID_PROVIDER_BASE_URLS {
        tavily.base_url = Some((*base).into());
        let error = tavily_extract_url(&tavily).unwrap_err().to_string();
        assert!(!error.contains("secret"), "case=tavily_invalid:{base}");
    }

    let mut firecrawl =
        WebProviderConfig::from_file("firecrawl", &provider_file(WebProviderKind::Firecrawl))
            .unwrap();
    assert_eq!(serde_json::to_value(firecrawl.kind).unwrap(), "firecrawl");
    assert_eq!(
        firecrawl_scrape_url(&firecrawl).unwrap().as_str(),
        "https://api.firecrawl.dev/v2/scrape"
    );
    // A version segment in the base URL is normalized to the scrape v2
    // endpoint instead of being doubled.
    for (base, expected) in [
        (
            "https://api.firecrawl.dev/",
            "https://api.firecrawl.dev/v2/scrape",
        ),
        (
            "https://api.firecrawl.dev/v2",
            "https://api.firecrawl.dev/v2/scrape",
        ),
        (
            "https://api.firecrawl.dev/v2/",
            "https://api.firecrawl.dev/v2/scrape",
        ),
        (
            "https://api.firecrawl.dev/v1",
            "https://api.firecrawl.dev/v2/scrape",
        ),
        (
            "https://proxy.internal/firecrawl",
            "https://proxy.internal/firecrawl/v2/scrape",
        ),
        (
            "https://proxy.internal/firecrawl/",
            "https://proxy.internal/firecrawl/v2/scrape",
        ),
    ] {
        firecrawl.base_url = Some(base.into());
        assert_eq!(
            firecrawl_scrape_url(&firecrawl).unwrap().as_str(),
            expected,
            "case=firecrawl_base:{base}"
        );
    }
    for base in INVALID_PROVIDER_BASE_URLS {
        firecrawl.base_url = Some((*base).into());
        let error = firecrawl_scrape_url(&firecrawl).unwrap_err().to_string();
        assert!(!error.contains("secret"), "case=firecrawl_invalid:{base}");
    }
}

#[test]
fn deepseek_reuses_llm_credential_profile_without_serializing_key() {
    let mut file = crate::WebConfigFile::default();
    let mut provider = provider_file(WebProviderKind::DeepSeek);
    provider.credential_profile = Some("deepseek:default".into());
    file.providers.insert("deepseek".into(), provider);
    let config = materialize_web_config(
        &file,
        &credential_store_with("deepseek:default", "secret-fixture"),
    )
    .unwrap();
    assert_eq!(config.providers["deepseek"].api_key, "secret-fixture");
    assert!(!serde_json::to_string(&config)
        .unwrap()
        .contains("secret-fixture"));
}

#[test]
fn http_binding_rejects_same_name_model_and_web_credentials() {
    let mut file = crate::WebConfigFile::default();
    let mut provider = provider_file(WebProviderKind::DeepSeek);
    provider.credential_profile = Some("shared".into());
    file.providers.insert("deepseek".into(), provider);
    let auth = crate::ProviderAuthConfig {
        source: crate::CredentialSource::AuthProfile,
        kind: crate::CredentialKind::ApiKey,
        profile: Some(" shared ".into()),
        ..Default::default()
    };
    let resolve = |store: &CredentialStoreFile| {
        crate::builtin_providers::resolve_provider_credential(&auth, &Default::default(), store)
    };
    let mut store = credential_store_with("shared", "fixture-private");
    assert_eq!(resolve(&store).unwrap().as_deref(), Some("fixture-private"));
    assert_eq!(
        materialize_web_config(&file, &store).unwrap().providers["deepseek"].api_key,
        "fixture-private"
    );
    store.profiles.get_mut("shared").unwrap().http_binding = Some(crate::HttpCredentialBinding {
        target: "https://connector.example".into(),
        auth: crate::HttpConnectorAuth::Bearer {},
    });
    for error in [
        resolve(&store).unwrap_err(),
        materialize_web_config(&file, &store).unwrap_err(),
    ] {
        assert!(!error.to_string().contains("fixture-private"));
    }
}

fn model_provider_registry(authenticated: &[&str]) -> crate::ProviderRegistry {
    let built_ins = crate::builtin_providers::built_in_provider_registry_with_settings(
        &std::collections::HashMap::new(),
    )
    .unwrap();
    let mut registry = crate::ProviderRegistry::new();
    for id in authenticated {
        let provider_id = crate::ProviderId::parse(id).unwrap();
        let mut provider = built_ins
            .get(&provider_id)
            .cloned()
            .unwrap_or_else(|| panic!("builtin registry must contain {id}"));
        provider.credential = Some("test-credential".into());
        registry.insert(provider_id, provider);
    }
    registry
}

fn expected_preferred_route(provider: &str) -> String {
    BuiltInModelCatalog::default()
        .preferred_route_for_provider(&crate::ProviderId::parse(provider).unwrap())
        .unwrap()
        .as_string()
}

#[test]
fn native_search_default_parses_override_values() {
    assert_eq!(
        NativeSearchDefault::parse(None).unwrap(),
        NativeSearchDefault::Auto
    );
    assert_eq!(
        NativeSearchDefault::parse(Some("  ")).unwrap(),
        NativeSearchDefault::Auto
    );
    assert_eq!(
        NativeSearchDefault::parse(Some("auto")).unwrap(),
        NativeSearchDefault::Auto
    );
    assert_eq!(
        NativeSearchDefault::parse(Some("OFF")).unwrap(),
        NativeSearchDefault::Off
    );
    assert_eq!(
        NativeSearchDefault::parse(Some("openai-codex")).unwrap(),
        NativeSearchDefault::Provider("openai-codex".into())
    );
    let error = NativeSearchDefault::parse(Some("not a provider id!")).unwrap_err();
    assert!(error
        .to_string()
        .contains("web.search.native_default must be auto, off, or a valid provider id"));
}

#[test]
fn derived_native_search_providers_cover_only_dispatchable_authenticated_kinds() {
    let mut web_config = WebConfig::default();
    // openai-codex declares the OpenAI native kind (standalone dispatchable);
    // deepseek declares the DeepSeek native kind (conversation-only today).
    let providers = model_provider_registry(&["openai-codex", "deepseek"]);
    let derived =
        derived_native_search_providers(&web_config, &providers, &std::collections::HashMap::new());
    assert_eq!(derived.len(), 1);
    assert_eq!(derived[0].0, "openai-codex");
    assert_eq!(derived[0].1.kind, WebProviderKind::OpenAiNative);
    assert_eq!(
        derived[0].1.model_route.as_deref(),
        Some(expected_preferred_route("openai-codex").as_str())
    );

    // Unauthenticated providers never derive entries.
    let mut providers = model_provider_registry(&["openai-codex"]);
    let id = crate::ProviderId::parse("openai-codex").unwrap();
    let provider = providers.get_mut(&id).unwrap();
    // Simulate a host without a codex CLI login: keep the builtin
    // AuthProfile shape, drop the materialized credential, and point
    // `codex_home` at a directory that cannot contain an auth file.
    provider.credential = None;
    provider.codex_home = Some(std::path::PathBuf::from(
        "/nonexistent/holon-test-codex-home",
    ));
    assert!(derived_native_search_providers(
        &web_config,
        &providers,
        &std::collections::HashMap::new()
    )
    .is_empty());

    // Disabled search disables derivation.
    web_config.search.enabled = false;
    let providers = model_provider_registry(&["openai-codex"]);
    assert!(derived_native_search_providers(
        &web_config,
        &providers,
        &std::collections::HashMap::new()
    )
    .is_empty());
}

#[test]
fn derived_native_search_providers_respect_explicit_entries_and_override() {
    let providers = model_provider_registry(&["openai", "openai-codex"]);

    // Explicit web.providers entries win over derived entries.
    let mut web_config = WebConfig::default();
    web_config.providers.insert(
        "openai-codex".into(),
        WebProviderConfig {
            kind: WebProviderKind::OpenAiNative,
            base_url: None,
            engine_id: None,
            api_key: String::new(),
            model_route: Some("openai-codex@default/explicit-route".into()),
            command: None,
            output: None,
            limits: Default::default(),
        },
    );
    let derived =
        derived_native_search_providers(&web_config, &providers, &std::collections::HashMap::new());
    assert_eq!(derived.len(), 1);
    assert_eq!(derived[0].0, "openai");

    // `off` disables derivation entirely.
    let mut web_config = WebConfig::default();
    web_config.search.native_search_default = NativeSearchDefault::Off;
    assert!(derived_native_search_providers(
        &web_config,
        &providers,
        &std::collections::HashMap::new()
    )
    .is_empty());

    // An explicit provider pin derives only that provider, and pinning a
    // provider without a dispatchable native kind derives nothing.
    let mut web_config = WebConfig::default();
    web_config.search.native_search_default = NativeSearchDefault::Provider("openai".into());
    let derived =
        derived_native_search_providers(&web_config, &providers, &std::collections::HashMap::new());
    assert_eq!(derived.len(), 1);
    assert_eq!(derived[0].0, "openai");
    web_config.search.native_search_default = NativeSearchDefault::Provider("deepseek".into());
    let deepseek_only = model_provider_registry(&["openai", "openai-codex", "deepseek"]);
    assert!(derived_native_search_providers(
        &web_config,
        &deepseek_only,
        &std::collections::HashMap::new()
    )
    .is_empty());
}

#[test]
fn derived_standalone_search_providers_discover_official_station_credentials() {
    let default_config = WebConfig::default();

    let deepseek_derived = derived_standalone_search_providers(
        &default_config,
        &model_provider_registry(&["deepseek"]),
    );
    assert_eq!(deepseek_derived.len(), 1, "case=deepseek");
    assert_eq!(deepseek_derived[0].0, DERIVED_DEEPSEEK_SEARCH_PROVIDER_ID);
    assert_eq!(deepseek_derived[0].1.kind, WebProviderKind::DeepSeek);
    assert_eq!(deepseek_derived[0].1.api_key, "test-credential");
    assert_eq!(deepseek_derived[0].1.base_url, None);
    assert!(deepseek_derived[0].1.model_route.is_none());

    let station_derived = derived_standalone_search_providers(
        &default_config,
        &model_provider_registry(&["zai", "bigmodel"]),
    );
    let ids = station_derived
        .iter()
        .map(|(id, _)| id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        [
            DERIVED_ZAI_SEARCH_PROVIDER_ID,
            DERIVED_BIGMODEL_SEARCH_PROVIDER_ID
        ],
        "case=zai_and_bigmodel"
    );
    for (case, provider, expected_kind) in [
        ("zai", &station_derived[0].1, WebProviderKind::Zai),
        ("bigmodel", &station_derived[1].1, WebProviderKind::BigModel),
    ] {
        assert_eq!(provider.kind, expected_kind, "case={case}");
        assert_eq!(provider.api_key, "test-credential", "case={case}");
        assert_eq!(provider.base_url, None, "case={case}");
        assert_eq!(provider.engine_id, None, "case={case}");
    }
}

#[test]
fn derived_standalone_search_providers_reject_ineligible_proxy_and_cross_station_sources() {
    let default_config = WebConfig::default();

    // Disabled global search switch derives nothing.
    let mut disabled = WebConfig::default();
    disabled.search.enabled = false;
    assert!(
        derived_standalone_search_providers(
            &disabled,
            &model_provider_registry(&["deepseek", "zai", "bigmodel"])
        )
        .is_empty(),
        "case=search_disabled"
    );

    // Missing or blank materialized credentials derive nothing.
    for (case, provider_name, credential) in [
        ("deepseek_missing_credential", "deepseek", None),
        ("zai_blank_credential", "zai", Some("   ".to_string())),
    ] {
        let id = crate::ProviderId::parse(provider_name).unwrap();
        let mut providers = model_provider_registry(&[provider_name]);
        providers.get_mut(&id).unwrap().credential = credential;
        assert!(
            derived_standalone_search_providers(&default_config, &providers).is_empty(),
            "case={case}"
        );
    }

    // Proxy, plain-http, and cross-station endpoints must not borrow an official key.
    for (case, provider_name, base_url) in [
        ("deepseek_proxy", "deepseek", "https://proxy.example.com/v1"),
        (
            "deepseek_evil_subdomain",
            "deepseek",
            "https://api.deepseek.com.evil.example/v1",
        ),
        (
            "deepseek_plain_http",
            "deepseek",
            "http://api.deepseek.com/v1",
        ),
        (
            "zai_proxy",
            "zai",
            "https://proxy.example.com/api/anthropic",
        ),
        (
            "zai_evil_subdomain",
            "zai",
            "https://api.z.ai.evil.example/api/anthropic",
        ),
        ("zai_plain_http", "zai", "http://api.z.ai/api/anthropic"),
        (
            "bigmodel_cross_station_zai_host",
            "bigmodel",
            "https://api.z.ai/api/anthropic",
        ),
    ] {
        let id = crate::ProviderId::parse(provider_name).unwrap();
        let mut providers = model_provider_registry(&[provider_name]);
        providers.get_mut(&id).unwrap().base_url = base_url.to_string();
        assert!(
            derived_standalone_search_providers(&default_config, &providers).is_empty(),
            "case={case} ({base_url})"
        );
    }

    // Unrelated authenticated model providers never derive standalone entries.
    assert!(
        derived_standalone_search_providers(&default_config, &model_provider_registry(&["openai"]))
            .is_empty(),
        "case=unrelated_provider"
    );
}

#[test]
fn derived_providers_stay_out_of_serialized_config() {
    // The discovery marker is runtime-only: it must not change the serialized
    // config contract, and a round-trip drops it (a derived entry is
    // re-discovered, never persisted).
    let mut web_config = WebConfig::default();
    web_config
        .search
        .derived_providers
        .insert(DERIVED_DEEPSEEK_SEARCH_PROVIDER_ID.to_string());
    let json = serde_json::to_value(&web_config.search).unwrap();
    assert!(json.get("derived_providers").is_none());
    let restored: WebSearchConfig = serde_json::from_value(json).unwrap();
    assert!(restored.derived_providers.is_empty());
}

#[test]
fn zai_and_bigmodel_kind_and_endpoint_contracts() {
    for (kind, name, endpoint) in [
        (
            WebProviderKind::Zai,
            "zai",
            "https://api.z.ai/api/paas/v4/web_search",
        ),
        (
            WebProviderKind::BigModel,
            "bigmodel",
            "https://open.bigmodel.cn/api/paas/v4/web_search",
        ),
    ] {
        let mut provider = WebProviderConfig::from_file(name, &provider_file(kind)).unwrap();
        assert_eq!(serde_json::to_value(kind).unwrap(), name);
        assert_eq!(
            serde_json::from_str::<WebProviderKind>(&format!("\"{name}\"")).unwrap(),
            kind
        );
        let built = if kind == WebProviderKind::Zai {
            zai_web_search_url(&provider).unwrap()
        } else {
            bigmodel_web_search_url(&provider).unwrap()
        };
        assert_eq!(built.as_str(), endpoint);

        // A bare official host and an explicit `/api` root resolve to the same
        // documented endpoint.
        let official = if kind == WebProviderKind::Zai {
            "https://api.z.ai"
        } else {
            "https://open.bigmodel.cn"
        };
        provider.base_url = Some(official.into());
        let built = if kind == WebProviderKind::Zai {
            zai_web_search_url(&provider).unwrap()
        } else {
            bigmodel_web_search_url(&provider).unwrap()
        };
        assert_eq!(built.as_str(), endpoint);

        provider.base_url = Some("https://user:secret@example.com".into());
        let error = if kind == WebProviderKind::Zai {
            zai_web_search_url(&provider).unwrap_err().to_string()
        } else {
            bigmodel_web_search_url(&provider).unwrap_err().to_string()
        };
        assert!(
            error.contains("no credentials"),
            "unexpected error: {error}"
        );
    }
}

#[test]
fn station_engine_ids_are_validated_per_station() {
    // Defaults are accepted when engine_id is absent.
    assert!(WebProviderConfig::from_file("zai", &provider_file(WebProviderKind::Zai)).is_ok());
    assert!(
        WebProviderConfig::from_file("bigmodel", &provider_file(WebProviderKind::BigModel)).is_ok()
    );

    // Each station's own enum is accepted.
    let mut zai = provider_file(WebProviderKind::Zai);
    zai.engine_id = Some("search-prime".into());
    assert!(WebProviderConfig::from_file("zai", &zai).is_ok());
    let mut bigmodel = provider_file(WebProviderKind::BigModel);
    bigmodel.engine_id = Some("search_std".into());
    assert!(WebProviderConfig::from_file("bigmodel", &bigmodel).is_ok());

    // Engines are not shared across stations: BigModel's codes are rejected on
    // Z.AI and the Z.AI engine is rejected on BigModel.
    zai.engine_id = Some("search_pro".into());
    let error = WebProviderConfig::from_file("zai", &zai)
        .unwrap_err()
        .to_string();
    assert!(error.contains("not supported"), "unexpected error: {error}");
    bigmodel.engine_id = Some("search-prime".into());
    let error = WebProviderConfig::from_file("bigmodel", &bigmodel)
        .unwrap_err()
        .to_string();
    assert!(error.contains("not supported"), "unexpected error: {error}");

    // Other kinds still reject engine_id outright.
    let mut brave = provider_file(WebProviderKind::Brave);
    brave.engine_id = Some("search-prime".into());
    let error = WebProviderConfig::from_file("brave", &brave)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("must not configure engine_id"),
        "unexpected error: {error}"
    );
}
