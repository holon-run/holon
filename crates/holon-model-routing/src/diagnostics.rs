use std::collections::{BTreeMap, HashSet};

use serde_json::{json, Value};

use holon_config::{
    CredentialSource, ModelRouteRef, ProviderId, ProviderRuntimeConfig, RuntimeModelCatalog,
};
use holon_domain::model_values::BuiltInModelMetadata;
use holon_domain::{
    ContextConfig, ModelAvailability, ModelProviderAvailability, ModelProviderEntry,
    ProviderModelEntry, ResolvedModelAvailability,
};
use holon_provider::{
    auth::{load_codex_cli_credential, load_codex_oauth_profile_credential},
    provider::{classify_provider_error, retry},
};

use crate::{catalog::build_candidate_with_catalog, RoutingConfig};

pub fn provider_doctor(
    config: &RoutingConfig<'_>,
    onboarding: impl FnOnce() -> Value,
    search: impl FnOnce() -> Value,
) -> Value {
    let catalog = RuntimeModelCatalog::from_config(config);
    let mut providers = Vec::new();
    let mut model_availability = Vec::new();
    for route_ref in catalog.provider_chain(None) {
        let model_ref = route_ref.model_ref();
        let availability = provider_availability(config, &catalog, &route_ref);
        let provider_cfg = config
            .catalog
            .providers
            .get(&model_ref.provider)
            .map(|provider| {
                let security_warnings = provider
                    .unauthenticated_cleartext_remote_warning()
                    .into_iter()
                    .collect::<Vec<_>>();
                json!({
                    "base_url": provider.base_url,
                    "transport": provider.transport.as_str(),
                    "auth": {
                        "source": provider.auth.source.as_str(),
                        "kind": provider.auth.kind.as_str(),
                        "env": provider.auth.env,
                        "profile": provider.auth.profile,
                        "external": provider.auth.external,
                        "credential_configured": provider.has_configured_credential(),
                    },
                    "security_warnings": security_warnings,
                })
            })
            .unwrap_or_else(|| json!({"error": "provider_not_configured"}));
        providers.push(json!({
            "model": route_ref.as_string(),
            "provider": route_ref.provider.as_str(),
            "endpoint": route_ref.endpoint.as_str(),
            "settings": provider_cfg,
            "availability": availability,
        }));
        model_availability.push(resolved_model_availability_entry(
            config,
            &catalog,
            &route_ref,
            &availability,
        ));
    }
    let provider_model_availability = resolved_model_availability_with_catalog(config, &catalog);
    let model_providers =
        resolved_model_providers_from_availability(config, &provider_model_availability);
    let models_by_provider = model_providers
        .iter()
        .map(|provider| {
            (
                provider.id.clone(),
                provider_models_from_availability_for_runtime(
                    &provider_model_availability,
                    &provider.id,
                ),
            )
        })
        .collect::<BTreeMap<_, _>>();

    json!({
        "default_model": config.catalog.default_model.as_string(),
        "fallback_models": config.catalog.fallback_models.iter().map(|model| model.as_string()).collect::<Vec<_>>(),
        "disable_provider_fallback": config.catalog.disable_provider_fallback,
        "runtime_max_output_tokens": config.catalog.runtime_max_output_tokens,
        "retry_policy": retry::provider_retry_policy_json(),
        "onboarding": onboarding(),
        "search": search(),
        "model_availability": model_availability,
        "model_providers": model_providers,
        "models_by_provider": models_by_provider,
        "providers": providers,
    })
}

pub fn resolved_model_availability(config: &RoutingConfig<'_>) -> Vec<ResolvedModelAvailability> {
    let catalog = RuntimeModelCatalog::from_config(config);
    resolved_model_availability_with_catalog(config, &catalog)
}

/// Project the models from a successful read-only probe. The snapshot takes
/// precedence over any cached list for this endpoint and is never persisted.
pub fn probed_model_availability(
    config: &RoutingConfig<'_>,
    provider: &ProviderRuntimeConfig,
    models: Vec<BuiltInModelMetadata>,
) -> Vec<ResolvedModelAvailability> {
    let mut catalog = RuntimeModelCatalog::from_config(config);
    catalog.discovered_models.retain(|route, _| {
        route.provider != provider.route_provider || route.endpoint != provider.route_endpoint
    });
    let routes = models
        .into_iter()
        .map(|model| {
            let route = ModelRouteRef::new(
                provider.route_provider.clone(),
                provider.route_endpoint.clone(),
                model.model_ref.model.clone(),
            );
            catalog.discovered_models.insert(route.clone(), model);
            (route.as_string(), route)
        })
        .collect::<BTreeMap<_, _>>();
    routes
        .into_values()
        .map(|route| {
            let mut availability = resolved_model_availability_for_route(config, &catalog, &route);
            availability.advertised_metadata = catalog
                .discovered_models
                .get(&route)
                .and_then(|metadata| metadata.advertised_metadata.clone());
            availability
        })
        .collect()
}

/// Availability for a session that explicitly refreshed some providers.
///
/// An explicit refresh is a foreground operator action, so the refreshed
/// provider keeps serving its discovered models even when it is not declared
/// in `config.json`.
pub fn resolved_model_availability_with_explicit_refreshes(
    config: &RoutingConfig<'_>,
    providers: &HashSet<ProviderId>,
) -> Vec<ResolvedModelAvailability> {
    let catalog = RuntimeModelCatalog::from_config_with_explicit_refreshes(config, providers);
    resolved_model_availability_with_catalog(config, &catalog)
}

fn resolved_model_availability_with_catalog(
    config: &RoutingConfig<'_>,
    catalog: &RuntimeModelCatalog,
) -> Vec<ResolvedModelAvailability> {
    let mut routes = BTreeMap::new();
    for route_ref in catalog.available_model_routes() {
        routes.insert(route_ref.as_string(), route_ref);
    }
    for route_ref in std::iter::once(config.catalog.default_model)
        .chain(config.catalog.fallback_models.iter())
        .chain(config.catalog.vision_model)
        .chain(config.catalog.image_generation_model)
        .chain(config.catalog.vision_candidate_models.iter())
    {
        routes.insert(route_ref.as_string(), route_ref.clone());
    }
    for model_ref in config.catalog.validated_model_overrides.keys() {
        let route_ref = ModelRouteRef::from_legacy_model_ref(model_ref);
        routes.insert(route_ref.as_string(), route_ref);
    }

    routes
        .into_values()
        .map(|route_ref| resolved_model_availability_for_route(config, catalog, &route_ref))
        .collect()
}

/// Resolve availability for exactly one route, matching the entry a full
/// `resolved_model_availability` sweep would produce for it.
///
/// Readiness needs one decision route out of the whole catalog; running the
/// full sweep there costs the same as rendering `/api/models` (#3776).
pub fn resolved_route_availability(
    config: &RoutingConfig<'_>,
    route_ref: &ModelRouteRef,
) -> Option<ResolvedModelAvailability> {
    let catalog = RuntimeModelCatalog::from_config(config);
    if !route_is_enumerated(config, &catalog, route_ref) {
        return None;
    }
    Some(resolved_model_availability_for_route(
        config, &catalog, route_ref,
    ))
}

fn route_is_enumerated(
    config: &RoutingConfig<'_>,
    catalog: &RuntimeModelCatalog,
    route_ref: &ModelRouteRef,
) -> bool {
    let route = route_ref.as_string();
    if std::iter::once(config.catalog.default_model)
        .chain(config.catalog.fallback_models.iter())
        .chain(config.catalog.vision_model)
        .chain(config.catalog.image_generation_model)
        .chain(config.catalog.vision_candidate_models.iter())
        .any(|candidate| candidate.as_string() == route)
    {
        return true;
    }
    if config
        .catalog
        .validated_model_overrides
        .keys()
        .any(|model_ref| ModelRouteRef::from_legacy_model_ref(model_ref).as_string() == route)
    {
        return true;
    }
    catalog
        .available_model_routes()
        .iter()
        .any(|candidate| candidate.as_string() == route)
}

fn resolved_model_availability_for_route(
    config: &RoutingConfig<'_>,
    catalog: &RuntimeModelCatalog,
    route_ref: &ModelRouteRef,
) -> ResolvedModelAvailability {
    let availability = provider_availability(config, catalog, route_ref);
    resolved_model_availability_entry(config, catalog, route_ref, &availability)
}

pub fn resolved_model_providers(config: &RoutingConfig<'_>) -> Vec<ModelProviderEntry> {
    let models = resolved_model_availability(config);
    resolved_model_providers_from_availability(config, &models)
}

fn resolved_model_providers_from_availability(
    config: &RoutingConfig<'_>,
    models: &[ResolvedModelAvailability],
) -> Vec<ModelProviderEntry> {
    resolved_model_providers_from_availability_for_runtime(Some(config), models)
}

pub fn resolved_model_providers_from_availability_for_runtime(
    config: Option<&RoutingConfig<'_>>,
    models: &[ResolvedModelAvailability],
) -> Vec<ModelProviderEntry> {
    let mut providers = BTreeMap::<String, Vec<&ResolvedModelAvailability>>::new();
    for model in models {
        providers
            .entry(provider_endpoint_group_id(
                &model.provider_family,
                &model.endpoint,
            ))
            .or_default()
            .push(model);
    }
    if let Some(config) = config {
        for provider in config.catalog.providers.values() {
            providers
                .entry(provider_endpoint_group_id(
                    provider.route_provider.as_str(),
                    provider.route_endpoint.as_str(),
                ))
                .or_default();
        }
    }

    providers
        .into_iter()
        .map(|(provider_id, models)| {
            let first_model = models.first().copied();
            let configured_provider = config.and_then(|config| {
                config.catalog.providers.values().find(|provider| {
                    provider_endpoint_group_id(
                        provider.route_provider.as_str(),
                        provider.route_endpoint.as_str(),
                    ) == provider_id
                })
            });
            let route_provider_id = first_model
                .map(|model| model.route_provider.as_str())
                .or_else(|| configured_provider.map(|provider| provider.id.as_str()))
                .unwrap_or(provider_id.as_str());
            let provider = configured_provider;
            let available_count = models.iter().filter(|model| model.available).count();
            let model_count = models.len();
            let availability = if model_count == 0 || available_count == 0 {
                ModelProviderAvailability::Unavailable
            } else if available_count == model_count {
                ModelProviderAvailability::Available
            } else {
                ModelProviderAvailability::Degraded
            };
            let provider_configured = provider.is_some()
                || first_model
                    .map(|model| model.provider_configured)
                    .unwrap_or(false);
            let provider_source = first_model
                .and_then(|model| model.provider_source.clone())
                .or_else(|| {
                    if provider.is_some() {
                        config.and_then(|config| {
                            provider
                                .map(|provider| provider_source_for_config(config, &provider.id))
                        })
                    } else {
                        None
                    }
                });
            let credential_configured = models.iter().any(|model| model.credential_configured)
                || provider
                    .map(provider_static_credential_configured)
                    .unwrap_or(false);
            let provider_family = first_model
                .map(|model| model.provider_family.clone())
                .or_else(|| provider.map(|provider| provider.route_provider.as_str().to_string()))
                .unwrap_or_else(|| provider_id.clone());

            ModelProviderEntry {
                id: provider_id.clone(),
                provider_family: provider_family.clone(),
                endpoint: first_model
                    .map(|model| model.endpoint.clone())
                    .or_else(|| {
                        provider.map(|provider| provider.route_endpoint.as_str().to_string())
                    })
                    .unwrap_or_else(|| "default".to_string()),
                route_provider: route_provider_id.to_string(),
                display_name: Some(
                    first_model
                        .map(|model| model.provider_family.clone())
                        .unwrap_or_else(|| provider_family.clone()),
                ),
                availability,
                provider_configured,
                provider_source,
                transport: first_model
                    .and_then(|model| model.transport.clone())
                    .or_else(|| provider.map(|provider| provider.transport.as_str().to_string())),
                credential_source: first_model
                    .and_then(|model| model.credential_source.clone())
                    .or_else(|| provider.map(|provider| provider.auth.source.as_str().to_string())),
                credential_kind: first_model
                    .and_then(|model| model.credential_kind.clone())
                    .or_else(|| provider.map(|provider| provider.auth.kind.as_str().to_string())),
                credential_configured,
                default_model: config.and_then(|config| {
                    first_model
                        .and_then(|model| default_model_for_provider(config, &model.provider))
                }),
                model_count,
                discovered_model_count: models
                    .iter()
                    .filter(|model| model.metadata_source == "remote_discovered")
                    .count(),
                media: super::media::MediaProviderCapabilities::aggregate(
                    models.iter().map(|model| &model.media),
                ),
                policy_notes: Vec::new(),
            }
        })
        .collect()
}

fn provider_endpoint_group_id(provider_family: &str, endpoint: &str) -> String {
    super::model_query::provider_group_id(provider_family, endpoint)
}

pub fn resolved_provider_models(
    config: &RoutingConfig<'_>,
    provider: &str,
) -> Vec<ProviderModelEntry> {
    let models = resolved_model_availability(config);
    provider_models_from_availability_for_runtime(&models, provider)
}

/// Resolved model projection across every provider.
///
/// CLI listings need the full model set; building it from the shared
/// availability projection once avoids recomputing per provider.
pub fn resolved_models(config: &RoutingConfig<'_>) -> Vec<ProviderModelEntry> {
    let models = resolved_model_availability(config);
    model_entries_from_availability(models.iter())
}

pub fn provider_models_from_availability_for_runtime(
    models: &[ResolvedModelAvailability],
    provider: &str,
) -> Vec<ProviderModelEntry> {
    // Accept the endpoint-qualified group id exposed by ListModelProviders and
    // the legacy runtime config id for backward compatibility.
    model_entries_from_availability(models.iter())
        .into_iter()
        .filter(|entry| super::model_query::model_matches_provider(entry, provider))
        .collect()
}

fn model_entries_from_availability<'a>(
    models: impl Iterator<Item = &'a ResolvedModelAvailability>,
) -> Vec<ProviderModelEntry> {
    models
        .cloned()
        .map(|model| {
            let model_id = model.policy.model_ref.model.clone();
            let model_ref = format!("{}@{}/{}", model.provider_family, model.endpoint, model_id);
            let supported_parameters = supported_model_parameters(&model);
            ProviderModelEntry {
                provider: model.provider,
                provider_family: model.provider_family,
                endpoint: model.endpoint,
                route_provider: model.route_provider,
                id: model_id,
                model_ref,
                display_name: model.display_name,
                availability: if model.available {
                    ModelAvailability::Available
                } else {
                    ModelAvailability::Unavailable
                },
                selectable: model.available,
                unavailable_reason: model.unavailable_reason,
                metadata_source: model.metadata_source,
                parameter_contracts: model
                    .resolved_capabilities
                    .as_ref()
                    .map(|capabilities| capabilities.endpoint.accepted_parameters.clone())
                    .unwrap_or_default(),
                supported_parameters,
                media: model.media,
                policy: model.policy,
                policy_notes: Vec::new(),
            }
        })
        .collect()
}

fn supported_model_parameters(model: &ResolvedModelAvailability) -> Vec<String> {
    let mut parameters = Vec::new();
    if !model.policy.reasoning_effort_options.is_empty() {
        parameters.push("reasoning_effort".to_string());
    }
    if model.policy.max_output_tokens_upper_limit.is_some()
        || model.policy.runtime_max_output_tokens > 0
    {
        parameters.push("max_output_tokens".to_string());
    }
    if model
        .resolved_capabilities
        .as_ref()
        .is_some_and(|capabilities| {
            capabilities
                .endpoint
                .accepted_parameters
                .iter()
                .any(|p| p.name == "service_tier")
        })
    {
        parameters.push("service_tier".to_string());
    }
    parameters
}

fn resolved_model_availability_entry(
    config: &RoutingConfig<'_>,
    catalog: &RuntimeModelCatalog,
    route_ref: &ModelRouteRef,
    availability: &Value,
) -> ResolvedModelAvailability {
    let base_context = &config.context;
    let model_ref = route_ref.model_ref();
    let route = resolve_route_for_diagnostics(catalog, base_context, route_ref);
    let policy = route
        .as_ref()
        .map(|route| route.policy.clone())
        .unwrap_or_else(|| catalog.resolved_model_policy(base_context, Some(route_ref)));
    let metadata_source = serde_json::to_value(policy.source)
        .ok()
        .and_then(|value| value.as_str().map(ToString::to_string))
        .unwrap_or_else(|| "unknown_fallback".to_string());
    let route_provider = route
        .as_ref()
        .map(|route| route.endpoint.runtime_config.id.clone())
        .unwrap_or_else(|| route_ref.provider.clone());
    let provider = config.catalog.providers.get(&route_provider);
    let provider_configured = provider.is_some();
    let provider_source = provider.map(|_| provider_source_for_config(config, &route_provider));
    let credential_configured = provider
        .map(provider_static_credential_configured)
        .unwrap_or(false);
    let available = availability["available"].as_bool().unwrap_or(false);
    let availability_failure_reason = availability["error"]
        .as_str()
        .or_else(|| availability["failure_kind"].as_str())
        .map(ToString::to_string);
    let failure_kind = availability["failure_kind"]
        .as_str()
        .map(ToString::to_string);
    let failure_disposition = availability["disposition"]
        .as_str()
        .map(ToString::to_string);
    let unavailable_reason = if available {
        None
    } else if !provider_configured {
        Some("provider_not_configured".to_string())
    } else if provider
        .map(credential_missing_should_be_static_reason)
        .unwrap_or(false)
        && !credential_configured
    {
        Some("credential_missing".to_string())
    } else {
        availability_failure_reason
    };

    let resolved_capabilities = route.as_ref().map(|route| route.capabilities.clone());
    let mut media = super::media::resolved_media_capabilities(
        route.as_ref().map(|route| &route.endpoint),
        &policy,
        resolved_capabilities.as_ref(),
        available,
        unavailable_reason.as_deref(),
    );
    for (capability, status) in [
        (
            holon_config::ModelRouteCapability::VisionObservation,
            &mut media.view_image,
        ),
        (
            holon_config::ModelRouteCapability::ImageGeneration,
            &mut media.generate_image,
        ),
    ] {
        if status.support != super::media::MediaSupport::Supported {
            continue;
        }
        // Auxiliary operations do not require agent_turn. Resolve/build exactly
        // their own route instead of borrowing the text-turn availability bit.
        let candidate = catalog
            .resolve_explicit_model_route(base_context, route_ref, capability)
            .ok_or_else(|| anyhow::anyhow!("media route unavailable"))
            .and_then(|route| super::build_provider_for_route(config.home_dir, &route));
        status.call_selectable = candidate.is_ok();
        status.unavailable_reason = candidate.err().map(|error| {
            if !credential_configured
                && provider.is_some_and(credential_missing_should_be_static_reason)
            {
                "credential_missing".to_string()
            } else {
                classify_provider_error(&error).kind.as_str().to_string()
            }
        });
    }
    ResolvedModelAvailability {
        model: model_ref.as_string(),
        provider: model_ref.provider.as_str().to_string(),
        provider_family: route
            .as_ref()
            .map(|route| route.endpoint.provider.as_str())
            .unwrap_or_else(|| model_ref.provider.as_str())
            .to_string(),
        endpoint: route
            .as_ref()
            .map(|route| route.endpoint.endpoint.as_str())
            .unwrap_or("default")
            .to_string(),
        route_provider: route_provider.as_str().to_string(),
        display_name: policy.display_name.clone(),
        metadata_source,
        provider_configured,
        provider_source,
        transport: provider.map(|provider| provider.transport.as_str().to_string()),
        credential_source: provider.map(|provider| provider.auth.source.as_str().to_string()),
        credential_kind: provider.map(|provider| provider.auth.kind.as_str().to_string()),
        credential_configured: credential_configured || available,
        available,
        unavailable_reason,
        failure_kind,
        failure_disposition,
        policy,
        advertised_metadata: None,
        resolved_capabilities,
        media,
    }
}

fn resolve_route_for_diagnostics(
    catalog: &RuntimeModelCatalog,
    base_context: &ContextConfig,
    route_ref: &ModelRouteRef,
) -> Option<holon_config::ResolvedModelRouteMetadata> {
    catalog.resolve_explicit_model_metadata(base_context, route_ref)
}

fn provider_source_for_config(config: &RoutingConfig<'_>, provider_id: &ProviderId) -> String {
    if config
        .catalog
        .stored_config
        .providers
        .contains_key(provider_id)
    {
        "config".to_string()
    } else {
        "built_in".to_string()
    }
}

fn default_model_for_provider(config: &RoutingConfig<'_>, provider_id: &str) -> Option<String> {
    if config.catalog.default_model.provider.as_str() == provider_id {
        return Some(config.catalog.default_model.model.clone());
    }
    config
        .catalog
        .fallback_models
        .iter()
        .find(|model| model.provider.as_str() == provider_id)
        .map(|model| model.model.clone())
}

fn provider_static_credential_configured(provider: &holon_config::ProviderRuntimeConfig) -> bool {
    provider.has_configured_credential() || matches!(provider.auth.source, CredentialSource::None)
}

fn credential_missing_should_be_static_reason(
    provider: &holon_config::ProviderRuntimeConfig,
) -> bool {
    if provider.id.is_openai_codex() && provider.auth.source == CredentialSource::AuthProfile {
        return false;
    }
    matches!(
        provider.auth.source,
        CredentialSource::Env | CredentialSource::AuthProfile
    )
}

fn provider_availability(
    config: &RoutingConfig<'_>,
    catalog: &RuntimeModelCatalog,
    route_ref: &ModelRouteRef,
) -> Value {
    if let Some(route) = catalog.resolve_explicit_model_metadata(&config.context, route_ref) {
        // Decision-only routes intentionally have no agent-turn provider
        // builder. Their catalog availability is determined by the shared
        // credential contract rather than by attempting an agent request.
        if route.policy.decision_capable && !route.policy.agent_turn {
            let provider = &route.endpoint.runtime_config;
            let credential_configured = provider_static_credential_configured(provider);
            return if credential_configured {
                json!({ "available": true })
            } else {
                json!({
                    "available": false,
                    "unavailable_reason": "credential_missing",
                    "failure_kind": "credential_missing",
                    "disposition": "fail_fast",
                })
            };
        }
    }

    let mut availability = match build_candidate_with_catalog(config, catalog, route_ref) {
        Ok(candidate) => json!({
            "available": true,
            "prompt_capabilities": candidate.provider.prompt_capabilities(),
        }),
        Err(error) => {
            let classification = classify_provider_error(&error);
            let mut availability = json!({
                "available": false,
                "error": error.to_string(),
                "failure_kind": classification.kind.as_str(),
                "disposition": classification.disposition.as_str(),
            });
            if classification.kind == retry::ProviderFailureKind::UnsupportedTransport {
                availability["transport_contract"] = json!("streaming_required");
            }
            availability
        }
    };

    if let Some(provider) = config.catalog.providers.values().find(|provider| {
        provider.route_provider == route_ref.provider
            && provider.route_endpoint == route_ref.endpoint
    }) {
        if provider.auth.source != CredentialSource::ExternalCli
            && !(provider.id.is_openai_codex()
                && provider.auth.source == CredentialSource::AuthProfile)
        {
            return availability;
        }
        let credential_result = provider
            .credential
            .as_deref()
            .filter(|material| !material.trim().is_empty())
            .map(|material| {
                load_codex_oauth_profile_credential(
                    material,
                    provider.auth.profile.as_deref().unwrap_or("openai-codex"),
                )
            })
            .unwrap_or_else(|| {
                provider
                    .codex_home
                    .as_ref()
                    .map(|codex_home| load_codex_cli_credential(codex_home))
                    .unwrap_or_else(|| Err(anyhow::anyhow!("missing codex_home")))
            });
        if let Ok(credential) = credential_result.as_ref() {
            availability["credential"] = json!({
                "source": credential.source,
                "account_id": credential.account_id,
                "expires_at": credential.expires_at,
            });
        }
        if let Err(error) = credential_result {
            availability["credential_error"] = json!(error.to_string());
        }
    }

    availability
}

#[cfg(test)]
mod tests;
