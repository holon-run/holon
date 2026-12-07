use super::*;
use holon_config::{
    built_in_provider_registry_with_settings, ProviderEndpointId, ProviderId, ProviderRegistry,
};

fn provider<'a>(providers: &'a ProviderRegistry, id: &str) -> &'a ProviderRuntimeConfig {
    providers
        .get(&ProviderId::parse(id).unwrap())
        .expect("built-in provider entry")
}

#[test]
fn primary_providers_stay_exposed() {
    let config = HolonConfigFile::default();
    let providers = built_in_provider_registry_with_settings(&Default::default()).unwrap();
    assert_eq!(
        provider_exposure(&config, provider(&providers, "tencent-tokenhub")),
        Some(ProviderExposure::Primary)
    );
    assert_eq!(
        provider_exposure(&config, provider(&providers, "github-copilot")),
        Some(ProviderExposure::Primary)
    );
}

#[test]
fn unconfigured_protocol_sub_endpoints_are_not_exposed() {
    let config = HolonConfigFile::default();
    let providers = built_in_provider_registry_with_settings(&Default::default()).unwrap();
    for id in [
        "github-copilot-chat-completions",
        "opencode-go-messages",
        "tencent-tokenhub-messages",
        "tencent-tokenhub-responses",
    ] {
        assert_eq!(
            provider_exposure(&config, provider(&providers, id)),
            None,
            "{id} must stay hidden until the user configures it"
        );
    }
}

#[test]
fn parent_endpoint_entry_exposes_the_sub_endpoint_as_advanced() {
    let mut config = HolonConfigFile::default();
    let providers = built_in_provider_registry_with_settings(&Default::default()).unwrap();
    config
        .providers
        .entry(ProviderId::parse("tencent-tokenhub").expect("valid provider id"))
        .or_default()
        .endpoints
        .insert(
            ProviderEndpointId::parse("messages").expect("valid endpoint"),
            Default::default(),
        );
    assert_eq!(
        provider_exposure(&config, provider(&providers, "tencent-tokenhub-messages")),
        Some(ProviderExposure::Advanced)
    );
}

#[test]
fn legacy_flat_entry_exposes_the_sub_endpoint_as_advanced() {
    let mut config = HolonConfigFile::default();
    let providers = built_in_provider_registry_with_settings(&Default::default()).unwrap();
    config.providers.insert(
        ProviderId::parse("tencent-tokenhub-responses").expect("valid provider id"),
        Default::default(),
    );
    assert_eq!(
        provider_exposure(&config, provider(&providers, "tencent-tokenhub-responses")),
        Some(ProviderExposure::Advanced)
    );
}
