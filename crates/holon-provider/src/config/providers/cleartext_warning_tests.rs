use super::*;

fn magpie_runtime(base_url: &str, credential: Option<&str>) -> ProviderRuntimeConfig {
    ProviderRuntimeConfig {
        timeouts: Default::default(),
        headers: Default::default(),
        id: ProviderId::parse("magpie").unwrap(),
        route_provider: ProviderId::parse("magpie").unwrap(),
        route_endpoint: ProviderEndpointId::default_endpoint(),
        transport: ProviderTransportKind::AnthropicMessages,
        base_url: base_url.into(),
        auth: ProviderAuthConfig {
            source: CredentialSource::Env,
            kind: CredentialKind::ApiKey,
            env: Some("MAGPIE_API_KEY".into()),
            profile: None,
            external: None,
            client_id: None,
        },
        credential: credential.map(|value| value.into()),
        credential_store_path: None,
        codex_home: None,
        originator: None,
        reasoning_effort: None,
        context_management: Default::default(),
        builtin_web_search: None,
    }
}

#[test]
fn magpie_remote_cleartext_warns_only_without_configured_credential() {
    // magpie declares an optional key: without a resolved credential the
    // remote cleartext warning must still fire; with one it must not.
    let unconfigured = magpie_runtime("http://192.168.1.5:3425", None);
    assert!(unconfigured
        .unauthenticated_cleartext_remote_warning()
        .is_some());

    let configured = magpie_runtime("http://192.168.1.5:3425", Some("gateway-key"));
    assert!(configured
        .unauthenticated_cleartext_remote_warning()
        .is_none());
}
