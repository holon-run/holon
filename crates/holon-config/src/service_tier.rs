use super::*;

pub use holon_domain::model_values::ServiceTier;

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ModelRouteOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_tier: Option<ServiceTier>,
}

#[derive(Debug, thiserror::Error)]
pub enum ServiceTierValidationError {
    #[error("model route {0} does not support service_tier")]
    UnsupportedRoute(String),
    #[error(
        "model route {route} does not support service_tier '{requested}'; supported values: \
         {supported}"
    )]
    UnsupportedValue {
        route: String,
        requested: String,
        supported: String,
    },
}

impl ServiceTierValidationError {
    #[doc(hidden)]
    pub fn new(route: String) -> Self {
        Self::UnsupportedRoute(route)
    }
}

impl ResolvedModelRoute {
    pub fn validate_service_tier(&self, tier: ServiceTier) -> Result<()> {
        let declared = self
            .capabilities
            .endpoint
            .accepted_parameters
            .iter()
            .find(|p| p.name == "service_tier")
            .map(|parameter| parameter.allowed_values.as_slice());
        validate_declared_service_tier(&self.route_ref.as_string(), declared, tier)
    }
}

/// Validate a tier against the contract the route advertises.
///
/// Validating against the same `allowed_values` clients read keeps one source
/// of truth: a tier cannot be accepted while the route advertises fewer tiers.
#[doc(hidden)]
pub fn validate_declared_service_tier(
    route: &str,
    declared_allowed_values: Option<&[String]>,
    tier: ServiceTier,
) -> Result<()> {
    let Some(allowed_values) = declared_allowed_values else {
        return Err(ServiceTierValidationError::UnsupportedRoute(route.to_string()).into());
    };
    let requested = tier.preference_value();
    if allowed_values.iter().any(|value| value == requested) {
        return Ok(());
    }
    Err(ServiceTierValidationError::UnsupportedValue {
        route: route.to_string(),
        requested: requested.to_string(),
        supported: allowed_values.join(", "),
    }
    .into())
}

/// Service tiers a single route advertises, independent of each other.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SupportedServiceTiers {
    pub fast: bool,
    pub ultrafast: bool,
}

impl SupportedServiceTiers {
    pub fn is_empty(&self) -> bool {
        !self.fast && !self.ultrafast
    }

    /// Preference values for `accepted_parameters.allowed_values`.
    ///
    /// `default` is always available where `service_tier` is declared at all.
    pub fn allowed_values(&self) -> Vec<String> {
        let mut values = vec![ServiceTier::Default.preference_value().to_string()];
        if self.fast {
            values.push(ServiceTier::Fast.preference_value().to_string());
        }
        if self.ultrafast {
            values.push(ServiceTier::Ultrafast.preference_value().to_string());
        }
        values
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServiceTierEndpoint {
    OpenAiApi,
    OpenAiCodex,
}

/// Fast and Ultrafast model lists stay separate on purpose: one is not a
/// superset of the other, and #4460 owns collapsing them into catalog metadata.
const FAST_MODELS: &[&str] = &[
    "gpt-6.2-sol",
    "gpt-6.2-astra",
    "gpt-6.3-astra",
    "gpt-6.1-sol",
    "gpt-6.1-terra",
    "gpt-6-astra",
    "gpt-6-sol",
    "gpt-6-luna",
    "gpt-5.6-sol",
    "gpt-5.5",
];

const ULTRAFAST_MODELS: &[&str] = &["gpt-6.2-sol", "gpt-6.2-astra", "gpt-6-astra", "gpt-6.1-sol"];

fn service_tier_endpoint(
    route: &ModelRouteRef,
    endpoint: &ProviderRuntimeConfig,
) -> Option<ServiceTierEndpoint> {
    // Sharing an OpenAI wire family does not imply sharing its service tiers.
    let url = url::Url::parse(&endpoint.base_url).ok()?;
    match (route.provider.as_str(), endpoint.transport) {
        ("openai-codex", ProviderTransportKind::OpenAiCodexResponses)
            if url.scheme() == "https"
                && url.host_str() == Some("chatgpt.com")
                && url.path().trim_end_matches('/') == "/backend-api/codex" =>
        {
            Some(ServiceTierEndpoint::OpenAiCodex)
        }
        (
            "openai",
            ProviderTransportKind::OpenAiResponses | ProviderTransportKind::OpenAiChatCompletions,
        ) if url.scheme() == "https"
            && url.host_str() == Some("api.openai.com")
            && url.path().trim_end_matches('/') == "/v1" =>
        {
            Some(ServiceTierEndpoint::OpenAiApi)
        }
        _ => None,
    }
}

#[doc(hidden)]
pub fn supported_service_tiers(
    route: &ModelRouteRef,
    endpoint: &ProviderRuntimeConfig,
) -> SupportedServiceTiers {
    let Some(endpoint_kind) = service_tier_endpoint(route, endpoint) else {
        return SupportedServiceTiers::default();
    };
    let model = route.model.as_str();
    let ultrafast = match endpoint_kind {
        // Codex Ultrafast is not verified against the live backend, so it stays
        // undeclared instead of advertising a tier the route cannot confirm.
        ServiceTierEndpoint::OpenAiCodex => false,
        ServiceTierEndpoint::OpenAiApi => ULTRAFAST_MODELS.contains(&model),
    };
    SupportedServiceTiers {
        fast: FAST_MODELS.contains(&model),
        ultrafast,
    }
}

pub fn validate_model_route_options(catalog: &RuntimeModelCatalog) -> Result<()> {
    for (key, options) in &catalog.route_options {
        let route_ref = ModelRouteRef::parse(key)?;
        if catalog.canonicalize_model_route_ref(&route_ref).as_string() != *key {
            return Err(anyhow!(
                "model.route_options key must be a canonical model route: {key}"
            ));
        }
        let route = catalog
            .resolve_explicit_model_route(
                &ContextConfig::default(),
                &route_ref,
                ModelRouteCapability::Turn,
            )
            .ok_or_else(|| anyhow!("model.route_options route is not configured: {key}"))?;
        if let Some(tier) = options.service_tier {
            route.validate_service_tier(tier)?;
        }
    }
    // `models.routes` keys must reference an existing provider endpoint. An
    // unknown endpoint is a configuration error, not something to silently
    // ignore, otherwise the cache override applies to a route that can never
    // resolve.
    for route_ref in catalog.model_route_overrides.keys() {
        catalog
            .try_resolve_explicit_model_metadata(&ContextConfig::default(), route_ref)
            .map_err(|error| {
                anyhow!(
                    "invalid models.routes key {}: {error}",
                    route_ref.as_string()
                )
            })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
