pub(crate) mod support;

use holon_config::{
    CredentialKind, CredentialSource, ModelRouteRef, ProviderAuthConfig, ProviderEndpointId,
    ProviderId, ProviderRuntimeConfig, ProviderTransportKind,
};
use holon_provider::provider::{
    retry::PROVIDER_MAX_RETRIES, AgentProvider, ProviderPromptCapability,
};
use serde_json::{json, Value};
use std::sync::Arc;

use super::{AnthropicProvider, GeminiProvider, OpenAiCodexProvider, OpenAiProvider};
use crate::{catalog, diagnostics, tests::support::TestConfig};

fn build_candidate(
    config: &TestConfig,
    route_ref: &ModelRouteRef,
) -> anyhow::Result<catalog::ProviderCandidate> {
    catalog::build_candidate(&config.into(), route_ref)
}

fn build_provider_from_config(config: &TestConfig) -> anyhow::Result<Arc<dyn AgentProvider>> {
    catalog::build_provider_from_model_chain(&config.into(), &config.provider_chain(), |_| {})
}

fn provider_doctor(config: &TestConfig) -> Value {
    diagnostics::provider_doctor(&config.into(), || Value::Null, || Value::Null)
}

fn route_ref(value: &str) -> ModelRouteRef {
    ModelRouteRef::parse_compatible(value).unwrap()
}

#[test]
fn build_candidate_routes_openai_model_refs() {
    let fixture = TestConfig::new("openai/gpt-5.4", &[], Some("openai-key"), None, false);
    let config = &fixture;
    let model_ref = route_ref("openai/gpt-5.4");
    let candidate = build_candidate(config, &model_ref).unwrap();
    assert_eq!(candidate.model_ref, "openai@default/gpt-5.4");

    let provider = OpenAiProvider::from_config(config, "gpt-5.4").unwrap();
    let _typed: Arc<dyn AgentProvider> = Arc::new(provider);
}

#[test]
fn build_candidate_routes_anthropic_model_refs() {
    let fixture = TestConfig::new(
        "anthropic@default/claude-sonnet-4-6",
        &[],
        None,
        Some("anthropic-token"),
        false,
    );
    let config = &fixture;
    let model_ref = route_ref("anthropic@default/claude-sonnet-4-6");
    let candidate = build_candidate(config, &model_ref).unwrap();
    assert_eq!(candidate.model_ref, "anthropic@default/claude-sonnet-4-6");

    let provider = AnthropicProvider::from_config_with_model(config, "claude-sonnet-4-6").unwrap();
    let _typed: Arc<dyn AgentProvider> = Arc::new(provider);
}

#[test]
fn build_candidate_routes_codex_model_refs() {
    let fixture = TestConfig::new("openai-codex@default/gpt-5.4", &[], None, None, true);
    let config = &fixture;
    let model_ref = route_ref("openai-codex@default/gpt-5.4");
    let candidate = build_candidate(config, &model_ref).unwrap();
    assert_eq!(candidate.model_ref, "openai-codex@default/gpt-5.4");

    let provider = OpenAiCodexProvider::from_config(config, "gpt-5.4").unwrap();
    let _typed: Arc<dyn AgentProvider> = Arc::new(provider);
}

#[test]
fn build_candidate_routes_gemini_model_refs() {
    let mut fixture = TestConfig::new("gemini@default/gemini-3-pro", &[], None, None, false);
    let gemini = fixture.providers.get_mut(&ProviderId::gemini()).unwrap();
    gemini.credential = Some("gemini-key".into());

    let config = &fixture;
    let model_ref = route_ref("gemini/gemini-3-pro");
    let candidate = build_candidate(config, &model_ref).unwrap();
    assert_eq!(candidate.model_ref, "gemini@default/gemini-3-pro");

    let provider_config = config.providers.get(&ProviderId::gemini()).unwrap();
    let provider = GeminiProvider::from_runtime_config(
        provider_config,
        "gemini-3-pro",
        config.runtime_max_output_tokens,
        config.home_dir.path(),
    )
    .unwrap();
    let _typed: Arc<dyn AgentProvider> = Arc::new(provider);
}

#[test]
fn build_candidate_reports_missing_auth_for_each_provider() {
    let openai = TestConfig::new("openai@default/gpt-5.4", &[], None, None, false);
    let openai_err = build_candidate(&openai, &route_ref("openai@default/gpt-5.4"))
        .err()
        .expect("missing OPENAI_API_KEY should fail openai candidate");
    assert!(openai_err.to_string().contains("missing OPENAI_API_KEY"));

    let anthropic = TestConfig::new("anthropic/claude-sonnet-4-6", &[], None, None, false);
    let anthropic_err = build_candidate(&anthropic, &route_ref("anthropic/claude-sonnet-4-6"))
        .err()
        .expect("missing ANTHROPIC_AUTH_TOKEN should fail anthropic candidate");
    assert!(anthropic_err
        .to_string()
        .contains("missing ANTHROPIC_AUTH_TOKEN"));

    let codex = TestConfig::new("openai-codex/gpt-5.4", &[], None, None, false);
    let codex_err = build_candidate(&codex, &route_ref("openai-codex/gpt-5.4"))
        .err()
        .expect("missing Codex auth should fail codex candidate");
    assert!(codex_err
        .to_string()
        .contains("no Holon openai-codex credential profile or usable Codex CLI credentials"));

    let gemini = TestConfig::new("gemini/gemini-3-pro", &[], None, None, false);
    let gemini_err = build_candidate(&gemini, &route_ref("gemini/gemini-3-pro"))
        .err()
        .expect("missing GEMINI_API_KEY should fail gemini candidate");
    assert!(gemini_err.to_string().contains("missing GEMINI_API_KEY"));
}

#[test]
fn build_provider_from_config_uses_effective_fallback_order() {
    let fixture = TestConfig::new(
        "openai-codex/gpt-5.4",
        &["openai/gpt-5.4", "anthropic/claude-sonnet-4-6"],
        None,
        Some("anthropic-token"),
        true,
    );
    let config = &fixture;
    let _provider = build_provider_from_config(config).unwrap();

    let doctor = provider_doctor(config);
    let providers = doctor["providers"].as_array().unwrap();
    assert_eq!(providers[0]["model"], "openai-codex@default/gpt-5.4");
    assert_eq!(providers[0]["availability"]["available"], Value::Bool(true));
    assert_eq!(providers[1]["model"], "openai@default/gpt-5.4");
    assert_eq!(
        providers[1]["availability"]["available"],
        Value::Bool(false)
    );
    assert_eq!(providers[2]["model"], "anthropic@default/claude-sonnet-4-6");
    assert_eq!(providers[2]["availability"]["available"], Value::Bool(true));
}

#[test]
fn build_provider_from_config_fails_when_no_provider_is_available() {
    let fixture = TestConfig::new(
        "openai-codex/gpt-5.4",
        &["openai/gpt-5.4", "anthropic/claude-sonnet-4-6"],
        None,
        None,
        false,
    );
    let err = build_provider_from_config(&fixture)
        .err()
        .expect("missing all provider auth should fail provider build");
    assert!(err
        .to_string()
        .contains("no available providers for configured model chain"));
    assert!(err.to_string().contains("openai-codex@default/gpt-5.4"));
    assert!(err.to_string().contains("openai@default/gpt-5.4"));
    assert!(err
        .to_string()
        .contains("anthropic@default/claude-sonnet-4-6"));
}

#[test]
fn fallback_provider_reports_conservative_prompt_capability_intersection() {
    let fixture = TestConfig::new(
        "openai@default/gpt-5.4",
        &["anthropic@default/claude-sonnet-4-6"],
        Some("sk-test-key"),
        Some("sk-ant-test-token"),
        false,
    );
    let provider = build_provider_from_config(&fixture).unwrap();

    assert_eq!(
        provider.prompt_capabilities(),
        vec![ProviderPromptCapability::FullRequestOnly]
    );
}

#[test]
fn provider_doctor_reports_success_and_failure_paths() {
    let fixture = TestConfig::new(
        "anthropic/claude-sonnet-4-6",
        &["openai/gpt-5.4", "openai-codex/gpt-5.4"],
        None,
        Some("anthropic-token"),
        false,
    );
    let doctor = provider_doctor(&fixture);
    let providers = doctor["providers"].as_array().unwrap();
    assert_eq!(providers.len(), 3);
    assert_eq!(providers[0]["availability"]["available"], Value::Bool(true));
    assert_eq!(
        providers[1]["availability"]["available"],
        Value::Bool(false)
    );
    assert_eq!(
        providers[2]["availability"]["available"],
        Value::Bool(false)
    );
    assert!(providers[1]["availability"]["error"]
        .as_str()
        .unwrap()
        .contains("missing OPENAI_API_KEY"));
    let codex_error = providers[2]["availability"]["error"].as_str().unwrap();
    assert!(codex_error.contains("Codex"));
    assert!(codex_error.contains("credential"));
}

#[test]
fn provider_doctor_reports_when_provider_fallback_is_disabled() {
    let mut fixture = TestConfig::new(
        "anthropic/claude-sonnet-4-6",
        &["openai/gpt-5.4", "openai-codex/gpt-5.4"],
        Some("openai-key"),
        Some("anthropic-token"),
        true,
    );
    fixture.stored_config.runtime.disable_provider_fallback = Some(true);
    fixture.disable_provider_fallback = true;

    let doctor = provider_doctor(&fixture);
    assert_eq!(doctor["disable_provider_fallback"], Value::Bool(true));
    let providers = doctor["providers"].as_array().unwrap();
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0]["model"], "anthropic@default/claude-sonnet-4-6");
}

#[test]
fn provider_doctor_reports_codex_as_available_when_credentials_exist() {
    let fixture = TestConfig::new("openai-codex@default/gpt-5.4", &[], None, None, true);
    let doctor = provider_doctor(&fixture);
    assert_eq!(
        doctor["retry_policy"]["max_retries_per_provider"],
        Value::from(PROVIDER_MAX_RETRIES as u64)
    );
    let provider = doctor["providers"].as_array().unwrap().first().unwrap();
    assert_eq!(provider["provider"], "openai-codex");
    assert_eq!(provider["availability"]["available"], Value::Bool(true));
    assert_eq!(
        provider["availability"]["credential"]["account_id"],
        Value::String("acct_test".to_string())
    );
}

#[test]
fn provider_doctor_reports_codex_credential_errors_separately() {
    let fixture = TestConfig::new("openai-codex/gpt-5.4", &[], None, None, false);
    let doctor = provider_doctor(&fixture);
    let provider = doctor["providers"].as_array().unwrap().first().unwrap();
    assert_eq!(provider["availability"]["available"], Value::Bool(false));
    assert!(!provider["availability"]["credential_error"]
        .as_str()
        .unwrap()
        .is_empty());
}

#[test]
fn build_provider_from_config_preserves_order_of_unique_models() {
    let fixture = TestConfig::new(
        "anthropic/claude-sonnet-4-6",
        &[
            "openai/gpt-5.4",
            "anthropic/claude-sonnet-4-6",
            "openai-codex/gpt-5.4",
        ],
        Some("openai-key"),
        Some("anthropic-token"),
        true,
    );
    let provider = build_provider_from_config(&fixture).unwrap();
    let refs = provider.configured_model_refs();
    assert_eq!(
        refs.as_slice(),
        &[
            "anthropic@default/claude-sonnet-4-6",
            "openai@default/gpt-5.4",
            "openai-codex@default/gpt-5.4"
        ]
    );
}

#[test]
fn fallback_provider_selects_requested_recovery_lineage() {
    let fixture = TestConfig::new(
        "anthropic/claude-sonnet-4-6",
        &["openai/gpt-5.4", "openai-codex/gpt-5.4"],
        Some("openai-key"),
        Some("anthropic-token"),
        true,
    );
    let provider = build_provider_from_config(&fixture).unwrap();
    let recovery = provider
        .select_model_lineage(&route_ref("openai/gpt-5.4"))
        .expect("fallback provider should select the requested lineage");

    assert_eq!(
        recovery.configured_model_refs(),
        vec!["openai@default/gpt-5.4", "openai-codex@default/gpt-5.4"]
    );
}

#[test]
fn build_provider_from_config_skips_unavailable_models_and_continues() {
    let fixture = TestConfig::new(
        "anthropic@default/claude-sonnet-4-6",
        &[
            "openai@default/gpt-5.4",
            "anthropic@default/claude-sonnet-4-6",
        ],
        None,
        Some("anthropic-token"),
        false,
    );
    let provider = build_provider_from_config(&fixture).unwrap();
    let refs = provider.configured_model_refs();
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0], "anthropic@default/claude-sonnet-4-6");
}

#[test]
fn build_provider_from_config_fails_on_unavailable_primary_when_fallback_disabled() {
    let mut fixture = TestConfig::new(
        "openai@default/gpt-5.4",
        &["anthropic@default/claude-sonnet-4-6"],
        None,
        Some("anthropic-token"),
        false,
    );
    fixture.stored_config.runtime.disable_provider_fallback = Some(true);
    fixture.disable_provider_fallback = true;

    let err = build_provider_from_config(&fixture)
        .err()
        .expect("deterministic mode should fail on unavailable primary provider");
    assert!(err
        .to_string()
        .contains("no available providers for configured model chain"));
    assert!(err.to_string().contains("openai@default/gpt-5.4"));
    assert!(!err
        .to_string()
        .contains("anthropic@default/claude-sonnet-4-6"));
}

#[test]
fn build_provider_from_config_fails_when_all_models_unavailable() {
    let fixture = TestConfig::new(
        "openai@default/gpt-5.4",
        &[
            "anthropic@default/claude-sonnet-4-6",
            "openai-codex@default/gpt-5.4",
        ],
        None,
        None,
        false,
    );
    let err = build_provider_from_config(&fixture)
        .err()
        .expect("should fail when all providers unavailable");
    assert!(err.to_string().contains("no available providers"));
    assert!(err.to_string().contains("openai@default/gpt-5.4"));
    assert!(err
        .to_string()
        .contains("anthropic@default/claude-sonnet-4-6"));
    assert!(err.to_string().contains("openai-codex@default/gpt-5.4"));
}

#[test]
fn build_provider_from_config_uses_custom_openai_responses_provider() {
    let mut fixture = TestConfig::new("openrouter@default/custom-model", &[], None, None, false);
    let provider_id = ProviderId::parse("openrouter").unwrap();
    fixture.providers.insert(
        provider_id.clone(),
        ProviderRuntimeConfig {
            headers: Default::default(),
            id: provider_id.clone(),
            route_provider: provider_id,
            route_endpoint: ProviderEndpointId::default_endpoint(),
            transport: ProviderTransportKind::OpenAiResponses,
            base_url: "https://openrouter.example/v1".into(),
            auth: ProviderAuthConfig {
                source: CredentialSource::Env,
                kind: CredentialKind::ApiKey,
                env: Some("OPENROUTER_API_KEY".into()),
                profile: None,
                external: None,
                client_id: None,
            },
            credential: Some("openrouter-key".into()),
            credential_store_path: None,
            codex_home: None,
            originator: None,
            reasoning_effort: None,
            context_management: Default::default(),
            builtin_web_search: None,
        },
    );

    let provider = build_provider_from_config(&fixture).unwrap();
    assert_eq!(
        provider.configured_model_refs(),
        vec!["openrouter@default/custom-model"]
    );

    let doctor = provider_doctor(&fixture);
    let provider_status = &doctor["providers"].as_array().unwrap()[0];
    assert_eq!(provider_status["provider"], "openrouter");
    assert_eq!(provider_status["settings"]["transport"], "openai_responses");
    assert_eq!(provider_status["settings"]["auth"]["source"], "env");
    assert_eq!(provider_status["settings"]["auth"]["kind"], "api_key");
    assert_eq!(
        provider_status["settings"]["auth"]["credential_configured"],
        true
    );
}

#[test]
fn build_candidate_accepts_openai_responses_without_auth() {
    let mut fixture = TestConfig::new("local-openai/custom-model", &[], None, None, false);
    let provider_id = ProviderId::parse("local-openai").unwrap();
    fixture.providers.insert(
        provider_id.clone(),
        ProviderRuntimeConfig {
            headers: Default::default(),
            id: provider_id.clone(),
            route_provider: provider_id,
            route_endpoint: ProviderEndpointId::default_endpoint(),
            transport: ProviderTransportKind::OpenAiResponses,
            base_url: "http://127.0.0.1:8080/v1".into(),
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

    let candidate = build_candidate(&fixture, &route_ref("local-openai/custom-model")).unwrap();

    assert_eq!(candidate.model_ref, "local-openai@default/custom-model");
    assert_eq!(candidate.provider_name, "local-openai");
}

#[test]
fn build_candidate_handles_multiple_openai_models() {
    let fixture = TestConfig::new(
        "openai@default/gpt-5.4",
        &[],
        Some("openai-key"),
        None,
        false,
    );
    let config = &fixture;

    let gpt54 = build_candidate(config, &route_ref("openai@default/gpt-5.4")).unwrap();
    let gpt53 = build_candidate(config, &route_ref("openai@default/gpt-5.3")).unwrap();

    assert_eq!(gpt54.model_ref, "openai@default/gpt-5.4");
    assert_eq!(gpt53.model_ref, "openai@default/gpt-5.3");
    assert_eq!(gpt54.provider_name, "openai");
    assert_eq!(gpt53.provider_name, "openai");
}

#[test]
fn build_candidate_handles_multiple_anthropic_models() {
    let fixture = TestConfig::new(
        "anthropic@default/claude-sonnet-4-6",
        &[],
        None,
        Some("anthropic-token"),
        false,
    );
    let config = &fixture;

    let sonnet = build_candidate(config, &route_ref("anthropic/claude-sonnet-4-6")).unwrap();
    let haiku = build_candidate(config, &route_ref("anthropic/claude-haiku-4-5")).unwrap();

    assert_eq!(sonnet.model_ref, "anthropic@default/claude-sonnet-4-6");
    assert_eq!(haiku.model_ref, "anthropic@default/claude-haiku-4-5");
    assert_eq!(sonnet.provider_name, "anthropic");
    assert_eq!(haiku.provider_name, "anthropic");
}

#[test]
fn provider_doctor_includes_partial_availability_in_chain() {
    let fixture = TestConfig::new(
        "anthropic@default/claude-sonnet-4-6",
        &["openai@default/gpt-5.4", "openai-codex@default/gpt-5.4"],
        None,
        Some("anthropic-token"),
        false,
    );
    let doctor = provider_doctor(&fixture);
    let providers = doctor["providers"].as_array().unwrap();
    assert_eq!(providers.len(), 3);

    // Default model should be available
    assert_eq!(providers[0]["model"], "anthropic@default/claude-sonnet-4-6");
    assert_eq!(providers[0]["availability"]["available"], Value::Bool(true));

    // Fallbacks should be unavailable
    assert_eq!(providers[1]["model"], "openai@default/gpt-5.4");
    assert_eq!(
        providers[1]["availability"]["available"],
        Value::Bool(false)
    );

    assert_eq!(providers[2]["model"], "openai-codex@default/gpt-5.4");
    assert_eq!(
        providers[2]["availability"]["available"],
        Value::Bool(false)
    );
}

#[test]
fn build_candidate_reports_empty_api_key_as_missing() {
    let mut fixture = TestConfig::new("openai/gpt-5.4", &[], Some(""), None, false);
    fixture
        .providers
        .get_mut(&ProviderId::openai())
        .unwrap()
        .credential = Some("".to_string());
    let err = build_candidate(&fixture, &route_ref("openai/gpt-5.4"))
        .err()
        .expect("empty API key should fail");
    assert!(err.to_string().contains("missing OPENAI_API_KEY"));
}

#[test]
fn build_candidate_reports_whitespace_api_key_as_missing() {
    let mut fixture = TestConfig::new("openai/gpt-5.4", &[], Some("   "), None, false);
    fixture
        .providers
        .get_mut(&ProviderId::openai())
        .unwrap()
        .credential = Some("   ".to_string());
    let err = build_candidate(&fixture, &route_ref("openai/gpt-5.4"))
        .err()
        .expect("whitespace API key should fail");
    assert!(err.to_string().contains("missing OPENAI_API_KEY"));
}

#[test]
fn build_candidate_requires_at_least_one_available_provider_in_chain() {
    let fixture = TestConfig::new(
        "openai/gpt-5.4",
        &["anthropic/claude-sonnet-4-6", "openai-codex/gpt-5.4"],
        None,
        None,
        false,
    );
    let err = build_provider_from_config(&fixture)
        .err()
        .expect("should fail with no available providers");
    assert!(err.to_string().contains("no available providers"));
}

#[test]
fn build_candidate_succeeds_with_valid_codex_auth() {
    let fixture = TestConfig::new("openai-codex/gpt-5.4", &[], None, None, true);
    let candidate = build_candidate(&fixture, &route_ref("openai-codex/gpt-5.4")).unwrap();
    assert_eq!(candidate.model_ref, "openai-codex@default/gpt-5.4");
    assert_eq!(candidate.provider_name, "openai-codex");
}

#[test]
fn provider_doctor_distinguishes_auth_from_other_errors() {
    let fixture = TestConfig::new("openai@default/gpt-5.4", &[], None, None, false);
    let doctor = provider_doctor(&fixture);
    let providers = doctor["providers"].as_array().unwrap();
    let provider = &providers[0];

    // Missing auth should be reported distinctly
    assert_eq!(provider["availability"]["available"], Value::Bool(false));
    assert!(provider["availability"]["error"]
        .as_str()
        .unwrap()
        .contains("missing OPENAI_API_KEY"));
    // Note: Config-level auth errors are classified as "unknown" since they
    // don't go through the transport error classification layer
    assert_eq!(
        provider["availability"]["failure_kind"],
        Value::String("unknown".to_string())
    );
    assert_eq!(
        provider["availability"]["disposition"],
        Value::String("fail_fast".to_string())
    );
}

#[test]
fn build_candidate_fails_when_openai_env_auth_missing() {
    let fixture = TestConfig::new("openai/gpt-5.4", &[], None, None, false);
    let err = build_candidate(&fixture, &route_ref("openai/gpt-5.4"))
        .err()
        .expect("missing env auth should fail");
    assert!(err.to_string().contains("missing OPENAI_API_KEY"));
}

#[test]
fn build_candidate_fails_when_anthropic_env_auth_missing() {
    let fixture = TestConfig::new("anthropic/claude-sonnet-4-6", &[], None, None, false);
    let err = build_candidate(&fixture, &route_ref("anthropic/claude-sonnet-4-6"))
        .err()
        .expect("missing env auth should fail");
    assert!(err.to_string().contains("missing ANTHROPIC_AUTH_TOKEN"));
}

#[test]
fn build_candidate_fails_when_codex_external_cli_auth_missing() {
    let fixture = TestConfig::new("openai-codex/gpt-5.4", &[], None, None, false);
    let err = build_candidate(&fixture, &route_ref("openai-codex/gpt-5.4"))
        .err()
        .expect("missing external CLI auth should fail");
    assert!(err
        .to_string()
        .contains("no Holon openai-codex credential profile or usable Codex CLI credentials"));
}

#[test]
fn build_candidate_succeeds_with_openai_env_auth() {
    let fixture = TestConfig::new("openai/gpt-5.4", &[], Some("sk-test-key"), None, false);
    let candidate = build_candidate(&fixture, &route_ref("openai/gpt-5.4"))
        .expect("valid env auth should succeed");
    assert_eq!(candidate.model_ref, "openai@default/gpt-5.4");
    assert_eq!(candidate.provider_name, "openai");
}

#[test]
fn build_candidate_succeeds_with_anthropic_env_auth() {
    let fixture = TestConfig::new(
        "anthropic@default/claude-sonnet-4-6",
        &[],
        None,
        Some("sk-ant-test-token"),
        false,
    );
    let candidate = build_candidate(&fixture, &route_ref("anthropic@default/claude-sonnet-4-6"))
        .expect("valid env auth should succeed");
    assert_eq!(candidate.model_ref, "anthropic@default/claude-sonnet-4-6");
    assert_eq!(candidate.provider_name, "anthropic");
}

#[test]
fn provider_doctor_reports_missing_openai_env_auth() {
    let fixture = TestConfig::new("openai@default/gpt-5.4", &[], None, None, false);
    let doctor = provider_doctor(&fixture);
    let providers = doctor["providers"].as_array().unwrap();
    let openai_provider = providers
        .iter()
        .find(|p| p["provider"] == "openai")
        .expect("should have openai provider");

    assert_eq!(
        openai_provider["availability"]["available"],
        Value::Bool(false)
    );
    assert!(openai_provider["availability"]["error"]
        .as_str()
        .unwrap()
        .contains("missing OPENAI_API_KEY"));
}

#[test]
fn provider_doctor_reports_missing_anthropic_env_auth() {
    let fixture = TestConfig::new("anthropic/claude-sonnet-4-6", &[], None, None, false);
    let doctor = provider_doctor(&fixture);
    let providers = doctor["providers"].as_array().unwrap();
    let anthropic_provider = providers
        .iter()
        .find(|p| p["provider"] == "anthropic")
        .expect("should have anthropic provider");

    assert_eq!(
        anthropic_provider["availability"]["available"],
        Value::Bool(false)
    );
    assert!(anthropic_provider["availability"]["error"]
        .as_str()
        .unwrap()
        .contains("missing ANTHROPIC_AUTH_TOKEN"));
}

#[test]
fn provider_doctor_reports_missing_codex_external_cli_auth() {
    let fixture = TestConfig::new("openai-codex/gpt-5.4", &[], None, None, false);
    let doctor = provider_doctor(&fixture);
    let providers = doctor["providers"].as_array().unwrap();
    let codex_provider = providers
        .iter()
        .find(|p| p["provider"] == "openai-codex")
        .expect("should have codex provider");

    assert_eq!(
        codex_provider["availability"]["available"],
        Value::Bool(false)
    );
    let codex_error = codex_provider["availability"]["error"].as_str().unwrap();
    assert!(codex_error.contains("Codex"));
    assert!(codex_error.contains("credential"));
}

#[test]
fn provider_doctor_reports_valid_openai_env_auth() {
    let fixture = TestConfig::new("openai/gpt-5.4", &[], Some("sk-test-key"), None, false);
    let doctor = provider_doctor(&fixture);
    let providers = doctor["providers"].as_array().unwrap();
    let openai_provider = providers
        .iter()
        .find(|p| p["provider"] == "openai")
        .expect("should have openai provider");

    assert_eq!(
        openai_provider["availability"]["available"],
        Value::Bool(true)
    );
    assert_eq!(
        openai_provider["availability"]["prompt_capabilities"],
        json!([
            "full_request_only",
            "prompt_cache_key",
            "incremental_responses"
        ])
    );
}

#[test]
fn provider_doctor_reports_valid_anthropic_env_auth() {
    let fixture = TestConfig::new(
        "anthropic/claude-sonnet-4-6",
        &[],
        None,
        Some("sk-ant-test-token"),
        false,
    );
    let doctor = provider_doctor(&fixture);
    let providers = doctor["providers"].as_array().unwrap();
    let anthropic_provider = providers
        .iter()
        .find(|p| p["provider"] == "anthropic")
        .expect("should have anthropic provider");

    assert_eq!(
        anthropic_provider["availability"]["available"],
        Value::Bool(true)
    );
    assert_eq!(
        anthropic_provider["availability"]["prompt_capabilities"],
        json!(["full_request_only", "prompt_cache_blocks"])
    );
}

#[test]
fn provider_doctor_reports_anthropic_context_management_when_enabled() {
    let mut fixture = TestConfig::new(
        "anthropic/claude-sonnet-4-6",
        &[],
        None,
        Some("sk-ant-test-token"),
        false,
    );
    fixture
        .providers
        .get_mut(&ProviderId::anthropic())
        .unwrap()
        .context_management
        .enabled = true;
    let doctor = provider_doctor(&fixture);
    let providers = doctor["providers"].as_array().unwrap();
    let anthropic_provider = providers
        .iter()
        .find(|p| p["provider"] == "anthropic")
        .expect("should have anthropic provider");

    assert_eq!(
        anthropic_provider["availability"]["prompt_capabilities"],
        json!([
            "full_request_only",
            "prompt_cache_blocks",
            "context_management"
        ])
    );
}

#[test]
fn provider_doctor_reports_valid_codex_external_cli_auth() {
    let fixture = TestConfig::new("openai-codex/gpt-5.4", &[], None, None, true);
    let doctor = provider_doctor(&fixture);
    let providers = doctor["providers"].as_array().unwrap();
    let codex_provider = providers
        .iter()
        .find(|p| p["provider"] == "openai-codex")
        .expect("should have codex provider");

    assert_eq!(
        codex_provider["availability"]["available"],
        Value::Bool(true)
    );
}
