use std::{path::Path, sync::Arc};

use anyhow::{anyhow, Result};

use holon_config::{
    ModelRouteCapability, ModelRouteRef, ResolvedModelRoute, RuntimeModelCatalog, ServiceTier,
};
use holon_provider::provider::{fallback::FallbackProvider, AgentProvider};

use crate::{build_provider_for_route, RoutingConfig};
pub use holon_provider::provider::fallback::ProviderCandidate;

pub fn build_provider_from_model_chain(
    config: &RoutingConfig<'_>,
    provider_chain: &[ModelRouteRef],
    record_retry: fn(std::time::Duration),
) -> Result<Arc<dyn AgentProvider>> {
    build_provider_from_model_chain_with_override(config, provider_chain, None, record_retry)
}

#[derive(Debug, Clone, Copy)]
pub struct ModelRouteParameterOverride<'a> {
    pub route_ref: &'a ModelRouteRef,
    pub reasoning_effort: Option<&'a str>,
    pub service_tier: Option<ServiceTier>,
}

pub fn build_provider_from_model_chain_with_override(
    config: &RoutingConfig<'_>,
    provider_chain: &[ModelRouteRef],
    parameter_override: Option<ModelRouteParameterOverride<'_>>,
    record_retry: fn(std::time::Duration),
) -> Result<Arc<dyn AgentProvider>> {
    let mut candidates = Vec::new();
    let mut errors = Vec::new();
    let disable_fallback = config.catalog.disable_provider_fallback;
    let catalog = RuntimeModelCatalog::from_config(config);

    for model_ref in provider_chain.iter().take(if disable_fallback {
        1
    } else {
        provider_chain.len()
    }) {
        match build_candidate_with_override(config, &catalog, model_ref, parameter_override) {
            Ok(candidate) => {
                if !candidates
                    .iter()
                    .any(|existing: &ProviderCandidate| existing.model_ref == candidate.model_ref)
                {
                    candidates.push(candidate);
                }
            }
            Err(err) => errors.push(format!("{}: {err}", model_ref.as_string())),
        }
    }

    match candidates.len() {
        0 => Err(anyhow!(
            "no available providers for configured model chain: {}",
            errors.join("; ")
        )),
        _ => Ok(Arc::new(FallbackProvider::new(candidates, record_retry))),
    }
}

pub fn build_candidate(
    config: &RoutingConfig<'_>,
    route_ref: &ModelRouteRef,
) -> Result<ProviderCandidate> {
    let catalog = RuntimeModelCatalog::from_config(config);
    build_candidate_with_catalog(config, &catalog, route_ref)
}

/// Build a provider candidate against a catalog the caller already resolved.
///
/// Availability sweeps resolve many routes from one config; rebuilding the
/// catalog inside each route turned an O(routes) sweep into O(routes) catalog
/// builds (#3776).
pub fn build_candidate_with_catalog(
    config: &RoutingConfig<'_>,
    catalog: &RuntimeModelCatalog,
    route_ref: &ModelRouteRef,
) -> Result<ProviderCandidate> {
    build_candidate_with_override(config, catalog, route_ref, None)
}

fn build_candidate_with_override(
    config: &RoutingConfig<'_>,
    catalog: &RuntimeModelCatalog,
    route_ref: &ModelRouteRef,
    parameter_override: Option<ModelRouteParameterOverride<'_>>,
) -> Result<ProviderCandidate> {
    let mut route = resolve_explicit_model_route_for_candidate_with_catalog(
        config,
        catalog,
        route_ref,
        ModelRouteCapability::Turn,
    )?;
    apply_parameter_override(config, &mut route, parameter_override);
    build_candidate_from_model_route(config.home_dir, &route)
}

fn apply_parameter_override(
    config: &RoutingConfig<'_>,
    route: &mut ResolvedModelRoute,
    parameter_override: Option<ModelRouteParameterOverride<'_>>,
) {
    if let Some(options) = parameter_override.filter(|options| {
        RuntimeModelCatalog::from_config(config).canonicalize_model_route_ref(options.route_ref)
            == route.route_ref
    }) {
        if let Some(effort) = options.reasoning_effort {
            route.endpoint.runtime_config.reasoning_effort = Some(effort.to_string());
        }
        if let Some(tier) = options.service_tier {
            route.service_tier = Some(tier);
        }
    }
}

pub fn build_candidate_from_model_route(
    home_dir: &Path,
    route: &ResolvedModelRoute,
) -> Result<ProviderCandidate> {
    if let Some(tier) = route.service_tier {
        route.validate_service_tier(tier)?;
    }
    let provider_config = route.provider_config();
    if let Some(reasoning_effort) = provider_config.reasoning_effort.as_deref() {
        route.validate_reasoning_effort(reasoning_effort)?;
    }
    let provider = build_provider_for_route(home_dir, route)?;
    let transport_id = provider.transport_id();
    Ok(ProviderCandidate {
        model_ref: route.route_ref.as_string(),
        provider_name: route.provider_name().to_string(),
        transport_id,
        resolved_image_input: route.capabilities.image_input,
        provider,
    })
}

#[cfg(test)]
fn resolve_explicit_model_route_for_candidate(
    config: &RoutingConfig<'_>,
    route_ref: &ModelRouteRef,
    requested_capability: ModelRouteCapability,
) -> Result<ResolvedModelRoute> {
    let catalog = RuntimeModelCatalog::from_config(config);
    resolve_explicit_model_route_for_candidate_with_catalog(
        config,
        &catalog,
        route_ref,
        requested_capability,
    )
}

fn resolve_explicit_model_route_for_candidate_with_catalog(
    config: &RoutingConfig<'_>,
    catalog: &RuntimeModelCatalog,
    route_ref: &ModelRouteRef,
    requested_capability: ModelRouteCapability,
) -> Result<ResolvedModelRoute> {
    catalog
        .resolve_explicit_model_route(&config.context, route_ref, requested_capability)
        .ok_or_else(|| {
            anyhow!(
                "provider endpoint {}@{} cannot route model {} for requested route capability {:?}",
                route_ref.provider.as_str(),
                route_ref.endpoint.as_str(),
                route_ref.as_string(),
                requested_capability
            )
        })
}

#[cfg(test)]
mod tests;
