pub use holon_provider::model_discovery::*;

#[cfg(all(test, holon_lib_test_shard = "c"))]
mod tests {
    use std::{collections::HashMap, time::Duration};

    use super::*;
    use crate::config::{ModelRef, ProviderEndpointId, ProviderId};
    use crate::model_catalog::{BuiltInModelMetadata, ModelMetadataSource};
    use holon_provider::model_discovery::decode_opencode_go_models;

    #[test]
    fn opencode_go_discovered_native_metadata_stays_on_its_resolved_endpoint() {
        use crate::{
            config::ModelRouteRef,
            context::ContextConfig,
            model_catalog::{BuiltInModelCatalog, ModelRuntimeOverride},
        };

        let catalog = BuiltInModelCatalog::new();
        let provider = ProviderId::parse("opencode-go").unwrap();
        for (id, native_endpoint, api, base_url, context, output, efforts) in [
            // Native members: the listing confirms exactly one chat protocol.
            (
                "kimi-k3.1-pro",
                Some("default"),
                "chat-completions",
                "https://opencode.ai/inference/go/openai/v1",
                1_048_576,
                131_072,
                vec!["low", "high", "max"],
            ),
            (
                "minimax-m3",
                Some("messages"),
                "messages",
                "https://opencode.ai/inference/go/anthropic/v1",
                1_000_000,
                131_072,
                vec![],
            ),
            (
                "grok-4.7",
                // No `opencode-go@responses` endpoint is registered, so the
                // Responses protocol is never confirmed native (#4789).
                None,
                "responses",
                "https://opencode.ai/inference/go/openai/v1",
                500_000,
                500_000,
                vec!["low", "medium", "high", "xhigh"],
            ),
            (
                "muse-spark-1.2-contributor",
                // Same as grok-4.7: a responses-only member stays in the
                // listing without native limits until a responses endpoint
                // is registered.
                None,
                "responses",
                "https://opencode.ai/inference/go/openai/v1",
                1_048_576,
                131_072,
                vec!["minimal", "low", "medium", "high", "xhigh"],
            ),
        ] {
            let decoded = decode_opencode_go_models(
                &provider,
                serde_json::json!({"data": [{
                    "id": id,
                    "modalities": {"input": ["text", "image/jpeg"], "output": ["text"]},
                    "capabilities": {"reasoning": {"supported": true, "effort": efforts}},
                    "limit": {"context": context, "output": output},
                    "api": {(api): {"base_url": base_url}}
                }]}),
            )
            .unwrap()
            .pop()
            .unwrap();
            let decoded_endpoint = decoded.endpoint.clone();
            let decoded_context = decoded.context_window_tokens;
            let decoded_output = decoded.max_output_tokens_upper_limit;
            let model_ref = decoded.model_ref.clone();
            let discovered =
                holon_model_catalog::discovered_by_route([(model_ref.clone(), decoded)]);
            let empty_discovered = HashMap::new();
            let preferred = catalog.resolve_policy(
                &model_ref,
                &HashMap::new(),
                &discovered,
                None,
                &ContextConfig::default(),
                8192,
            );
            if native_endpoint.is_some() {
                assert_eq!(preferred.context_window_tokens, Some(context), "{id}");
            } else {
                // Membership persists, but native limits stay withheld.
                assert_eq!(decoded_endpoint, None, "{id}");
                assert_eq!(decoded_context, None, "{id}");
                assert_eq!(decoded_output, None, "{id}");
                assert_eq!(preferred.context_window_tokens, None, "{id}");
            }
            assert_eq!(
                preferred.source,
                ModelMetadataSource::RemoteDiscovered,
                "{id}"
            );

            for endpoint in ["default", "messages", "responses"] {
                let route = ModelRouteRef::parse(&format!("opencode-go@{endpoint}/{id}")).unwrap();
                let resolve =
                    |overrides: &HashMap<ModelRef, ModelRuntimeOverride>,
                     discovered: &HashMap<ModelRouteRef, BuiltInModelMetadata>| {
                        catalog.resolve_route_policy(
                            &route,
                            overrides,
                            discovered,
                            None,
                            &ContextConfig::default(),
                            8192,
                        )
                    };
                let policy = resolve(&HashMap::new(), &discovered);
                if Some(endpoint) == native_endpoint {
                    assert_eq!(policy.context_window_tokens, Some(context), "{route:?}");
                    assert_eq!(
                        policy.max_output_tokens_upper_limit,
                        Some(output),
                        "{route:?}"
                    );
                    assert_eq!(
                        policy.source,
                        ModelMetadataSource::RemoteDiscovered,
                        "{route:?}"
                    );
                } else {
                    // No endpoint resolves native limits for a
                    // responses-only member: translated shell policies govern
                    // with or without discovery.
                    assert_eq!(policy.context_window_tokens, None, "{route:?}");
                    assert_eq!(policy.max_output_tokens_upper_limit, None, "{route:?}");
                    let without_discovery = resolve(&HashMap::new(), &empty_discovered);
                    assert_eq!(without_discovery.context_window_tokens, None, "{route:?}");
                    // Discovery only contributes the membership record on the
                    // default key, so policies stay identical off it.
                    if endpoint != "default" {
                        assert_eq!(policy, without_discovery, "{route:?}");
                    }
                }
                if native_endpoint == Some("default") {
                    let mut explicit_default = discovered.clone();
                    if let Some(entry) = explicit_default.get_mut(&ModelRouteRef::new(
                        model_ref.provider.clone(),
                        ProviderEndpointId::default_endpoint(),
                        model_ref.model.clone(),
                    )) {
                        entry.endpoint = Some(ProviderEndpointId::default_endpoint());
                    }
                    assert_eq!(
                        resolve(&HashMap::new(), &explicit_default),
                        policy,
                        "{route:?}"
                    );
                }
                let overrides = HashMap::from([(
                    model_ref.clone(),
                    ModelRuntimeOverride {
                        context_window_tokens: Some(16_384),
                        ..Default::default()
                    },
                )]);
                let overridden = resolve(&overrides, &discovered);
                assert_eq!(overridden.context_window_tokens, Some(16_384), "{route:?}");
                assert_eq!(
                    overridden.source,
                    ModelMetadataSource::ConfigOverride,
                    "{route:?}"
                );
            }
        }
    }

    #[test]
    fn opencode_go_messages_listing_capabilities_survive_the_reviewed_shell() {
        use crate::{
            config::{ModelRef, ModelRouteRef},
            context::ContextConfig,
            model_catalog::{
                BuiltInModelCatalog, ModelCapabilityOverride, ModelMetadataConstraintSource,
                ModelMetadataField, ModelMetadataOrigin, ModelRuntimeOverride,
            },
        };

        let catalog = BuiltInModelCatalog::new();
        let provider = ProviderId::parse("opencode-go").unwrap();
        let go_messages = "https://opencode.ai/inference/go/anthropic/v1";
        let go_chat = "https://opencode.ai/inference/go/openai/v1";

        // Fixed official-listing sample: each reviewed Messages pair declares a
        // unique `api.messages` on the registered base with explicit capability
        // facts. qwen4-max has no reviewed pair at all, so it stays the pure
        // listing-membership control whose native limits must not regress.
        let messages_models: &[(&str, &[&str], usize, u32)] = &[
            (
                "claude-haiku-5-5",
                &["low", "medium", "high"],
                1_000_000,
                128_000,
            ),
            ("minimax-m3", &["low", "medium", "high"], 1_000_000, 131_072),
            ("qwen3.7-plus", &["low", "high", "max"], 1_000_000, 65_536),
            (
                "qwen3.8-flash",
                &["low", "medium", "high", "xhigh"],
                1_000_000,
                131_072,
            ),
            (
                "qwen3.8-max",
                &["low", "medium", "high", "xhigh"],
                1_000_000,
                131_072,
            ),
            (
                "qwen4-max",
                &["low", "medium", "high", "max"],
                1_000_000,
                262_144,
            ),
        ];
        let data = messages_models
            .iter()
            .map(|(id, effort, context, output)| {
                serde_json::json!({
                    "id": id,
                    "modalities": {"input": ["text", "image/jpeg"], "output": ["text"]},
                    "capabilities": {"reasoning": {"supported": true, "effort": effort}},
                    "limit": {"context": context, "output": output},
                    "api": {"messages": {"base_url": go_messages}}
                })
            })
            .chain([serde_json::json!({
                "id": "grok-4.7",
                "modalities": {"input": ["text", "image/jpeg"], "output": ["text"]},
                "capabilities": {"reasoning": {"supported": true, "effort": ["low", "medium", "high", "xhigh"]}},
                "limit": {"context": 500_000, "output": 500_000},
                "api": {"responses": {"base_url": go_chat}}
            })])
            .collect::<Vec<_>>();
        let decoded =
            decode_opencode_go_models(&provider, serde_json::json!({"data": data})).unwrap();
        let discovered =
            holon_model_catalog::discovered_by_route(decoded.into_iter().map(|entry| {
                let model_ref = entry.model_ref.clone();
                (model_ref, entry)
            }));
        let empty_discovered = HashMap::new();
        fn resolve(
            catalog: &BuiltInModelCatalog,
            route: &ModelRouteRef,
            overrides: &HashMap<ModelRef, ModelRuntimeOverride>,
            discovered: &HashMap<ModelRouteRef, BuiltInModelMetadata>,
        ) -> holon_model_catalog::ResolvedRuntimeModelPolicy {
            catalog.resolve_route_policy(
                route,
                overrides,
                discovered,
                None,
                &ContextConfig::default(),
                8192,
            )
        }

        for (id, effort, context, output) in messages_models {
            let route = ModelRouteRef::parse(&format!("opencode-go@messages/{id}")).unwrap();
            let policy = resolve(&catalog, &route, &HashMap::new(), &discovered);
            // The listing's explicit positive declarations survive the shell:
            // both capability bits are true with discovery as the evidence
            // source and no endpoint_policy suppression remains.
            assert!(policy.capabilities.supports_reasoning, "{id}");
            assert!(policy.capabilities.image_input, "{id}");
            assert_eq!(
                policy
                    .evidence
                    .source_for(ModelMetadataField::SupportsReasoning),
                Some(ModelMetadataOrigin::RemoteDiscovered),
                "{id}"
            );
            assert_eq!(
                policy.evidence.source_for(ModelMetadataField::ImageInput),
                Some(ModelMetadataOrigin::RemoteDiscovered),
                "{id}"
            );
            assert!(
                policy.evidence.constraints.iter().all(|constraint| {
                    constraint.source != ModelMetadataConstraintSource::EndpointPolicy
                        || !matches!(
                            constraint.field,
                            ModelMetadataField::SupportsReasoning | ModelMetadataField::ImageInput
                        )
                }),
                "{id}: stale endpoint_policy suppression: {:?}",
                policy.evidence.constraints
            );
            // Effort is passed through verbatim from the listing.
            assert_eq!(policy.reasoning_effort_options, *effort, "{id}");
            // Native limits from the listing keep winning on the Messages
            // route (qwen4-max is the positive control without a route).
            assert_eq!(policy.context_window_tokens, Some(*context), "{id}");
            assert_eq!(policy.max_output_tokens_upper_limit, Some(*output), "{id}");

            // Without discovery the same route stays conservative: nothing is
            // statically written true.
            let offline = resolve(&catalog, &route, &HashMap::new(), &empty_discovered);
            assert!(!offline.capabilities.supports_reasoning, "{id}");
            assert!(!offline.capabilities.image_input, "{id}");
            assert!(offline.reasoning_effort_options.is_empty(), "{id}");

            // Sibling routes never see the Messages listing evidence.
            for sibling in ["default", "responses"] {
                let sibling_route =
                    ModelRouteRef::parse(&format!("opencode-go@{sibling}/{id}")).unwrap();
                let sibling_policy =
                    resolve(&catalog, &sibling_route, &HashMap::new(), &discovered);
                assert!(
                    !sibling_policy.capabilities.supports_reasoning,
                    "{id}@{sibling}"
                );
                assert!(!sibling_policy.capabilities.image_input, "{id}@{sibling}");
                assert!(
                    sibling_policy.reasoning_effort_options.is_empty(),
                    "{id}@{sibling}"
                );
            }

            // An explicit user override still wins over the listing.
            let overrides = HashMap::from([(
                ModelRef::parse(&format!("opencode-go/{id}")).unwrap(),
                ModelRuntimeOverride {
                    capabilities: Some(ModelCapabilityOverride {
                        image_input: Some(false),
                        supports_reasoning: Some(false),
                        ..ModelCapabilityOverride::default()
                    }),
                    ..ModelRuntimeOverride::default()
                },
            )]);
            let overridden = resolve(&catalog, &route, &overrides, &discovered);
            assert!(!overridden.capabilities.image_input, "{id}");
            assert!(!overridden.capabilities.supports_reasoning, "{id}");
        }

        // A model whose native protocol is Responses keeps the conservative
        // Messages shell: the relaxation is scoped to native Messages
        // confirmation, so a Responses-native model gains nothing on
        // @messages.
        let grok_messages = ModelRouteRef::parse("opencode-go@messages/grok-4.7").unwrap();
        let grok_policy = resolve(&catalog, &grok_messages, &HashMap::new(), &discovered);
        assert!(!grok_policy.capabilities.supports_reasoning);
        assert!(!grok_policy.capabilities.image_input);
        assert!(grok_policy.reasoning_effort_options.is_empty());
        // The Responses endpoint keeps its conservative translated shell here:
        // the Responses-side native determination belongs to #4789, and this
        // change must not relax anything beyond @messages. Native limits on
        // that route still follow the listing, as covered by
        // opencode_go_discovered_native_metadata_stays_on_its_resolved_endpoint.
        let grok_responses = ModelRouteRef::parse("opencode-go@responses/grok-4.7").unwrap();
        let grok_native = resolve(&catalog, &grok_responses, &HashMap::new(), &discovered);
        assert!(!grok_native.capabilities.supports_reasoning);
        assert!(!grok_native.capabilities.image_input);
        assert!(grok_native.reasoning_effort_options.is_empty());

        // A declared api.messages on the wrong base confirms nothing: the
        // reviewed Messages route must not gain capability bits.
        let wrong_base = decode_opencode_go_models(
            &provider,
            serde_json::json!({"data": [{
                "id": "claude-haiku-5-5",
                "modalities": {"input": ["text", "image/jpeg"], "output": ["text"]},
                "capabilities": {"reasoning": {"supported": true, "effort": ["low"]}},
                "limit": {"context": 1000, "output": 1000},
                "api": {"messages": {"base_url": go_chat}}
            }]}),
        )
        .unwrap();
        let wrong_base_discovered =
            holon_model_catalog::discovered_by_route(wrong_base.into_iter().map(|entry| {
                let model_ref = entry.model_ref.clone();
                (model_ref, entry)
            }));
        let wrong_base_policy = resolve(
            &catalog,
            &ModelRouteRef::parse("opencode-go@messages/claude-haiku-5-5").unwrap(),
            &HashMap::new(),
            &wrong_base_discovered,
        );
        assert!(!wrong_base_policy.capabilities.supports_reasoning);
        assert!(!wrong_base_policy.capabilities.image_input);
        assert!(wrong_base_policy.reasoning_effort_options.is_empty());

        // Withdrawn declarations stay withdrawn even on the confirmed base.
        let withdrawn = decode_opencode_go_models(
            &provider,
            serde_json::json!({"data": [{
                "id": "claude-haiku-5-5",
                "modalities": {"input": ["text"], "output": ["text"]},
                "api": {"messages": {"base_url": go_messages}}
            }]}),
        )
        .unwrap();
        let withdrawn_discovered =
            holon_model_catalog::discovered_by_route(withdrawn.into_iter().map(|entry| {
                let model_ref = entry.model_ref.clone();
                (model_ref, entry)
            }));
        let withdrawn_policy = resolve(
            &catalog,
            &ModelRouteRef::parse("opencode-go@messages/claude-haiku-5-5").unwrap(),
            &HashMap::new(),
            &withdrawn_discovered,
        );
        assert!(!withdrawn_policy.capabilities.supports_reasoning);
        assert!(!withdrawn_policy.capabilities.image_input);
        assert!(withdrawn_policy.reasoning_effort_options.is_empty());
    }
    #[test]
    fn local_openai_compatible_servers_use_deployment_model_discovery() {
        let providers =
            crate::config::built_in_provider_registry_with_settings(&Default::default()).unwrap();
        let litellm = providers
            .get(&ProviderId::parse("litellm").unwrap())
            .unwrap();
        let vllm = providers.get(&ProviderId::parse("vllm").unwrap()).unwrap();
        let cache = ModelDiscoveryCacheFile::default();

        assert_eq!(
            discovery_cache_status_for_provider(
                litellm,
                None,
                &cache,
                Duration::from_secs(60),
                false
            )
            .state,
            ModelDiscoveryCacheState::Unauthenticated
        );
        assert_eq!(
            provider_models_url(litellm, None).unwrap(),
            "http://localhost:4000/v1/models"
        );
        assert_eq!(
            discovery_cache_status_for_provider(vllm, None, &cache, Duration::from_secs(60), false)
                .state,
            ModelDiscoveryCacheState::Missing
        );
        assert_eq!(
            provider_models_url(vllm, None).unwrap(),
            "http://127.0.0.1:8000/v1/models"
        );
    }
}
