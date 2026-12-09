use std::collections::HashSet;

use holon_model_routing::diagnostics as routing;
use holon_provider::{
    model_discovery::{probe_llamacpp_models, provider_models_url},
    provider::sanitize_transport_url,
};
use serde_json::{json, Value};

use crate::{
    config::{
        resolved_provider_discovery, AppConfig, ModelRouteRef, ProviderId, ProviderRuntimeConfig,
    },
    onboarding::{onboarding_report, search_diagnostics},
    types::{ModelProviderEntry, ProviderModelEntry, ResolvedModelAvailability},
};

pub(crate) use routing::provider_models_from_availability_for_runtime;

pub fn provider_doctor(config: &AppConfig) -> Value {
    routing::provider_doctor(
        &config.into(),
        || json!(onboarding_report(config)),
        || json!(search_diagnostics(config)),
    )
}

pub async fn llamacpp_discovery_doctor(
    config: &AppConfig,
    provider: &ProviderRuntimeConfig,
) -> Value {
    let source_url = provider_models_url(provider, None)
        .ok()
        .map(|url| sanitize_transport_url(&url));
    let base_url = reqwest::Url::parse(&provider.base_url)
        .ok()
        .map(|url| sanitize_transport_url(url.as_str()));
    let mut discovery = json!({
        "endpoint": provider.route_endpoint.as_str(),
        "base_url": base_url,
        "method": "GET",
        "url": source_url,
        "messages": "not_verified",
        "tool_calls": "not_verified",
        "template_tool_support": "unknown",
    });
    if let Some(warning) = provider.unauthenticated_cleartext_remote_warning() {
        discovery["warning"] = json!(warning);
    }

    let models = if resolved_provider_discovery(&config.stored_config, provider)
        .is_some_and(|discovery| discovery.is_disabled())
    {
        discovery["status"] = json!("disabled");
        Vec::new()
    } else {
        match probe_llamacpp_models(provider).await {
            Ok(models) => {
                discovery["status"] = json!("verified");
                routing::probed_model_availability(&config.into(), provider, models)
            }
            Err(error) => {
                discovery["status"] = json!("failed");
                discovery["failure_kind"] = json!(error.kind());
                discovery["error"] = json!(format!(
                    "{error} at {}; check llama-server --port and Holon's base_url",
                    source_url
                        .as_deref()
                        .or(base_url.as_deref())
                        .unwrap_or("the configured endpoint")
                ));
                Vec::new()
            }
        }
    };
    json!({
        "discovery": discovery,
        "model_availability": models,
    })
}

pub fn resolved_model_availability(config: &AppConfig) -> Vec<ResolvedModelAvailability> {
    routing::resolved_model_availability(&config.into())
}

pub fn resolved_model_availability_with_explicit_refreshes(
    config: &AppConfig,
    providers: &HashSet<ProviderId>,
) -> Vec<ResolvedModelAvailability> {
    routing::resolved_model_availability_with_explicit_refreshes(&config.into(), providers)
}

pub fn resolved_route_availability(
    config: &AppConfig,
    route_ref: &ModelRouteRef,
) -> Option<ResolvedModelAvailability> {
    routing::resolved_route_availability(&config.into(), route_ref)
}

pub fn resolved_model_providers(config: &AppConfig) -> Vec<ModelProviderEntry> {
    routing::resolved_model_providers(&config.into())
}

pub(crate) fn resolved_model_providers_from_availability_for_runtime(
    config: Option<&AppConfig>,
    models: &[ResolvedModelAvailability],
) -> Vec<ModelProviderEntry> {
    routing::resolved_model_providers_from_availability_for_runtime(
        config.map(Into::into).as_ref(),
        models,
    )
}

pub fn resolved_provider_models(config: &AppConfig, provider: &str) -> Vec<ProviderModelEntry> {
    routing::resolved_provider_models(&config.into(), provider)
}

pub fn resolved_models(config: &AppConfig) -> Vec<ProviderModelEntry> {
    routing::resolved_models(&config.into())
}

#[cfg(all(test, holon_lib_test_shard = "c"))]
mod tests {
    use super::*;
    use crate::provider::tests::support::test_config;

    #[test]
    fn provider_doctor_includes_onboarding_report_contract() {
        let fixture = test_config("openai/gpt-5.4", &[], Some("openai-key"), None, false);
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
}
