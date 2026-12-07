use crate::config::{AppConfig, ProviderRuntimeConfig};
pub(crate) use holon_model_routing::exposure::ProviderExposure;

pub(crate) fn provider_exposure(
    config: &AppConfig,
    provider: &ProviderRuntimeConfig,
) -> Option<ProviderExposure> {
    holon_model_routing::exposure::provider_exposure(&config.stored_config, provider)
}
