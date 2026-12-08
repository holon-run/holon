use std::collections::{HashMap, HashSet};

use super::*;
use holon_config::{built_in_provider_registry_with_settings, ProviderEndpointId, ProviderId};
use holon_domain::model_values::{
    provider_definitions, ProviderCatalogPolicy, ProviderMaterializer,
};

#[test]
fn transport_definitions_are_complete_and_unique() {
    let expected = [
        ProviderTransportKind::OpenAiCodexResponses,
        ProviderTransportKind::OpenAiResponses,
        ProviderTransportKind::OpenAiChatCompletions,
        ProviderTransportKind::AnthropicMessages,
        ProviderTransportKind::GeminiGenerateContent,
        ProviderTransportKind::AiEvaluationModel,
    ];
    let definitions = provider_transport_definitions();
    assert_eq!(definitions.len(), expected.len());

    let mut kinds = Vec::new();
    let mut wire_names = HashSet::new();
    for definition in definitions {
        assert!(!kinds.contains(&definition.kind));
        kinds.push(definition.kind);
        assert!(wire_names.insert(definition.kind.as_str()));
        assert!(!definition.kind.as_str().is_empty());
    }
    for kind in expected {
        assert_eq!(provider_transport_definition(kind).kind, kind);
    }
}

#[test]
fn provider_definitions_are_unique_and_materialize_registered_endpoints() {
    let definitions = provider_definitions();
    let mut legacy_providers = HashSet::new();
    let mut canonical_routes = HashSet::new();
    let mut catalog_registrations = HashSet::new();
    for definition in definitions {
        assert!(legacy_providers.insert(definition.legacy_provider));
        if definition.materializer != ProviderMaterializer::AliasOnly {
            assert!(
                canonical_routes.insert((definition.route_provider, definition.route_endpoint,))
            );
        }
        assert!(provider_transport_definitions()
            .iter()
            .any(|transport| transport.kind == definition.transport));
        if definition.discovery.is_some() {
            assert_ne!(definition.catalog_policy, ProviderCatalogPolicy::StaticOnly);
        }
        if let Some(registration) = definition.catalog_registration {
            assert!(catalog_registrations.insert(registration));
        }
    }
    assert_eq!(catalog_registrations.len(), 10);

    let registry = built_in_provider_registry_with_settings(&HashMap::new()).unwrap();
    let materialized = definitions
        .iter()
        .filter(|definition| definition.materializer != ProviderMaterializer::AliasOnly)
        .collect::<Vec<_>>();
    assert_eq!(registry.len(), materialized.len());
    for definition in materialized {
        let id = ProviderId::parse(definition.legacy_provider).unwrap();
        let runtime = registry.get(&id).unwrap();
        assert_eq!(
            runtime.route_provider,
            ProviderId::parse(definition.route_provider).unwrap()
        );
        assert_eq!(
            runtime.route_endpoint,
            ProviderEndpointId::parse(definition.route_endpoint).unwrap()
        );
        assert_eq!(runtime.transport, definition.transport);
    }

    let ollama = registry
        .get(&ProviderId::parse("ollama").unwrap())
        .expect("ollama provider");
    assert_eq!(ollama.base_url, "http://127.0.0.1:11434");
    assert_eq!(ollama.transport, ProviderTransportKind::AnthropicMessages);
    assert_eq!(ollama.auth.kind, holon_config::CredentialKind::None);
    assert!(ollama.credential.is_none());
}

mod provider_definitions;
