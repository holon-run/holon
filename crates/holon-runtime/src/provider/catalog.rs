use std::sync::Arc;

use holon_model_routing::catalog as routing;

use super::AgentProvider;
use crate::config::{AppConfig, ModelRouteRef, RuntimeModelCatalog};

pub(crate) use routing::{
    build_candidate_from_model_route, ModelRouteParameterOverride, ProviderCandidate,
};

pub fn build_provider_from_config(config: &AppConfig) -> anyhow::Result<Arc<dyn AgentProvider>> {
    build_provider_from_model_chain(config, &config.provider_chain())
}

pub fn build_provider_from_model_chain(
    config: &AppConfig,
    provider_chain: &[ModelRouteRef],
) -> anyhow::Result<Arc<dyn AgentProvider>> {
    routing::build_provider_from_model_chain(
        &config.into(),
        provider_chain,
        crate::diagnostics::record_provider_retry,
    )
}

pub(crate) fn build_provider_from_model_chain_with_override(
    config: &AppConfig,
    provider_chain: &[ModelRouteRef],
    parameter_override: Option<ModelRouteParameterOverride<'_>>,
) -> anyhow::Result<Arc<dyn AgentProvider>> {
    routing::build_provider_from_model_chain_with_override(
        &config.into(),
        provider_chain,
        parameter_override,
        crate::diagnostics::record_provider_retry,
    )
}

pub(crate) fn build_candidate(
    config: &AppConfig,
    route_ref: &ModelRouteRef,
) -> anyhow::Result<ProviderCandidate> {
    routing::build_candidate(&config.into(), route_ref)
}

pub(crate) fn build_candidate_with_catalog(
    config: &AppConfig,
    catalog: &RuntimeModelCatalog,
    route_ref: &ModelRouteRef,
) -> anyhow::Result<ProviderCandidate> {
    routing::build_candidate_with_catalog(&config.into(), catalog, route_ref)
}
