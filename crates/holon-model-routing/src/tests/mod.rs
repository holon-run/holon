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
fn build_candidate_routes_model_refs_for_each_provider() {
    struct RouteCase {
        case: &'static str,
        default_model: &'static str,
        openai_key: Option<&'static str>,
        anthropic_token: Option<&'static str>,
        codex_cli_auth: bool,
        routes: &'static [(&'static str, &'static str, &'static str)],
    }

    let cases = [
        RouteCase {
            case: "openai",
            default_model: "openai@default/gpt-5.4",
            openai_key: Some("openai-key"),
            anthropic_token: None,
            codex_cli_auth: false,
            routes: &[
                ("openai/gpt-5.4", "openai@default/gpt-5.4", "openai"),
                ("openai/gpt-5.3", "openai@default/gpt-5.3", "openai"),
            ],
        },
        RouteCase {
            case: "anthropic",
            default_model: "anthropic@default/claude-sonnet-4-6",
            openai_key: None,
            anthropic_token: Some("anthropic-token"),
            codex_cli_auth: false,
            routes: &[
                (
                    "anthropic/claude-sonnet-4-6",
                    "anthropic@default/claude-sonnet-4-6",
                    "anthropic",
                ),
                (
                    "anthropic/claude-haiku-4-5",
                    "anthropic@default/claude-haiku-4-5",
                    "anthropic",
                ),
            ],
        },
        RouteCase {
            case: "codex",
            default_model: "openai-codex@default/gpt-5.4",
            openai_key: None,
            anthropic_token: None,
            codex_cli_auth: true,
            routes: &[(
                "openai-codex/gpt-5.4",
                "openai-codex@default/gpt-5.4",
                "openai-codex",
            )],
        },
        RouteCase {
            case: "gemini",
            default_model: "gemini@default/gemini-3-pro",
            openai_key: None,
            anthropic_token: None,
            codex_cli_auth: false,
            routes: &[(
                "gemini/gemini-3-pro",
                "gemini@default/gemini-3-pro",
                "gemini",
            )],
        },
    ];

    for RouteCase {
        case,
        default_model,
        openai_key,
        anthropic_token,
        codex_cli_auth,
        routes,
    } in cases
    {
        let mut fixture = TestConfig::new(
            default_model,
            &[],
            openai_key,
            anthropic_token,
            codex_cli_auth,
        );
        if case == "gemini" {
            fixture
                .providers
                .get_mut(&ProviderId::gemini())
                .unwrap()
                .credential = Some("gemini-key".into());
        }
        let config = &fixture;

        for (route, expected_model_ref, expected_provider) in routes {
            let candidate = build_candidate(config, &route_ref(route)).unwrap_or_else(|err| {
                panic!("case={}: routing {route} should succeed: {err}", case)
            });
            assert_eq!(
                candidate.model_ref, *expected_model_ref,
                "case={}: model_ref",
                case
            );
            assert_eq!(
                candidate.provider_name, *expected_provider,
                "case={}: provider_name",
                case
            );
        }

        // The candidate must also be constructible as its direct transport.
        let _typed: Arc<dyn AgentProvider> = match case {
            "openai" => Arc::new(OpenAiProvider::from_config(config, "gpt-5.4").unwrap()),
            "anthropic" => Arc::new(
                AnthropicProvider::from_config_with_model(config, "claude-sonnet-4-6").unwrap(),
            ),
            "codex" => Arc::new(OpenAiCodexProvider::from_config(config, "gpt-5.4").unwrap()),
            _ => {
                let provider_config = config.providers.get(&ProviderId::gemini()).unwrap();
                Arc::new(
                    GeminiProvider::from_runtime_config(
                        provider_config,
                        "gemini-3-pro",
                        config.runtime_max_output_tokens,
                        config.home_dir.path(),
                    )
                    .unwrap(),
                )
            }
        };
    }
}

#[test]
fn build_candidate_propagates_resolved_image_input_from_route_capabilities() {
    let fixture = TestConfig::new(
        "openai@default/gpt-5.3",
        &[],
        Some("openai-key"),
        None,
        false,
    );
    let config = &fixture;

    for (route, expected) in [("openai/gpt-5.3", true), ("openai/gpt-image-2", false)] {
        let candidate = build_candidate(config, &route_ref(route))
            .unwrap_or_else(|err| panic!("routing {route} should succeed: {err}"));
        assert_eq!(
            candidate.resolved_image_input, expected,
            "route={route}: resolved_image_input"
        );
    }
}

#[test]
fn build_candidate_reports_missing_auth_for_each_provider() {
    struct MissingAuthCase {
        case: &'static str,
        default_model: &'static str,
        route: &'static str,
        openai_key: Option<&'static str>,
        anthropic_token: Option<&'static str>,
        blank_openai_credential: Option<&'static str>,
        expected_error: &'static str,
    }

    let cases = [
        MissingAuthCase {
            case: "openai",
            default_model: "openai@default/gpt-5.4",
            route: "openai@default/gpt-5.4",
            openai_key: None,
            anthropic_token: None,
            blank_openai_credential: None,
            expected_error: "missing OPENAI_API_KEY",
        },
        MissingAuthCase {
            case: "anthropic",
            default_model: "anthropic/claude-sonnet-4-6",
            route: "anthropic/claude-sonnet-4-6",
            openai_key: None,
            anthropic_token: None,
            blank_openai_credential: None,
            expected_error: "missing ANTHROPIC_AUTH_TOKEN",
        },
        MissingAuthCase {
            case: "codex",
            default_model: "openai-codex/gpt-5.4",
            route: "openai-codex/gpt-5.4",
            openai_key: None,
            anthropic_token: None,
            blank_openai_credential: None,
            expected_error:
                "no Holon openai-codex credential profile or usable Codex CLI credentials",
        },
        MissingAuthCase {
            case: "gemini",
            default_model: "gemini/gemini-3-pro",
            route: "gemini/gemini-3-pro",
            openai_key: None,
            anthropic_token: None,
            blank_openai_credential: None,
            expected_error: "missing GEMINI_API_KEY",
        },
        MissingAuthCase {
            case: "openai_empty_key",
            default_model: "openai/gpt-5.4",
            route: "openai/gpt-5.4",
            openai_key: Some(""),
            anthropic_token: None,
            blank_openai_credential: Some(""),
            expected_error: "missing OPENAI_API_KEY",
        },
        MissingAuthCase {
            case: "openai_whitespace_key",
            default_model: "openai/gpt-5.4",
            route: "openai/gpt-5.4",
            openai_key: Some("   "),
            anthropic_token: None,
            blank_openai_credential: Some("   "),
            expected_error: "missing OPENAI_API_KEY",
        },
    ];

    for MissingAuthCase {
        case,
        default_model,
        route,
        openai_key,
        anthropic_token,
        blank_openai_credential,
        expected_error,
    } in cases
    {
        let mut fixture = TestConfig::new(default_model, &[], openai_key, anthropic_token, false);
        if let Some(blank) = blank_openai_credential {
            fixture
                .providers
                .get_mut(&ProviderId::openai())
                .unwrap()
                .credential = Some(blank.to_string());
        }
        let err = build_candidate(&fixture, &route_ref(route))
            .err()
            .unwrap_or_else(|| panic!("case={case}: missing auth should fail"));
        assert!(
            err.to_string().contains(expected_error),
            "case={case}: unexpected error: {err}"
        );
    }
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
    let provider = build_provider_from_config(config).unwrap();

    // The effective chain skips the unavailable middle model and keeps order.
    assert_eq!(
        provider.configured_model_refs().as_slice(),
        &[
            "openai-codex@default/gpt-5.4",
            "anthropic@default/claude-sonnet-4-6"
        ]
    );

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
fn provider_doctor_distinguishes_missing_auth_and_credential_errors() {
    struct DoctorAuthCase {
        case: &'static str,
        default_model: &'static str,
        provider_name: &'static str,
        expected_error: Option<&'static str>,
        expected_failure_kind: Option<&'static str>,
        expected_disposition: Option<&'static str>,
        expects_credential_error: bool,
    }

    let cases = [
        DoctorAuthCase {
            case: "openai",
            default_model: "openai@default/gpt-5.4",
            provider_name: "openai",
            expected_error: Some("missing OPENAI_API_KEY"),
            // Config-level auth errors are classified as "unknown" since they
            // don't go through the transport error classification layer.
            expected_failure_kind: Some("unknown"),
            expected_disposition: Some("fail_fast"),
            expects_credential_error: false,
        },
        DoctorAuthCase {
            case: "anthropic",
            default_model: "anthropic/claude-sonnet-4-6",
            provider_name: "anthropic",
            expected_error: Some("missing ANTHROPIC_AUTH_TOKEN"),
            expected_failure_kind: None,
            expected_disposition: None,
            expects_credential_error: false,
        },
        DoctorAuthCase {
            case: "codex",
            default_model: "openai-codex/gpt-5.4",
            provider_name: "openai-codex",
            expected_error: Some("credential"),
            expected_failure_kind: None,
            expected_disposition: None,
            expects_credential_error: true,
        },
    ];

    for DoctorAuthCase {
        case,
        default_model,
        provider_name,
        expected_error,
        expected_failure_kind,
        expected_disposition,
        expects_credential_error,
    } in cases
    {
        let fixture = TestConfig::new(default_model, &[], None, None, false);
        let doctor = provider_doctor(&fixture);
        let provider = doctor["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["provider"] == provider_name)
            .unwrap_or_else(|| panic!("case={}: provider entry missing", case));

        assert_eq!(
            provider["availability"]["available"],
            Value::Bool(false),
            "case={case}: availability"
        );
        if let Some(expected_error) = expected_error {
            let error = provider["availability"]["error"].as_str().unwrap();
            assert!(
                error.contains(expected_error),
                "case={case}: unexpected error: {error}"
            );
        }
        if let Some(kind) = expected_failure_kind {
            assert_eq!(
                provider["availability"]["failure_kind"],
                Value::String(kind.to_string()),
                "case={case}: failure_kind"
            );
        }
        if let Some(disposition) = expected_disposition {
            assert_eq!(
                provider["availability"]["disposition"],
                Value::String(disposition.to_string()),
                "case={case}: disposition"
            );
        }
        if expects_credential_error {
            assert!(
                !provider["availability"]["credential_error"]
                    .as_str()
                    .unwrap()
                    .is_empty(),
                "case={case}: credential_error should be reported separately"
            );
        }
    }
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
fn build_provider_from_config_uses_custom_openai_responses_provider() {
    let mut fixture = TestConfig::new("openrouter@default/custom-model", &[], None, None, false);
    let provider_id = ProviderId::parse("openrouter").unwrap();
    fixture.providers.insert(
        provider_id.clone(),
        ProviderRuntimeConfig {
            timeouts: Default::default(),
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
            timeouts: Default::default(),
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
fn provider_doctor_reports_prompt_capabilities_per_provider() {
    struct CapabilityCase {
        case: &'static str,
        default_model: &'static str,
        openai_key: Option<&'static str>,
        anthropic_token: Option<&'static str>,
        enable_anthropic_context_management: bool,
        provider_name: &'static str,
        expected_capabilities: Value,
    }

    let cases = [
        CapabilityCase {
            case: "openai_valid",
            default_model: "openai/gpt-5.4",
            openai_key: Some("sk-test-key"),
            anthropic_token: None,
            enable_anthropic_context_management: false,
            provider_name: "openai",
            expected_capabilities: json!([
                "full_request_only",
                "prompt_cache_key",
                "incremental_responses"
            ]),
        },
        CapabilityCase {
            case: "anthropic_valid",
            default_model: "anthropic/claude-sonnet-4-6",
            openai_key: None,
            anthropic_token: Some("sk-ant-test-token"),
            enable_anthropic_context_management: false,
            provider_name: "anthropic",
            expected_capabilities: json!(["full_request_only", "prompt_cache_blocks"]),
        },
        CapabilityCase {
            case: "anthropic_context_management",
            default_model: "anthropic/claude-sonnet-4-6",
            openai_key: None,
            anthropic_token: Some("sk-ant-test-token"),
            enable_anthropic_context_management: true,
            provider_name: "anthropic",
            expected_capabilities: json!([
                "full_request_only",
                "prompt_cache_blocks",
                "context_management"
            ]),
        },
    ];

    for CapabilityCase {
        case,
        default_model,
        openai_key,
        anthropic_token,
        enable_anthropic_context_management,
        provider_name,
        expected_capabilities,
    } in cases
    {
        let mut fixture = TestConfig::new(default_model, &[], openai_key, anthropic_token, false);
        if enable_anthropic_context_management {
            fixture
                .providers
                .get_mut(&ProviderId::anthropic())
                .unwrap()
                .context_management
                .enabled = true;
        }
        let doctor = provider_doctor(&fixture);
        let provider = doctor["providers"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["provider"] == provider_name)
            .unwrap_or_else(|| panic!("case={}: provider entry missing", case));

        assert_eq!(
            provider["availability"]["available"],
            Value::Bool(true),
            "case={case}: availability"
        );
        assert_eq!(
            provider["availability"]["prompt_capabilities"], expected_capabilities,
            "case={case}: prompt_capabilities"
        );
    }
}
