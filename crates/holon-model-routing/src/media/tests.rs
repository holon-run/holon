use super::*;

#[test]
fn unavailable_and_unknown_are_not_conflated() {
    let unavailable = operation_availability(
        MediaSupport::Supported,
        true,
        false,
        Some("credential_missing"),
    );
    assert_eq!(unavailable.support, MediaSupport::Supported);
    assert!(!unavailable.call_selectable);
    assert_eq!(
        unavailable.unavailable_reason.as_deref(),
        Some("credential_missing")
    );
    let unknown = operation_availability(MediaSupport::Unknown, true, true, None);
    assert_eq!(unknown.support, MediaSupport::Unknown);
    assert!(!unknown.call_selectable);
    let transport = operation_availability(MediaSupport::Supported, false, true, None);
    assert_eq!(transport.support, MediaSupport::Unsupported);
}

#[test]
fn provider_support_means_at_least_one_observed_route() {
    let mut supported = MediaModelCapabilities::default();
    supported.image_input = MediaSupport::Supported;
    supported.view_image = operation_availability(MediaSupport::Supported, true, true, None);
    let unknown = MediaModelCapabilities::default();
    let summary = MediaProviderCapabilities::aggregate([&supported, &unknown]);
    assert_eq!(summary.image_input, MediaSupport::Supported);
    assert_eq!(summary.image_output, MediaSupport::Unknown);
    assert_eq!(summary.view_image_selectable_models, 1);
    assert_eq!(summary.observed_routes, 2);
    assert!(!summary.inventory_complete);
    assert_eq!(
        MediaProviderCapabilities::aggregate([]).image_input,
        MediaSupport::Unknown
    );
}

#[test]
fn denied_tools_preserve_model_support_but_are_not_candidates() {
    let mut model = MediaModelCapabilities::default();
    model.image_input = MediaSupport::Supported;
    model.view_image = operation_availability(MediaSupport::Supported, true, true, None);
    model.deny_tool_access();
    assert_eq!(model.image_input, MediaSupport::Supported);
    assert!(!model.operation(MediaOperation::ViewImage).call_selectable);
    assert_eq!(
        model.view_image.unavailable_reason.as_deref(),
        Some("agent_capability_not_allowed")
    );
}
