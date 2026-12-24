use super::*;
use holon_config::{ProviderEndpointId, ProviderTransportKind};
#[test]
fn runtime_config_policy_preserves_exact_route_and_explicit_output_limit() {
    let mut config = ProviderRuntimeConfig {
        timeouts: Default::default(),
        id: ProviderId::openai_codex(),
        route_provider: ProviderId::openai_codex(),
        route_endpoint: ProviderEndpointId::default_endpoint(),
        transport: ProviderTransportKind::OpenAiCodexResponses,
        base_url: "https://example.invalid".into(),
        auth: Default::default(),
        headers: Default::default(),
        credential: Some("credential".into()),
        credential_store_path: None,
        codex_home: None,
        originator: None,
        reasoning_effort: None,
        context_management: Default::default(),
        builtin_web_search: None,
    };
    config.route_provider = ProviderId::parse("volcengine").unwrap();
    config.route_endpoint = ProviderEndpointId::parse("plan").unwrap();

    let clamped = openai_model_policy_for_runtime_config(&config, "glm-5.2", 200_000);
    assert_eq!(clamped.runtime_max_output_tokens, 128_000);
    assert_eq!(clamped.reasoning_effort_options, ["low", "medium", "high"]);

    let explicit = openai_model_policy_for_runtime_config(&config, "glm-5.2", 1_024);
    assert_eq!(explicit.runtime_max_output_tokens, 1_024);
}
