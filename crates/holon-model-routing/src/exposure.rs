use holon_domain::model_values::{provider_definition, ProviderSurface};

use holon_config::{HolonConfigFile, ProviderRuntimeConfig};

/// Where a materialized provider entry belongs in the configuration and
/// display surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderExposure {
    /// First-class provider, shown in the default list.
    Primary,
    /// Internal protocol sub-endpoint the user configured explicitly; shown in
    /// the advanced section instead of the default list.
    Advanced,
}

impl ProviderExposure {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Advanced => "advanced",
        }
    }
}

/// Single projection deciding whether a provider entry is exposed.
///
/// Every consumer (runtime config surface, `config providers list`, onboarding)
/// reads this function instead of re-deriving visibility, so the declared
/// [`ProviderSurface`] stays the only source of truth.
///
/// `None` means the entry is routable but not shown until the user configures
/// it explicitly.
pub fn provider_exposure(
    config: &HolonConfigFile,
    provider: &ProviderRuntimeConfig,
) -> Option<ProviderExposure> {
    match provider_definition(provider.id.as_str()).map(|definition| definition.surface) {
        // Providers without a built-in definition are user-declared.
        None => Some(ProviderExposure::Primary),
        Some(ProviderSurface::Primary) => Some(ProviderExposure::Primary),
        Some(ProviderSurface::SubEndpoint { .. }) => {
            explicitly_configured(config, provider).then_some(ProviderExposure::Advanced)
        }
    }
}

/// A sub-endpoint is exposed only when the user configured it, either through
/// the inheriting `providers.<parent>.endpoints.<endpoint>` form or the legacy
/// flat `providers.<sub-id>` form.
fn explicitly_configured(config: &HolonConfigFile, provider: &ProviderRuntimeConfig) -> bool {
    let stored = &config.providers;
    stored.contains_key(&provider.id)
        || stored
            .get(&provider.route_provider)
            .is_some_and(|parent| parent.endpoints.contains_key(&provider.route_endpoint))
}

#[cfg(test)]
mod tests;
