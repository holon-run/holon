use std::collections::{BTreeMap, HashSet};

use serde_json::{json, Value};

use crate::{
    auth::{load_codex_cli_credential, load_codex_oauth_profile_credential},
    config::{AppConfig, CredentialSource, ModelRouteRef, ProviderId, RuntimeModelCatalog},
    context::ContextConfig,
    onboarding::{onboarding_report, search_diagnostics},
    types::{
        ModelAvailability, ModelProviderAvailability, ModelProviderEntry, ProviderModelEntry,
        ResolvedModelAvailability,
    },
};

use super::{
    build_candidate_with_catalog, classify_provider_error, retry::provider_retry_policy_json,
};

pub fn provider_doctor(config: &AppConfig) -> Value {
    let catalog = RuntimeModelCatalog::from_config(config);
    let mut providers = Vec::new();
    let mut model_availability = Vec::new();
    for route_ref in config.provider_chain() {
        let model_ref = route_ref.model_ref();
        let availability = provider_availability(config, &catalog, &route_ref);
        let provider_cfg = config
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
        "default_model": config.default_model.as_string(),
        "fallback_models": config.fallback_models.iter().map(|model| model.as_string()).collect::<Vec<_>>(),
        "disable_provider_fallback": config.provider_fallback_disabled(),
        "runtime_max_output_tokens": config.runtime_max_output_tokens,
        "retry_policy": provider_retry_policy_json(),
        "onboarding": onboarding_report(config),
        "search": search_diagnostics(config),
        "model_availability": model_availability,
        "model_providers": model_providers,
        "models_by_provider": models_by_provider,
        "providers": providers,
    })
}

pub fn resolved_model_availability(config: &AppConfig) -> Vec<ResolvedModelAvailability> {
    let catalog = RuntimeModelCatalog::from_config(config);
    resolved_model_availability_with_catalog(config, &catalog)
}

/// Availability for a session that explicitly refreshed some providers.
///
/// An explicit refresh is a foreground operator action, so the refreshed
/// provider keeps serving its discovered models even when it is not declared
/// in `config.json`.
pub fn resolved_model_availability_with_explicit_refreshes(
    config: &AppConfig,
    providers: &HashSet<ProviderId>,
) -> Vec<ResolvedModelAvailability> {
    let catalog = RuntimeModelCatalog::from_config_with_explicit_refreshes(config, providers);
    resolved_model_availability_with_catalog(config, &catalog)
}

fn resolved_model_availability_with_catalog(
    config: &AppConfig,
    catalog: &RuntimeModelCatalog,
) -> Vec<ResolvedModelAvailability> {
    let mut routes = BTreeMap::new();
    for route_ref in catalog.available_model_routes() {
        routes.insert(route_ref.as_string(), route_ref);
    }
    for route_ref in std::iter::once(&config.default_model)
        .chain(config.fallback_models.iter())
        .chain(config.vision_model.iter())
        .chain(config.image_generation_model.iter())
        .chain(config.vision_candidate_models.iter())
    {
        routes.insert(route_ref.as_string(), route_ref.clone());
    }
    for model_ref in config.validated_model_overrides.keys() {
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
    config: &AppConfig,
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
    config: &AppConfig,
    catalog: &RuntimeModelCatalog,
    route_ref: &ModelRouteRef,
) -> bool {
    let route = route_ref.as_string();
    if std::iter::once(&config.default_model)
        .chain(config.fallback_models.iter())
        .chain(config.vision_model.iter())
        .chain(config.image_generation_model.iter())
        .chain(config.vision_candidate_models.iter())
        .any(|candidate| candidate.as_string() == route)
    {
        return true;
    }
    if config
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
    config: &AppConfig,
    catalog: &RuntimeModelCatalog,
    route_ref: &ModelRouteRef,
) -> ResolvedModelAvailability {
    let availability = provider_availability(config, catalog, route_ref);
    resolved_model_availability_entry(config, catalog, route_ref, &availability)
}

pub fn resolved_model_providers(config: &AppConfig) -> Vec<ModelProviderEntry> {
    let models = resolved_model_availability(config);
    resolved_model_providers_from_availability(config, &models)
}

fn resolved_model_providers_from_availability(
    config: &AppConfig,
    models: &[ResolvedModelAvailability],
) -> Vec<ModelProviderEntry> {
    resolved_model_providers_from_availability_for_runtime(Some(config), models)
}

pub(crate) fn resolved_model_providers_from_availability_for_runtime(
    config: Option<&AppConfig>,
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
        for provider in config.providers.values() {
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
                config.providers.values().find(|provider| {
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

pub fn resolved_provider_models(config: &AppConfig, provider: &str) -> Vec<ProviderModelEntry> {
    let models = resolved_model_availability(config);
    provider_models_from_availability_for_runtime(&models, provider)
}

/// Resolved model projection across every provider.
///
/// CLI listings need the full model set; building it from the shared
/// availability projection once avoids recomputing per provider.
pub fn resolved_models(config: &AppConfig) -> Vec<ProviderModelEntry> {
    let models = resolved_model_availability(config);
    model_entries_from_availability(models.iter())
}

pub(crate) fn provider_models_from_availability_for_runtime(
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
    config: &AppConfig,
    catalog: &RuntimeModelCatalog,
    route_ref: &ModelRouteRef,
    availability: &Value,
) -> ResolvedModelAvailability {
    let base_context = base_context_config(config);
    let model_ref = route_ref.model_ref();
    let route = resolve_route_for_diagnostics(catalog, &base_context, route_ref);
    let policy = route
        .as_ref()
        .map(|route| route.policy.clone())
        .unwrap_or_else(|| catalog.resolved_model_policy(&base_context, Some(route_ref)));
    let metadata_source = serde_json::to_value(policy.source)
        .ok()
        .and_then(|value| value.as_str().map(ToString::to_string))
        .unwrap_or_else(|| "unknown_fallback".to_string());
    let route_provider = route
        .as_ref()
        .map(|route| route.endpoint.runtime_config.id.clone())
        .unwrap_or_else(|| route_ref.provider.clone());
    let provider = config.providers.get(&route_provider);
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
            crate::config::ModelRouteCapability::VisionObservation,
            &mut media.view_image,
        ),
        (
            crate::config::ModelRouteCapability::ImageGeneration,
            &mut media.generate_image,
        ),
    ] {
        if status.support != super::media::MediaSupport::Supported {
            continue;
        }
        // Auxiliary operations do not require agent_turn. Resolve/build exactly
        // their own route instead of borrowing the text-turn availability bit.
        let candidate = catalog
            .resolve_explicit_model_route(&base_context, route_ref, capability)
            .ok_or_else(|| anyhow::anyhow!("media route unavailable"))
            .and_then(|route| super::build_provider_for_route(&config.home_dir, &route));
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
        resolved_capabilities,
        media,
    }
}

fn resolve_route_for_diagnostics(
    catalog: &RuntimeModelCatalog,
    base_context: &ContextConfig,
    route_ref: &ModelRouteRef,
) -> Option<crate::config::ResolvedModelRouteMetadata> {
    catalog.resolve_explicit_model_metadata(base_context, route_ref)
}

fn provider_source_for_config(config: &AppConfig, provider_id: &ProviderId) -> String {
    if config.stored_config.providers.contains_key(provider_id) {
        "config".to_string()
    } else {
        "built_in".to_string()
    }
}

fn default_model_for_provider(config: &AppConfig, provider_id: &str) -> Option<String> {
    if config.default_model.provider.as_str() == provider_id {
        return Some(config.default_model.model.clone());
    }
    config
        .fallback_models
        .iter()
        .find(|model| model.provider.as_str() == provider_id)
        .map(|model| model.model.clone())
}

fn provider_static_credential_configured(provider: &crate::config::ProviderRuntimeConfig) -> bool {
    provider.has_configured_credential() || matches!(provider.auth.source, CredentialSource::None)
}

fn credential_missing_should_be_static_reason(
    provider: &crate::config::ProviderRuntimeConfig,
) -> bool {
    if provider.id.is_openai_codex() && provider.auth.source == CredentialSource::AuthProfile {
        return false;
    }
    matches!(
        provider.auth.source,
        CredentialSource::Env | CredentialSource::AuthProfile
    )
}

fn base_context_config(config: &AppConfig) -> ContextConfig {
    ContextConfig {
        recent_messages: config.context_window_messages,
        recent_briefs: config.context_window_briefs,
        compaction_trigger_messages: config.compaction_trigger_messages,
        compaction_keep_recent_messages: config.compaction_keep_recent_messages,
        prompt_budget_estimated_tokens: config.prompt_budget_estimated_tokens,
        compaction_trigger_estimated_tokens: config.compaction_trigger_estimated_tokens,
        compaction_keep_recent_estimated_tokens: config.compaction_keep_recent_estimated_tokens,
        recent_episode_candidates: config.recent_episode_candidates,
        max_relevant_episodes: config.max_relevant_episodes,
        ..ContextConfig::default()
    }
}

fn provider_availability(
    config: &AppConfig,
    catalog: &RuntimeModelCatalog,
    route_ref: &ModelRouteRef,
) -> Value {
    if let Some(route) =
        catalog.resolve_explicit_model_metadata(&base_context_config(config), route_ref)
    {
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
            if classification.kind == super::retry::ProviderFailureKind::UnsupportedTransport {
                availability["transport_contract"] = json!("streaming_required");
            }
            availability
        }
    };

    if let Some(provider) = config.providers.values().find(|provider| {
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

#[cfg(holon_lib_test_shard = "c")]
#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        path::PathBuf,
        time::{Duration, Instant},
    };

    use tempfile::tempdir;

    use crate::{
        config::{
            built_in_provider_registry_with_settings, provider_registry_for_tests, AppConfig,
            ControlAuthMode, ModelRef, ModelRouteRef, ProviderId,
        },
        model_catalog::{BuiltInModelMetadata, ModelMetadataSource, ModelRuntimeOverride},
        model_discovery::ProviderModelDiscoveryCache,
    };

    use super::{
        base_context_config, provider_doctor, resolved_model_availability,
        resolved_model_providers, resolved_model_providers_from_availability_for_runtime,
        resolved_provider_models, resolved_route_availability, RuntimeModelCatalog,
    };

    struct TestConfigFixture {
        _home_dir: tempfile::TempDir,
        _workspace_dir: tempfile::TempDir,
        config: AppConfig,
    }

    fn test_config(openai_key: Option<&str>) -> TestConfigFixture {
        let home_dir = tempdir().unwrap();
        let workspace_dir = tempdir().unwrap();
        let home_path = home_dir.path().to_path_buf();
        let workspace_path = workspace_dir.path().to_path_buf();
        let config = AppConfig {
            default_agent_id: "default".into(),
            http_addr: "127.0.0.1:0".into(),
            callback_base_url: "http://127.0.0.1:0".into(),
            user_home_dir: None,
            home_dir: home_path.clone(),
            data_dir: home_path.clone(),
            socket_path: home_path.join("run").join("holon.sock"),
            workspace_dir: workspace_path,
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
            config_file_path: home_path.join("config.json"),
            stored_config: Default::default(),
            default_model: crate::config::ModelRouteRef::parse_compatible("openai/gpt-5.4")
                .unwrap(),
            fallback_models: vec![crate::config::ModelRouteRef::parse_compatible(
                "anthropic/claude-sonnet-4-6",
            )
            .unwrap()],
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
            providers: provider_registry_for_tests(
                openai_key,
                Some("anthropic-token"),
                PathBuf::new(),
            ),
            web_config: crate::web::WebConfig::default(),
        };
        TestConfigFixture {
            _home_dir: home_dir,
            _workspace_dir: workspace_dir,
            config,
        }
    }

    #[test]
    fn opencode_go_responses_only_models_stay_members_without_native_routes() {
        // #4789: no `opencode-go@responses` endpoint is registered, so the
        // Responses protocol must not confirm native metadata. Responses-only
        // models stay members without native limits, the `@responses` route
        // stays unresolvable, and listings must not show a phantom duplicate
        // `model_ref` entry falling back to `@default`.
        let mut fixture = test_config(None);
        let built_ins = built_in_provider_registry_with_settings(&HashMap::new()).unwrap();
        for legacy_provider in ["opencode-go", "opencode-go-messages"] {
            let provider = ProviderId::parse(legacy_provider).unwrap();
            fixture
                .config
                .providers
                .insert(provider.clone(), built_ins.get(&provider).unwrap().clone());
        }
        let opencode = ProviderId::parse("opencode-go").unwrap();
        let responses_only = [
            "grok-4.7",
            "gpt-6-luna",
            "gpt-5.6-luna",
            "muse-spark-1.2-contributor",
            "muse-spark-1.3-contributor",
        ];
        // Discovery cache as the fixed decoder records it: the listing
        // declares only the Responses protocol, which is not confirmable, so
        // the entries carry membership without an endpoint or native limits.
        fixture.config.model_discovery_cache.providers.insert(
            holon_provider::model_discovery::ModelDiscoveryCacheKey::new(
                opencode.clone(),
                crate::config::ProviderEndpointId::default_endpoint(),
            ),
            ProviderModelDiscoveryCache {
                provider: opencode.clone(),
                fetched_at: "2026-01-01T00:00:00Z".parse().unwrap(),
                source_url: Some("https://opencode.ai/inference/go/v1/models".into()),
                response_hash: Some("sha256:test".into()),
                models: responses_only
                    .iter()
                    .map(|id| BuiltInModelMetadata {
                        model_ref: ModelRef::parse(&format!("opencode-go/{id}")).unwrap(),
                        display_name: (*id).into(),
                        description: "Remote discovered OpenCode Go model.".into(),
                        context_window_tokens: None,
                        effective_context_window_percent: 95,
                        auto_compact_token_limit: None,
                        default_max_output_tokens: None,
                        max_output_tokens_upper_limit: None,
                        default_verbosity: None,
                        tool_output_truncation_estimated_tokens: None,
                        capabilities: Default::default(),
                        reasoning_effort_options: Vec::new(),
                        source: ModelMetadataSource::RemoteDiscovered,
                        endpoint: None,
                    })
                    .collect(),
            },
        );

        let entries = resolved_provider_models(&fixture.config, "opencode-go");
        for id in responses_only {
            let model_entries: Vec<_> = entries.iter().filter(|entry| entry.id == id).collect();
            assert_eq!(
                model_entries.len(),
                1,
                "{id} must appear exactly once in `config models list`"
            );
            let entry = model_entries[0];
            assert_eq!(entry.metadata_source, "remote_discovered", "{id}");
            assert_eq!(
                entry.policy.source,
                ModelMetadataSource::RemoteDiscovered,
                "{id}"
            );
            assert_eq!(entry.policy.context_window_tokens, None, "{id}");
            assert_eq!(entry.policy.max_output_tokens_upper_limit, None, "{id}");
            assert_eq!(
                entry.policy.capabilities,
                crate::model_catalog::ModelCapabilityFlags::default(),
                "{id}"
            );
        }
        assert!(
            entries
                .windows(2)
                .all(|pair| pair[0].model_ref != pair[1].model_ref),
            "no two entries may share a model_ref"
        );

        let catalog = RuntimeModelCatalog::from_config(&fixture.config);
        let context = base_context_config(&fixture.config);
        assert!(
            catalog
                .resolve_explicit_model_route(
                    &context,
                    &ModelRouteRef::parse("opencode-go@responses/grok-4.7").unwrap(),
                    crate::config::ModelRouteCapability::Turn,
                )
                .is_none(),
            "the unregistered responses endpoint must stay unresolvable"
        );
        // The reviewed translated path still resolves responses-only members.
        let translated = catalog
            .resolve_model_route(
                &context,
                &ModelRef::parse("opencode-go/grok-4.7").unwrap(),
                crate::config::ModelRouteCapability::Turn,
            )
            .expect("translated messages route should resolve");
        assert_eq!(translated.endpoint.provider.as_str(), "opencode-go");
        assert_eq!(translated.endpoint.endpoint.as_str(), "messages");
    }

    #[test]
    fn resolved_model_availability_marks_configured_model_ready() {
        let fixture = test_config(Some("openai-key"));
        let models = resolved_model_availability(&fixture.config);
        let openai = models
            .iter()
            .find(|entry| entry.model == "openai/gpt-5.4")
            .expect("openai model entry");

        assert!(openai.provider_configured);
        assert!(openai.credential_configured);
        assert!(openai.available);
        assert_eq!(openai.provider_source.as_deref(), Some("built_in"));
        assert_eq!(openai.metadata_source, "conservative_builtin");
        assert_eq!(
            openai.policy.source,
            ModelMetadataSource::ConservativeBuiltin
        );
        let catalog = RuntimeModelCatalog::from_config(&fixture.config);
        let route = catalog
            .resolve_explicit_model_metadata(
                &base_context_config(&fixture.config),
                &fixture.config.default_model,
            )
            .expect("default OpenAI route should resolve");
        assert_eq!(openai.policy, route.policy);
        assert_eq!(
            openai.resolved_capabilities.as_ref(),
            Some(&route.capabilities)
        );
    }

    #[test]
    fn resolved_route_availability_matches_full_sweep_entry() {
        let fixture = test_config(Some("openai-key"));
        let models = resolved_model_availability(&fixture.config);
        let mut routes = vec![fixture.config.default_model.clone()];
        routes.extend(fixture.config.fallback_models.iter().cloned());

        for route in routes {
            let single = resolved_route_availability(&fixture.config, &route).expect("route entry");
            let sweep = models
                .iter()
                .find(|entry| {
                    entry.model == route.model_ref().as_string()
                        && entry.provider == route.provider.as_str()
                        && entry.endpoint == route.endpoint.as_str()
                })
                .expect("sweep entry");
            assert_eq!(&single, sweep);
        }
    }

    #[test]
    fn resolved_route_availability_skips_routes_outside_the_sweep() {
        let fixture = test_config(Some("openai-key"));
        let unknown =
            ModelRouteRef::parse_compatible("openai/not-a-catalog-model-3776").expect("route");

        assert!(resolved_route_availability(&fixture.config, &unknown).is_none());
    }

    fn add_discovered_models(config: &mut AppConfig, count: usize) {
        let models = (0..count)
            .map(|index| BuiltInModelMetadata {
                model_ref: ModelRef::new(ProviderId::openai(), format!("bench-model-{index:04}")),
                display_name: format!("Bench Model {index:04}"),
                description: "synthetic discovery entry for #3776 attribution".into(),
                context_window_tokens: Some(128_000),
                effective_context_window_percent: 100,
                auto_compact_token_limit: None,
                default_max_output_tokens: Some(8_192),
                max_output_tokens_upper_limit: Some(16_384),
                default_verbosity: None,
                tool_output_truncation_estimated_tokens: None,
                capabilities: Default::default(),
                reasoning_effort_options: Vec::new(),
                source: ModelMetadataSource::RemoteDiscovered,
                endpoint: None,
            })
            .collect();
        config.model_discovery_cache.providers.insert(
            holon_provider::model_discovery::ModelDiscoveryCacheKey::new(
                ProviderId::openai(),
                holon_provider::config::ProviderEndpointId::default_endpoint(),
            ),
            ProviderModelDiscoveryCache {
                provider: ProviderId::openai(),
                fetched_at: chrono::Utc::now(),
                source_url: None,
                response_hash: None,
                models,
            },
        );
    }

    fn median_duration(iterations: usize, mut run: impl FnMut()) -> Duration {
        let mut samples = (0..iterations)
            .map(|_| {
                let started = Instant::now();
                run();
                started.elapsed()
            })
            .collect::<Vec<_>>();
        samples.sort();
        samples[samples.len() / 2]
    }

    /// Phase 0 attribution for #3776. Ignored by default because it only
    /// prints timings; run explicitly with:
    /// `cargo test --lib benchmark_model_availability_sweep -- --ignored --nocapture`
    #[test]
    #[ignore = "#3776 phase 0 attribution, manual run"]
    fn benchmark_model_availability_sweep() {
        const DISCOVERED_MODELS: usize = 1_024;

        let mut fixture = test_config(Some("openai-key"));
        add_discovered_models(&mut fixture.config, DISCOVERED_MODELS);
        let config = &fixture.config;

        let catalog_build = median_duration(5, || {
            std::hint::black_box(RuntimeModelCatalog::from_config(config));
        });
        let routes = RuntimeModelCatalog::from_config(config).available_model_routes();
        let sweep = median_duration(3, || {
            std::hint::black_box(resolved_model_availability(config));
        });
        let single_route = median_duration(5, || {
            std::hint::black_box(resolved_route_availability(config, &config.default_model));
        });
        let models = resolved_model_availability(config);
        let serialization = median_duration(3, || {
            std::hint::black_box(
                serde_json::to_vec(&serde_json::json!({
                    "available_models": RuntimeModelCatalog::from_config(config)
                        .available_models(),
                    "model_availability": models,
                }))
                .expect("serialize availability"),
            );
        });
        let body = serde_json::to_vec(&serde_json::json!({
            "available_models": RuntimeModelCatalog::from_config(config).available_models(),
            "model_availability": models,
        }))
        .expect("serialize availability");

        println!("route_count={}", routes.len());
        println!("discovered_models={DISCOVERED_MODELS}");
        println!("catalog_build_ms={:.3}", catalog_build.as_secs_f64() * 1e3);
        println!("sweep_ms={:.3}", sweep.as_secs_f64() * 1e3);
        println!("single_route_ms={:.3}", single_route.as_secs_f64() * 1e3);
        println!(
            "legacy_per_route_catalog_rebuilds_ms={:.3}",
            catalog_build.as_secs_f64() * routes.len() as f64 * 1e3
        );
        println!("serialization_ms={:.3}", serialization.as_secs_f64() * 1e3);
        println!("payload_bytes={}", body.len());
    }

    #[test]
    fn resolved_model_availability_reports_missing_credential() {
        let fixture = test_config(None);
        let models = resolved_model_availability(&fixture.config);
        let openai = models
            .iter()
            .find(|entry| entry.model == "openai/gpt-5.4")
            .expect("openai model entry");

        assert!(openai.provider_configured);
        assert!(!openai.credential_configured);
        assert!(!openai.available);
        assert_eq!(
            openai.unavailable_reason.as_deref(),
            Some("credential_missing")
        );
        assert_eq!(openai.failure_disposition.as_deref(), Some("fail_fast"));
    }

    #[test]
    fn resolved_model_availability_preserves_external_cli_config_errors() {
        let mut fixture = test_config(Some("openai-key"));
        fixture
            .config
            .providers
            .get_mut(&ProviderId::openai_codex())
            .expect("openai codex provider")
            .codex_home = None;

        let models = resolved_model_availability(&fixture.config);
        let codex = models
            .iter()
            .find(|entry| entry.model == "openai-codex/gpt-6-sol")
            .expect("openai codex model entry");

        assert!(codex.provider_configured);
        assert!(!codex.available);
        assert_ne!(
            codex.unavailable_reason.as_deref(),
            Some("credential_missing")
        );
        assert!(codex
            .unavailable_reason
            .as_deref()
            .unwrap_or_default()
            .contains("codex_home"));
    }

    #[test]
    fn resolved_model_availability_includes_config_catalog_models() {
        let mut fixture = test_config(Some("openai-key"));
        let config = &mut fixture.config;
        config.validated_model_overrides.insert(
            ModelRef::new(ProviderId::openai(), "custom-model"),
            ModelRuntimeOverride {
                display_name: Some("Custom Model".into()),
                runtime_max_output_tokens: Some(1024),
                ..Default::default()
            },
        );

        let models = resolved_model_availability(&config);
        let custom = models
            .iter()
            .find(|entry| entry.model == "openai/custom-model")
            .expect("custom model entry");

        assert_eq!(custom.display_name, "Custom Model");
        assert_eq!(custom.metadata_source, "config_override");
        assert!(custom.available);
        assert_eq!(custom.policy.runtime_max_output_tokens, 1024);
    }

    #[test]
    fn resolved_model_providers_groups_models_by_provider() {
        let fixture = test_config(Some("openai-key"));
        let providers = resolved_model_providers(&fixture.config);
        let openai = providers
            .iter()
            .find(|entry| entry.id == "openai")
            .expect("openai provider entry");

        assert!(openai.provider_configured);
        assert!(openai.credential_configured);
        assert_eq!(openai.default_model.as_deref(), Some("gpt-5.4"));
        assert!(openai.model_count > 0);
        assert_eq!(
            openai.availability,
            crate::types::ModelProviderAvailability::Available
        );
    }

    #[test]
    fn resolved_model_providers_keep_display_names_for_empty_configured_groups() {
        let fixture = test_config(Some("openai-key"));
        let providers =
            resolved_model_providers_from_availability_for_runtime(Some(&fixture.config), &[]);
        let openai = providers
            .iter()
            .find(|entry| entry.id == "openai")
            .expect("configured openai provider entry");

        assert_eq!(openai.model_count, 0);
        assert_eq!(openai.display_name.as_deref(), Some("openai"));
    }

    #[test]
    fn resolved_provider_models_returns_models_for_one_provider() {
        let fixture = test_config(Some("openai-key"));
        let models = resolved_provider_models(&fixture.config, "openai");
        let openai = models
            .iter()
            .find(|entry| entry.model_ref == "openai@default/gpt-5.4")
            .expect("openai model entry");

        assert_eq!(openai.provider, "openai");
        assert_eq!(openai.id, "gpt-5.4");
        assert!(openai.selectable);
        assert_eq!(
            openai.availability,
            crate::types::ModelAvailability::Available
        );
        assert!(openai
            .supported_parameters
            .iter()
            .any(|parameter| parameter == "reasoning_effort"));
        assert!(openai
            .supported_parameters
            .iter()
            .any(|parameter| parameter == "max_output_tokens"));
        let reasoning_effort = openai
            .parameter_contracts
            .iter()
            .find(|parameter| parameter.name == "reasoning_effort")
            .expect("resolved reasoning effort contract");
        assert_eq!(
            reasoning_effort.allowed_values,
            vec!["low", "medium", "high", "xhigh"]
        );
    }

    #[test]
    fn media_discovery_builds_the_operation_not_an_agent_turn() {
        let mut fixture = test_config(Some("openai-key"));
        fixture.config.validated_model_overrides.insert(
            ModelRef::parse("openai/gpt-image-2").unwrap(),
            ModelRuntimeOverride {
                capabilities: Some(crate::model_catalog::ModelCapabilityOverride {
                    agent_turn: Some(false),
                    ..Default::default()
                }),
                ..Default::default()
            },
        );
        let models = resolved_provider_models(&fixture.config, "openai");
        let image = models
            .iter()
            .find(|entry| entry.id == "gpt-image-2")
            .unwrap();
        assert!(!image.selectable);
        assert_eq!(
            image.media.image_output,
            super::super::media::MediaSupport::Supported
        );
        assert!(image.media.generate_image.call_selectable);
        assert_eq!(image.model_ref, "openai@default/gpt-image-2");
        let contract = image.media.image_generation_contract.as_ref().unwrap();
        assert_eq!(contract.route, image.model_ref);
        let providers = resolved_model_providers(&fixture.config);
        let openai = providers.iter().find(|entry| entry.id == "openai").unwrap();
        assert!(openai.media.generate_image_selectable_models > 0);
        assert_eq!(
            openai.media.image_output,
            super::super::media::MediaSupport::Supported
        );
    }

    #[test]
    fn media_discovery_keeps_capability_when_credentials_are_missing() {
        let fixture = test_config(None);
        let models = resolved_provider_models(&fixture.config, "openai");
        let image = models
            .iter()
            .find(|entry| entry.id == "gpt-image-2")
            .unwrap();
        assert_eq!(
            image.media.image_output,
            super::super::media::MediaSupport::Supported
        );
        assert!(!image.media.generate_image.call_selectable);
        assert_eq!(
            image.media.generate_image.unavailable_reason.as_deref(),
            Some("credential_missing")
        );
        assert!(image.media.image_generation_contract.is_some());
    }

    #[test]
    fn resolved_provider_models_includes_codex_astra_contract() {
        let fixture = test_config(Some("openai-key"));
        let models = resolved_provider_models(&fixture.config, "openai-codex");
        let astra = models
            .iter()
            .find(|entry| entry.model_ref == "openai-codex@default/gpt-6-astra")
            .expect("Codex Astra model entry");

        assert_eq!(astra.provider, "openai-codex");
        assert_eq!(astra.id, "gpt-6-astra");
        assert_eq!(astra.metadata_source, "built_in_catalog");
        assert_eq!(astra.policy.context_window_tokens, Some(272_000));
        assert!(astra.policy.capabilities.parallel_tool_calls);
        assert!(astra.policy.capabilities.image_input);
        assert!(astra.policy.capabilities.image_generation);
        assert!(astra.policy.capabilities.interactive_exec);
        assert!(astra.policy.capabilities.supports_reasoning);
        assert_eq!(
            astra.policy.reasoning_effort_options,
            vec!["low", "medium", "high", "xhigh", "max"]
        );
        let reasoning_effort = astra
            .parameter_contracts
            .iter()
            .find(|parameter| parameter.name == "reasoning_effort")
            .expect("resolved reasoning effort contract");
        assert_eq!(
            reasoning_effort.allowed_values,
            vec!["low", "medium", "high", "xhigh", "max"]
        );
    }

    #[test]
    fn resolved_provider_models_includes_codex_sol_contract() {
        let fixture = test_config(Some("openai-key"));
        let models = resolved_provider_models(&fixture.config, "openai-codex");
        let sol = models
            .iter()
            .find(|entry| entry.model_ref == "openai-codex@default/gpt-6-sol")
            .expect("Codex Sol model entry");

        assert_eq!(sol.provider, "openai-codex");
        assert_eq!(sol.id, "gpt-6-sol");
        assert_eq!(sol.metadata_source, "built_in_catalog");
        assert_eq!(sol.policy.context_window_tokens, Some(272_000));
        assert!(sol.policy.capabilities.agent_turn);
        assert!(sol.policy.capabilities.image_input);
        assert!(sol.policy.capabilities.image_generation);
        assert!(sol.policy.capabilities.interactive_exec);
        assert!(sol.policy.capabilities.supports_reasoning);
        assert_eq!(
            sol.policy.reasoning_effort_options,
            vec!["low", "medium", "high", "xhigh", "max"]
        );
        let reasoning_effort = sol
            .parameter_contracts
            .iter()
            .find(|parameter| parameter.name == "reasoning_effort")
            .expect("resolved reasoning effort contract");
        assert_eq!(
            reasoning_effort.allowed_values,
            vec!["low", "medium", "high", "xhigh", "max"]
        );
    }

    #[test]
    fn resolved_model_projection_preserves_canonical_provider_endpoint_and_route_provider() {
        let mut fixture = test_config(Some("openai-key"));
        let route_provider = ProviderId::parse("volcengine").unwrap();
        let built_ins = crate::config::built_in_provider_registry_with_settings(
            &std::collections::HashMap::from([(
                "VOLCENGINE_API_KEY".to_string(),
                "volcengine-key".to_string(),
            )]),
        )
        .unwrap();
        fixture.config.providers.insert(
            route_provider.clone(),
            built_ins.get(&route_provider).unwrap().clone(),
        );
        fixture.config.image_generation_model = Some(
            crate::config::ModelRouteRef::parse_compatible("volcengine/doubao-seedream-5.0-lite")
                .unwrap(),
        );

        let availability = resolved_model_availability(&fixture.config);
        let seedream = availability
            .iter()
            .find(|entry| entry.model == "volcengine/doubao-seedream-5.0-lite")
            .expect("canonical Volcengine model");
        assert_eq!(seedream.provider, "volcengine");
        assert_eq!(seedream.provider_family, "volcengine");
        assert_eq!(seedream.endpoint, "default");
        assert_eq!(seedream.route_provider, "volcengine");
        assert!(seedream.policy.capabilities.image_generation);

        let providers = resolved_model_providers(&fixture.config);
        let volcengine = providers
            .iter()
            .find(|entry| entry.provider_family == "volcengine" && entry.endpoint == "default")
            .expect("Volcengine default provider");
        assert_eq!(volcengine.id, "volcengine");
        assert_eq!(volcengine.route_provider, "volcengine");

        let models = resolved_provider_models(&fixture.config, "volcengine");
        assert!(models.iter().any(|entry| {
            entry.model_ref == "volcengine@default/doubao-seedream-5.0-lite"
                && entry.provider_family == "volcengine"
                && entry.endpoint == "default"
                && entry.route_provider == "volcengine"
        }));
    }

    #[test]
    fn resolved_model_availability_expands_same_model_across_default_and_plan_endpoints() {
        let mut fixture = test_config(Some("openai-key"));
        let built_ins = crate::config::built_in_provider_registry_with_settings(
            &std::collections::HashMap::from([
                (
                    "DASHSCOPE_API_KEY".to_string(),
                    "dashscope-default-key".to_string(),
                ),
                (
                    "DASHSCOPE_TOKEN_PLAN_API_KEY".to_string(),
                    "dashscope-plan-key".to_string(),
                ),
            ]),
        )
        .unwrap();
        let default_provider = ProviderId::parse("dashscope").unwrap();
        let plan_provider = ProviderId::parse("dashscope-token-plan").unwrap();
        fixture.config.providers.insert(
            default_provider.clone(),
            built_ins.get(&default_provider).unwrap().clone(),
        );
        fixture.config.providers.insert(
            plan_provider.clone(),
            built_ins.get(&plan_provider).unwrap().clone(),
        );

        let availability = resolved_model_availability(&fixture.config);

        // A model that exists on both default and token-plan should produce
        // separate availability entries for each endpoint.
        let default_entries: Vec<_> = availability
            .iter()
            .filter(|entry| entry.endpoint == "default" && entry.provider_family == "dashscope")
            .collect();
        let plan_entries: Vec<_> = availability
            .iter()
            .filter(|entry| entry.endpoint == "token-plan" && entry.provider_family == "dashscope")
            .collect();
        assert!(
            !default_entries.is_empty(),
            "dashscope default endpoint should have models"
        );
        assert!(
            !plan_entries.is_empty(),
            "dashscope token-plan endpoint should have models"
        );

        // Verify the same canonical model appears on both endpoints if it's in both catalogs.
        let default_models: std::collections::HashSet<_> =
            default_entries.iter().map(|e| e.model.as_str()).collect();
        let plan_models: std::collections::HashSet<_> =
            plan_entries.iter().map(|e| e.model.as_str()).collect();
        let shared = default_models.intersection(&plan_models).count();
        // At least some models should be shared between the two endpoints,
        // proving that canonical-model dedup no longer collapses routes.
        assert!(
            shared > 0,
            "expected shared models across endpoints, got none"
        );
    }

    #[test]
    fn resolved_model_availability_preserves_volcengine_plan_vision_capability() {
        let mut fixture = test_config(Some("openai-key"));
        let built_ins = crate::config::built_in_provider_registry_with_settings(
            &std::collections::HashMap::from([(
                "VOLCENGINE_AGENT_API_KEY".to_string(),
                "volcengine-plan-key".to_string(),
            )]),
        )
        .unwrap();
        let route_provider = ProviderId::parse("volcengine-agent").unwrap();
        fixture.config.providers.insert(
            route_provider.clone(),
            built_ins.get(&route_provider).unwrap().clone(),
        );

        let availability = resolved_model_availability(&fixture.config);
        let pro = availability
            .iter()
            .find(|entry| {
                entry.model == "volcengine/doubao-seed-2-0-pro-260215" && entry.endpoint == "plan"
            })
            .expect("Volcengine plan Doubao Pro availability");

        assert!(pro.available);
        assert_eq!(pro.route_provider, "volcengine-agent");
        assert!(pro.policy.capabilities.supports_reasoning);
        assert!(pro.policy.capabilities.image_input);
        assert!(pro
            .resolved_capabilities
            .as_ref()
            .is_some_and(|capabilities| capabilities.image_input));
    }

    #[test]
    fn provider_doctor_includes_chain_model_availability() {
        let fixture = test_config(Some("openai-key"));
        let doctor = provider_doctor(&fixture.config);
        let models = doctor["model_availability"]
            .as_array()
            .expect("model availability array");

        assert!(models
            .iter()
            .any(|entry| entry["model"].as_str() == Some("openai/gpt-5.4")
                && entry["available"].as_bool() == Some(true)));
    }

    #[test]
    fn provider_doctor_includes_onboarding_report_contract() {
        let fixture = test_config(Some("openai-key"));
        let doctor = provider_doctor(&fixture.config);

        assert_eq!(doctor["onboarding"]["schema_version"].as_u64(), Some(1));
        assert_eq!(doctor["onboarding"]["status"].as_str(), Some("configured"));
        assert_eq!(doctor["search"]["status"].as_str(), Some("configured"));
        assert!(doctor["onboarding"]["sections"]
            .as_array()
            .expect("onboarding sections")
            .iter()
            .any(|section| section["id"].as_str() == Some("model_provider")));
    }

    #[test]
    fn provider_doctor_warns_for_remote_cleartext_unauthenticated_endpoint() {
        let mut fixture = test_config(Some("openai-key"));
        let ollama_id = ProviderId::parse("ollama").unwrap();
        let mut built_ins = built_in_provider_registry_with_settings(&HashMap::new()).unwrap();
        fixture
            .config
            .providers
            .insert(ollama_id.clone(), built_ins.remove(&ollama_id).unwrap());
        fixture.config.default_model =
            ModelRouteRef::parse_compatible("ollama/qwen3.8:latest").unwrap();
        let ollama = fixture
            .config
            .providers
            .get_mut(&ollama_id)
            .expect("ollama provider");
        ollama.base_url = "http://192.0.2.10:11434".into();

        let doctor = provider_doctor(&fixture.config);
        let warning = doctor["providers"][0]["settings"]["security_warnings"][0]
            .as_str()
            .expect("security warning");
        assert!(warning.contains("remote, cleartext HTTP, and unauthenticated"));
    }

    /// Regression for #4788: the `opencode-go:messages` view lost its
    /// discovered models because the catalog treated the `StaticOnly`
    /// sub-endpoint as a discovery blocker. Discovery is a route-provider
    /// level property, so the messages view keeps the listing entries the
    /// main `opencode-go` entry discovered.
    #[test]
    fn opencode_go_messages_view_serves_route_provider_discovered_models() {
        let mut fixture = test_config(Some("openai-key"));
        let opencode = ProviderId::parse("opencode-go").unwrap();
        let sub_endpoint = ProviderId::parse("opencode-go-messages").unwrap();
        let built_ins = built_in_provider_registry_with_settings(&HashMap::new()).unwrap();
        for provider in [&opencode, &sub_endpoint] {
            fixture
                .config
                .providers
                .insert(provider.clone(), built_ins.get(provider).unwrap().clone());
        }
        // A route reference to the main entry opts the route provider into
        // automatic discovery.
        fixture.config.default_model =
            ModelRouteRef::parse_compatible("opencode-go@default/qwen4-max").unwrap();

        let messages_endpoint =
            holon_provider::config::ProviderEndpointId::parse("messages").unwrap();
        let models = [
            ("qwen4-max", 1_000_000usize, 262_144u32),
            ("claude-haiku-5-5", 1_000_000, 128_000),
            ("kimi-k3.1-pro", 262_144, 65_536),
            ("gpt-6.2-sol", 400_000, 128_000),
            ("glm-5.3", 200_000, 65_536),
            ("glm-5.3-air", 128_000, 32_768),
        ]
        .into_iter()
        .map(|(id, context, output)| BuiltInModelMetadata {
            model_ref: ModelRef::new(opencode.clone(), id.to_string()),
            display_name: id.to_string(),
            description: "Remote discovered OpenCode Go model.".into(),
            context_window_tokens: Some(context),
            effective_context_window_percent: 95,
            auto_compact_token_limit: None,
            default_max_output_tokens: None,
            max_output_tokens_upper_limit: Some(output),
            default_verbosity: None,
            tool_output_truncation_estimated_tokens: None,
            capabilities: Default::default(),
            reasoning_effort_options: Vec::new(),
            source: ModelMetadataSource::RemoteDiscovered,
            endpoint: Some(messages_endpoint.clone()),
        })
        .collect();
        fixture.config.model_discovery_cache.providers.insert(
            holon_provider::model_discovery::ModelDiscoveryCacheKey::new(
                opencode.clone(),
                holon_provider::config::ProviderEndpointId::default_endpoint(),
            ),
            ProviderModelDiscoveryCache {
                provider: opencode.clone(),
                fetched_at: chrono::Utc::now(),
                source_url: Some("https://opencode.ai/inference/go/v1/models".into()),
                response_hash: Some("sha256:test".into()),
                models,
            },
        );

        let messages = resolved_provider_models(&fixture.config, "opencode-go:messages");
        let remote = messages
            .iter()
            .filter(|entry| entry.metadata_source == "remote_discovered")
            .count();
        assert!(
            remote >= 6,
            "the messages view keeps its route-provider discovered models, found {remote}"
        );
        let qwen = messages
            .iter()
            .find(|entry| entry.id == "qwen4-max")
            .expect("qwen4-max visible on the messages view");
        assert_eq!(qwen.endpoint, "messages");
        assert_eq!(qwen.metadata_source, "remote_discovered");
        assert_eq!(qwen.policy.context_window_tokens, Some(1_000_000));
        assert_eq!(qwen.policy.max_output_tokens_upper_limit, Some(262_144));
        let haiku = messages
            .iter()
            .find(|entry| entry.id == "claude-haiku-5-5")
            .expect("claude-haiku-5-5 visible on the messages view");
        assert_eq!(haiku.policy.context_window_tokens, Some(1_000_000));
        assert_eq!(haiku.policy.max_output_tokens_upper_limit, Some(128_000));

        let providers = resolved_model_providers(&fixture.config);
        let messages_provider = providers
            .iter()
            .find(|entry| entry.id == "opencode-go:messages")
            .expect("opencode-go:messages provider group");
        assert!(
            messages_provider.discovered_model_count > 0,
            "the messages provider group reports discovered models"
        );
    }
}
