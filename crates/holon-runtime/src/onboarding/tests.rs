use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
};

use tempfile::tempdir;

use crate::{
    config::{
        credential_store_path, load_credential_store_at, load_persisted_config_at,
        provider_registry_for_tests, AppConfig, ControlAuthMode, CredentialKind, CredentialSource,
        ModelRef, ModelRouteRef, ProviderAuthConfig, ProviderConfigFile, ProviderEndpointId,
        ProviderId, ProviderRuntimeConfig, ProviderTransportKind,
    },
    model_catalog::ModelRuntimeOverride,
    onboarding::{
        apply_onboarding_wizard_draft, credential_repair_plan, onboarding_model_choices,
        onboarding_provider_choices, onboarding_report, search_diagnostics,
        OnboardingSearchSelection, OnboardingStatus, OnboardingWizardDraft,
    },
    web::{WebProviderConfig, WebProviderKind, WebProviderLimitsConfig, WebSearchMode},
};

fn test_config(openai_key: Option<&str>) -> AppConfig {
    let home_dir = tempdir().unwrap().keep();
    let workspace_dir = tempdir().unwrap().keep();
    AppConfig {
        default_agent_id: "default".into(),
        default_agent_explicitly_configured: false,
        http_addr: "127.0.0.1:0".into(),
        callback_base_url: "http://127.0.0.1:0".into(),
        user_home_dir: None,
        home_dir: home_dir.clone(),
        data_dir: home_dir.clone(),
        socket_path: home_dir.join("run").join("holon.sock"),
        workspace_dir,
        context_window_messages: 8,
        context_window_briefs: 8,
        compaction_trigger_messages: 10,
        compaction_keep_recent_messages: 4,
        prompt_budget_estimated_tokens: 4096,
        compaction_trigger_estimated_tokens: 2048,
        compaction_keep_recent_estimated_tokens: 768,
        recent_episode_candidates: 12,
        max_relevant_episodes: 3,
        control_token: Some("control-value".into()),
        control_auth_mode: ControlAuthMode::Auto,
        auth: Default::default(),
        api_cors: Default::default(),
        api_projection: Default::default(),
        local_apps: Default::default(),
        config_file_path: home_dir.join("config.json"),
        stored_config: Default::default(),
        default_model: ModelRouteRef::parse_compatible("openai/gpt-5.4").unwrap(),
        fallback_models: Vec::new(),
        vision_model: None,
        image_generation_model: None,
        vision_candidate_models: Vec::new(),
        runtime_max_output_tokens: 8192,
        default_tool_output_tokens: crate::tool::helpers::DEFAULT_TOOL_OUTPUT_TOKENS as u32,
        max_tool_output_tokens: crate::tool::helpers::MAX_TOOL_OUTPUT_TOKENS as u32,
        command_task_output_retention_bytes: 8 * 1024 * 1024,
        command_task_output_quota_bytes: 64 * 1024 * 1024,
        daemon_disk_monitor: Default::default(),
        disable_provider_fallback: false,
        tui_alternate_screen: crate::config::AltScreenMode::Auto,
        validated_model_overrides: HashMap::new(),
        validated_unknown_model_fallback: None,
        model_discovery_cache: Default::default(),
        providers: provider_registry_for_tests(openai_key, None, PathBuf::new()),
        web_config: crate::web::WebConfig::default(),
    }
}

#[test]
fn runtime_setup_projects_only_safe_model_fields() {
    let config = test_config(Some("secret-provider-key"));
    let setup = super::runtime_setup(&config);
    let value = serde_json::to_value(&setup).unwrap();
    assert_eq!(setup.status, super::RuntimeSetupStatus::Ready);
    assert!(setup.actions.is_empty());
    assert_eq!(value.as_object().unwrap().len(), 4);
    assert_eq!(value["default_model"], config.default_model.as_string());
    assert_eq!(value["provider"], "openai");
    let serialized = value.to_string();
    for secret in [
        "secret-provider-key",
        "control-value",
        config.home_dir.to_str().unwrap(),
        config.config_file_path.to_str().unwrap(),
    ] {
        assert!(!serialized.contains(secret));
    }
}

#[test]
fn runtime_setup_blocks_empty_or_missing_default_credentials() {
    for credential in [None, Some(""), Some(" \n")] {
        let setup = super::runtime_setup(&test_config(credential));
        assert_eq!(setup.status, super::RuntimeSetupStatus::Blocked);
        assert_eq!(setup.actions, vec!["configure_model_credential"]);
    }
}

#[test]
fn runtime_setup_ignores_optional_sections_and_accepts_no_auth() {
    let mut config = test_config(None);
    let provider = config.providers.get_mut(&ProviderId::openai()).unwrap();
    provider.auth.source = CredentialSource::None;
    provider.auth.kind = CredentialKind::None;
    provider.base_url = "http://127.0.0.1:11434/v1".into();
    config.vision_model = Some(ModelRouteRef::parse_compatible("missing/vision").unwrap());
    config.web_config.search.enabled = true;
    config.web_config.search.builtin_provider_enabled = false;
    config.web_config.search.provider = "missing-search".into();
    assert_ne!(
        onboarding_report(&config).status,
        OnboardingStatus::Configured
    );
    let setup = super::runtime_setup(&config);
    assert_eq!(setup.status, super::RuntimeSetupStatus::Ready);
    assert!(setup.actions.is_empty());
}

#[test]
fn runtime_setup_obeys_real_route_gate_and_fallback_policy() {
    let mut config = test_config(Some("key"));
    config.default_model = ModelRouteRef::parse_compatible("missing/model").unwrap();
    let blocked = super::runtime_setup(&config);
    assert_eq!(blocked.status, super::RuntimeSetupStatus::Blocked);
    assert_eq!(blocked.actions, vec!["configure_model_provider"]);
    config.fallback_models = vec![ModelRouteRef::parse_compatible("openai/gpt-5.4").unwrap()];
    assert_eq!(
        super::runtime_setup(&config).status,
        super::RuntimeSetupStatus::Ready
    );
    config.disable_provider_fallback = true;
    assert_eq!(
        super::runtime_setup(&config).status,
        super::RuntimeSetupStatus::Blocked
    );
}

#[test]
fn runtime_setup_uses_generic_action_for_unknown_route_failure() {
    let mut config = test_config(Some("key"));
    config.default_model = ModelRouteRef::parse("openai@missing/gpt-5.4").unwrap();
    let setup = super::runtime_setup(&config);
    assert_eq!(setup.status, super::RuntimeSetupStatus::Blocked);
    assert_eq!(setup.actions, vec!["configure_model_provider"]);
}

#[test]
fn runtime_setup_checks_deferred_oauth_without_exposing_profile() {
    let mut config = test_config(None);
    let provider = config.providers.get_mut(&ProviderId::openai()).unwrap();
    provider.auth.source = CredentialSource::AuthProfile;
    provider.auth.kind = CredentialKind::OAuth;
    provider.auth.profile = Some("private-oauth-profile".into());
    for material in [None, Some("invalid-private-material".into())] {
        config
            .providers
            .get_mut(&ProviderId::openai())
            .unwrap()
            .credential = material;
        let setup = super::runtime_setup(&config);
        assert_eq!(setup.status, super::RuntimeSetupStatus::Blocked);
        assert_eq!(setup.actions, vec!["configure_model_credential"]);
        assert!(!serde_json::to_string(&setup).unwrap().contains("private"));
    }
    config
        .providers
        .get_mut(&ProviderId::openai())
        .unwrap()
        .credential = Some(
        r#"{"tokens":{"access_token":"fake-access-token","refresh_token":"fake-refresh-token"}}"#
            .into(),
    );
    assert_eq!(
        super::runtime_setup(&config).status,
        super::RuntimeSetupStatus::Ready
    );
}

#[test]
fn runtime_setup_accepts_existing_codex_oauth_profile() {
    let mut config = test_config(None);
    config.default_model = ModelRouteRef::parse_compatible("openai-codex/gpt-6-sol").unwrap();
    let provider = config
        .providers
        .get_mut(&ProviderId::openai_codex())
        .unwrap();
    provider.codex_home = Some(config.home_dir.join("empty-codex-home"));
    provider.auth.external = None;
    provider.credential = Some(
            r#"{"tokens":{"access_token":"fake-codex-access","refresh_token":"fake-codex-refresh","account_id":"private-account"}}"#
                .into(),
        );
    let setup = super::runtime_setup(&config);
    assert_eq!(setup.status, super::RuntimeSetupStatus::Ready);
    assert!(setup.actions.is_empty());
    assert!(!serde_json::to_string(&setup).unwrap().contains("private"));
}

#[test]
fn onboarding_report_is_configured_without_secret_material() {
    let config = test_config(Some("openai-key"));
    let report = onboarding_report(&config);
    let json = serde_json::to_string(&report).unwrap();

    assert_eq!(report.status, OnboardingStatus::Configured);
    assert!(json.contains("credential_configured"));
    assert!(!json.contains("openai-key"));
    assert!(!json.contains("control-value"));
}

#[test]
fn onboarding_report_marks_missing_model_credential() {
    let config = test_config(None);
    let report = onboarding_report(&config);
    let model = report
        .sections
        .iter()
        .find(|section| section.id == "model_provider")
        .expect("model provider section");

    assert_eq!(report.status, OnboardingStatus::Missing);
    assert_eq!(model.status, OnboardingStatus::Missing);
    assert_eq!(report.next_actions.len(), 1);
}

#[test]
fn onboarding_report_warns_for_remote_cleartext_unauthenticated_provider() {
    let mut config = test_config(Some("openai-key"));
    let ollama = ProviderId::parse("ollama").unwrap();
    config.providers.insert(
        ollama.clone(),
        ProviderRuntimeConfig {
            timeouts: Default::default(),
            headers: Default::default(),
            id: ollama.clone(),
            route_provider: ollama,
            route_endpoint: ProviderEndpointId::default_endpoint(),
            transport: ProviderTransportKind::AnthropicMessages,
            base_url: "http://192.0.2.10:11434".into(),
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
        },
    );
    config.default_model = ModelRouteRef::parse_compatible("ollama/qwen3.8:latest").unwrap();

    let report = onboarding_report(&config);
    let provider = report
        .sections
        .iter()
        .find(|section| section.id == "model_provider")
        .expect("model provider section");
    assert_eq!(provider.status, OnboardingStatus::Restricted);
    assert!(provider.details["security_warning"]
        .as_str()
        .is_some_and(|warning| warning.contains("remote, cleartext HTTP, and unauthenticated")));
}

#[test]
fn credential_repair_plan_targets_default_provider_without_secret_material() {
    let config = test_config(None);
    let plan = credential_repair_plan(&config).expect("repair plan");
    let json = serde_json::to_string(&plan).unwrap();

    assert_eq!(plan.provider, "openai");
    assert_eq!(plan.credential_profile, "openai");
    assert_eq!(plan.credential_kind, "api_key");
    assert!(plan.provider_configured);
    assert!(!plan.requires_confirmation);
    assert!(!json.contains("openai-key"));
}

#[test]
fn credential_repair_plan_requires_confirmation_for_persisted_provider_config() {
    let mut config = test_config(None);
    config.stored_config.providers.insert(
        ProviderId::openai(),
        ProviderConfigFile {
            timeouts: Default::default(),
            discovery: None,
            headers: Default::default(),
            cache_capabilities: None,
            transport: ProviderTransportKind::OpenAiResponses,
            base_url: "https://api.openai.com/v1".into(),
            auth: ProviderAuthConfig {
                source: CredentialSource::Env,
                kind: CredentialKind::ApiKey,
                env: Some("OPENAI_API_KEY".into()),
                profile: None,
                external: None,
                client_id: None,
            },
            reasoning_effort: None,
            builtin_web_search: None,
            endpoints: BTreeMap::new(),
            plans: BTreeMap::new(),
        },
    );

    let plan = credential_repair_plan(&config).expect("repair plan");

    assert!(plan.provider_configured);
    assert!(plan.requires_confirmation);
    assert_eq!(
        plan.summary,
        "Update the default model provider to use a stored credential profile."
    );
}

#[test]
fn credential_repair_plan_preserves_provider_auth_contract() {
    let mut config = test_config(None);
    config.default_model = ModelRouteRef::parse_compatible("openai-codex/gpt-5.4").unwrap();

    let plan = credential_repair_plan(&config).expect("repair plan");

    assert_eq!(plan.provider, "openai-codex");
    assert_eq!(plan.credential_profile, "openai-codex");
    assert_eq!(plan.credential_kind, "oauth");
    assert!(plan.provider_configured);
    assert!(!plan.requires_confirmation);
}

#[test]
fn credential_repair_plan_marks_unknown_default_provider_unconfigured() {
    let mut config = test_config(None);
    config.default_model = ModelRouteRef::parse_compatible("custom/gpt-5.4").unwrap();

    let plan = credential_repair_plan(&config).expect("repair plan");

    assert_eq!(plan.provider, "custom");
    assert_eq!(plan.credential_profile, "custom");
    assert_eq!(plan.credential_kind, "api_key");
    assert!(!plan.provider_configured);
    assert!(!plan.requires_confirmation);
}

#[test]
fn credential_repair_plan_is_absent_when_default_provider_has_credential() {
    let config = test_config(Some("openai-key"));

    assert_eq!(credential_repair_plan(&config), None);
}

#[test]
fn onboarding_wizard_choices_include_provider_auth_and_models() {
    let mut config = test_config(None);
    let custom_provider = ProviderId::parse("custom-openai").unwrap();
    let custom_provider_config = ProviderRuntimeConfig {
        timeouts: Default::default(),
        headers: Default::default(),
        id: custom_provider.clone(),
        route_provider: custom_provider.clone(),
        route_endpoint: ProviderEndpointId::default_endpoint(),
        transport: ProviderTransportKind::OpenAiChatCompletions,
        base_url: "https://custom.example/v1".into(),
        auth: ProviderAuthConfig {
            source: CredentialSource::Env,
            kind: CredentialKind::ApiKey,
            env: Some("CUSTOM_OPENAI_API_KEY".into()),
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
    };
    config
        .providers
        .insert(custom_provider.clone(), custom_provider_config.clone());
    config.stored_config.providers.insert(
        custom_provider.clone(),
        ProviderConfigFile {
            timeouts: Default::default(),
            discovery: None,
            headers: Default::default(),
            cache_capabilities: None,
            transport: custom_provider_config.transport,
            base_url: custom_provider_config.base_url.clone(),
            auth: custom_provider_config.auth.clone(),
            reasoning_effort: None,
            builtin_web_search: None,
            endpoints: BTreeMap::new(),
            plans: BTreeMap::new(),
        },
    );
    let deepseek = ProviderId::parse("deepseek").unwrap();
    let deepseek_config = ProviderRuntimeConfig {
        timeouts: Default::default(),
        headers: Default::default(),
        id: deepseek.clone(),
        route_provider: deepseek.clone(),
        route_endpoint: ProviderEndpointId::default_endpoint(),
        transport: ProviderTransportKind::AnthropicMessages,
        base_url: "https://api.deepseek.com/anthropic".into(),
        auth: ProviderAuthConfig {
            source: CredentialSource::Env,
            kind: CredentialKind::ApiKey,
            env: Some("DEEPSEEK_API_KEY".into()),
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
    };
    config
        .providers
        .insert(deepseek.clone(), deepseek_config.clone());
    config.default_model = ModelRouteRef::parse_compatible("openai/custom-default").unwrap();
    config.fallback_models =
        vec![ModelRouteRef::parse_compatible("openai/custom-fallback").unwrap()];
    config.validated_model_overrides.insert(
        ModelRef::parse("openai/custom-override").unwrap(),
        ModelRuntimeOverride::default(),
    );

    let providers = onboarding_provider_choices(&config);
    let openai = providers
        .iter()
        .find(|provider| provider.id == ProviderId::openai())
        .expect("openai provider choice");
    let codex = providers
        .iter()
        .find(|provider| provider.id == ProviderId::openai_codex())
        .expect("openai-codex provider choice");
    let custom = providers
        .iter()
        .find(|provider| provider.id == custom_provider)
        .expect("custom provider choice");

    assert_eq!(openai.credential_kind, CredentialKind::ApiKey);
    assert_eq!(openai.credential_profile, "openai");
    assert_eq!(codex.credential_kind, CredentialKind::OAuth);
    assert_eq!(codex.credential_profile, "openai-codex");
    assert_eq!(custom.credential_kind, CredentialKind::ApiKey);
    assert_eq!(custom.credential_profile, "custom-openai");
    assert!(custom.configured);
    assert!(providers.iter().any(|provider| provider.id == deepseek));

    let models = onboarding_model_choices(&config, &ProviderId::openai());
    assert_eq!(models[0].model.as_string(), "openai@default/custom-default");
    assert_eq!(
        models[1].model.as_string(),
        "openai@default/custom-fallback"
    );
    assert_eq!(
        models[2].model.as_string(),
        "openai@default/custom-override"
    );
    assert!(models
        .iter()
        .any(|choice| choice.model.as_string() == "openai@default/gpt-5.4"));
    assert!(models
        .iter()
        .any(|choice| choice.custom && choice.title == "Custom model…"));
}

#[test]
fn onboarding_wizard_apply_writes_config_without_printing_secret() {
    let config = test_config(None);
    let draft = OnboardingWizardDraft {
        provider: ProviderId::openai(),
        credential_profile: "openai".into(),
        credential_kind: CredentialKind::ApiKey,
        default_model: ModelRouteRef::parse("openai@default/gpt-5.4").unwrap(),
        search: OnboardingSearchSelection::ManagedDuckDuckGo,
    };

    let summary =
        apply_onboarding_wizard_draft(&config, &draft, Some("test-secret\n".into())).unwrap();
    let persisted = load_persisted_config_at(&config.config_file_path).unwrap();
    let store = load_credential_store_at(&credential_store_path(&config.home_dir)).unwrap();

    assert_eq!(summary.provider, "openai");
    assert_eq!(summary.applied_via, "offline_store");
    assert_eq!(summary.default_model, "openai@default/gpt-5.4");
    assert_eq!(summary.search, "Managed WebSearch: DuckDuckGo");
    assert!(summary.credential_written);
    assert!(!format!("{summary:?}").contains("test-secret"));

    assert_eq!(
        persisted.model.default.as_deref(),
        Some("openai@default/gpt-5.4")
    );
    assert_eq!(persisted.web.search.enabled, Some(true));
    assert_eq!(persisted.web.search.builtin_provider.enabled, Some(false));
    assert_eq!(persisted.web.search.provider.as_deref(), Some("duckduckgo"));
    assert_eq!(persisted.web.search.providers, vec!["duckduckgo"]);
    assert_eq!(
        persisted
            .providers
            .get(&ProviderId::openai())
            .and_then(|provider| provider.auth.profile.as_deref()),
        Some("openai")
    );
    assert_eq!(
        store.profiles.get("openai").map(|profile| profile.kind),
        Some(CredentialKind::ApiKey)
    );
    assert_eq!(
        store
            .profiles
            .get("openai")
            .map(|profile| profile.material.as_str()),
        Some("test-secret")
    );
}

#[test]
fn onboarding_wizard_apply_preserves_existing_auth_without_new_secret() {
    let config = test_config(Some("openai-key"));
    let draft = OnboardingWizardDraft {
        provider: ProviderId::openai(),
        credential_profile: "openai".into(),
        credential_kind: CredentialKind::ApiKey,
        default_model: ModelRouteRef::parse("openai@default/gpt-5.4").unwrap(),
        search: OnboardingSearchSelection::Auto,
    };

    let summary = apply_onboarding_wizard_draft(&config, &draft, None).unwrap();
    let persisted = load_persisted_config_at(&config.config_file_path).unwrap();
    let openai = persisted.providers.get(&ProviderId::openai()).unwrap();
    let store = load_credential_store_at(&credential_store_path(&config.home_dir)).unwrap();

    assert!(!summary.credential_written);
    assert_eq!(openai.auth.source, CredentialSource::Env);
    assert_eq!(openai.auth.env.as_deref(), Some("OPENAI_API_KEY"));
    assert_eq!(openai.auth.profile, None);
    assert!(store.profiles.is_empty());
    assert_eq!(persisted.web.search.provider.as_deref(), Some("auto"));
    assert!(persisted.web.search.providers.is_empty());
}

#[test]
fn search_diagnostics_reports_default_builtin_provider_without_secrets() {
    let config = test_config(Some("openai-key"));
    let diagnostics = search_diagnostics(&config);
    let json = serde_json::to_string(&diagnostics).unwrap();

    assert_eq!(diagnostics.status, OnboardingStatus::Configured);
    assert_eq!(
        diagnostics
            .builtin_provider
            .as_ref()
            .and_then(|provider| provider.advertised_tool_type.as_deref()),
        Some("web_search_preview")
    );
    assert!(!json.contains("openai-key"));
}

#[test]
fn search_diagnostics_reports_missing_provider_path() {
    let mut config = test_config(Some("openai-key"));
    config.web_config.search.builtin_provider_enabled = false;

    let diagnostics = search_diagnostics(&config);

    assert_eq!(diagnostics.status, OnboardingStatus::Missing);
    assert_eq!(diagnostics.actions.len(), 1);
}

#[test]
fn search_diagnostics_reports_managed_provider_credential_state() {
    let mut config = test_config(Some("openai-key"));
    config.web_config.search.builtin_provider_enabled = false;
    config.web_config.search.provider = "brave_search".into();
    config.web_config.providers.insert(
        "brave_search".into(),
        WebProviderConfig {
            kind: WebProviderKind::Brave,
            base_url: None,
            engine_id: None,
            api_key: String::new(),
            command: None,
            model_route: None,
            output: None,
            limits: WebProviderLimitsConfig::default(),
        },
    );

    let diagnostics = search_diagnostics(&config);
    let provider = diagnostics.managed_providers.first().unwrap();

    assert_eq!(diagnostics.status, OnboardingStatus::Unavailable);
    assert_eq!(provider.id, "brave_search");
    assert_eq!(provider.auth, "api_key");
    assert!(!provider.credential_configured);
    assert!(!provider.available);
}

#[test]
fn onboarding_report_reuses_search_diagnostics_section() {
    let mut config = test_config(Some("openai-key"));
    config.web_config.search.enabled = true;
    config.web_config.search.builtin_provider_enabled = false;
    config.web_config.search.provider = "duckduckgo".into();
    config.web_config.search.mode = WebSearchMode::Single;

    let report = onboarding_report(&config);
    let search = report
        .sections
        .iter()
        .find(|section| section.id == "search")
        .expect("search section");

    assert_eq!(search.status, OnboardingStatus::Configured);
    assert_eq!(search.details["provider"], "duckduckgo");
    assert_eq!(search.details["mode"], "single");
    assert_eq!(
        search.details["managed_providers"][0]["kind"],
        "duck_duck_go"
    );
}

#[test]
fn onboarding_resolves_built_in_default_with_damaged_claude_settings() {
    struct HomeGuard(Option<std::ffi::OsString>);

    impl Drop for HomeGuard {
        fn drop(&mut self) {
            match &self.0 {
                Some(value) => std::env::set_var("HOME", value),
                None => std::env::remove_var("HOME"),
            }
        }
    }

    let config = test_config(None);
    let deepseek = ProviderId::parse("deepseek").unwrap();
    assert!(!config.providers.contains_key(&deepseek));

    let os_home = tempdir().unwrap();
    std::fs::create_dir_all(os_home.path().join(".claude")).unwrap();
    std::fs::write(
        os_home.path().join(".claude/settings.json"),
        r#"{"env": {"CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": true}}"#,
    )
    .unwrap();

    let _env_lock = crate::test_env::lock_env();
    let _home_guard = HomeGuard(std::env::var_os("HOME"));
    std::env::set_var("HOME", os_home.path());

    let draft = OnboardingWizardDraft {
        provider: deepseek,
        credential_profile: "deepseek".into(),
        credential_kind: CredentialKind::ApiKey,
        default_model: ModelRouteRef::parse("deepseek@default/deepseek-chat").unwrap(),
        search: OnboardingSearchSelection::Disabled,
    };
    let summary =
        apply_onboarding_wizard_draft(&config, &draft, Some("test-secret\n".into())).unwrap();
    assert_eq!(summary.provider, "deepseek");
}
