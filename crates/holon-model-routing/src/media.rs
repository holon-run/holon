//! Operation-scoped media discovery. Model support is not execution authority.

use holon_config::{ResolvedModelCapabilities, ResolvedProviderEndpointConfig};
use holon_model_catalog::{
    ModelMetadataField, ModelMetadataOrigin, ModelModality, ResolvedRuntimeModelPolicy,
};

use holon_provider::provider::image_generation::resolve_image_generation_contract;

pub use holon_domain::{
    MediaModelCapabilities, MediaOperation, MediaOperationAvailability, MediaProviderCapabilities,
    MediaSupport, MediaToolDefaults,
};

fn model_support(
    value: bool,
    field: ModelMetadataField,
    policy: &ResolvedRuntimeModelPolicy,
) -> MediaSupport {
    if value {
        MediaSupport::Supported
    } else {
        match policy.evidence.source_for(field) {
            None
            | Some(ModelMetadataOrigin::UnknownFallback | ModelMetadataOrigin::RuntimeDefault) => {
                MediaSupport::Unknown
            }
            Some(_) => MediaSupport::Unsupported,
        }
    }
}

fn operation_availability(
    model: MediaSupport,
    transport_supports: bool,
    available: bool,
    unavailable_reason: Option<&str>,
) -> MediaOperationAvailability {
    let support = if !transport_supports {
        MediaSupport::Unsupported
    } else {
        model
    };
    let reason = if !transport_supports {
        Some("media_transport_unsupported")
    } else if model == MediaSupport::Unsupported {
        Some("media_capability_mismatch")
    } else if model == MediaSupport::Unknown {
        Some("media_capability_unknown")
    } else if !available {
        Some(unavailable_reason.unwrap_or("model_route_unavailable"))
    } else {
        None
    };
    MediaOperationAvailability {
        support,
        call_selectable: support == MediaSupport::Supported && available,
        unavailable_reason: reason.map(ToString::to_string),
    }
}

pub fn resolved_media_capabilities(
    endpoint: Option<&ResolvedProviderEndpointConfig>,
    policy: &ResolvedRuntimeModelPolicy,
    capabilities: Option<&ResolvedModelCapabilities>,
    available: bool,
    unavailable_reason: Option<&str>,
) -> MediaModelCapabilities {
    // The intrinsic projection precedes transport constraints; a missing lowering
    // must not turn "model accepts images" into "model does not accept images".
    let image_input = model_support(
        capabilities
            .map(|caps| {
                caps.intrinsic
                    .input_modalities
                    .contains(&ModelModality::Image)
            })
            .unwrap_or(policy.capabilities.image_input),
        ModelMetadataField::ImageInput,
        policy,
    );
    let image_output = model_support(
        capabilities
            .map(|caps| {
                caps.intrinsic
                    .output_modalities
                    .contains(&ModelModality::Image)
            })
            .unwrap_or(policy.capabilities.image_generation),
        ModelMetadataField::ImageGeneration,
        policy,
    );
    let transport = endpoint.map(|endpoint| endpoint.runtime_config.transport);
    MediaModelCapabilities {
        image_input,
        image_output,
        view_image: operation_availability(
            image_input,
            transport.is_some_and(|kind| kind.supports_view_image_observation_generation()),
            available,
            unavailable_reason,
        ),
        generate_image: operation_availability(
            image_output,
            transport.is_some_and(|kind| kind.supports_image_generation()),
            available,
            unavailable_reason,
        ),
        image_generation_contract: endpoint
            .filter(|_| image_output == MediaSupport::Supported)
            .map(|endpoint| {
                let route = holon_config::ModelRouteRef::new(
                    endpoint.provider.clone(),
                    endpoint.endpoint.clone(),
                    policy.model_ref.model.clone(),
                );
                resolve_image_generation_contract(
                    &route,
                    &endpoint.runtime_config,
                    capabilities
                        .map(|caps| caps.image_output)
                        .unwrap_or(policy.capabilities.image_generation),
                )
            }),
    }
}

#[cfg(test)]
mod tests;
