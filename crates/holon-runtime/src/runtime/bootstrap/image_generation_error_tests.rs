use super::*;
use crate::provider::{
    provider_transport_error_with_code, ProviderFailureClassification, ProviderFailureKind,
    ProviderTransportDiagnostics, RetryDisposition,
};
use serde_json::json;

#[test]
fn image_errors_distinguish_refresh_from_image_parameter_rejection() {
    let route = ModelRouteRef::parse_compatible("openai-codex@default/gpt-test").unwrap();
    for (stage, status, kind, expected_code) in [
        (
            "oauth_refresh",
            400,
            ProviderFailureKind::AuthError,
            "image_generation_failed",
        ),
        (
            "oauth_refresh",
            503,
            ProviderFailureKind::Unknown,
            "image_generation_failed",
        ),
        (
            "response",
            400,
            ProviderFailureKind::Unknown,
            "provider_image_parameter_rejected",
        ),
        (
            "response",
            422,
            ProviderFailureKind::Unknown,
            "provider_image_parameter_rejected",
        ),
    ] {
        let diagnostics: ProviderTransportDiagnostics = serde_json::from_value(json!({
            "stage": stage,
            "provider": "openai-codex",
            "status": status,
            "source_chain": ["OAuth refresh rejected with HTTP 400 (refresh_failed)"]
        }))
        .unwrap();
        let error = provider_transport_error_with_code(
            ProviderFailureClassification {
                kind,
                disposition: RetryDisposition::FailFast,
            },
            None,
            Some(status),
            Some(diagnostics),
            "private-upstream-payload",
        )
        .context("image request failed");
        let mapped = image_generation_tool_error(&error, &route);
        assert_eq!(mapped.kind, expected_code);
        assert_eq!(mapped.details.as_ref().unwrap()["http_status"], status);
        assert_eq!(mapped.details.as_ref().unwrap()["route"], route.as_string());
        if stage == "oauth_refresh" {
            assert!(mapped.message.contains("refresh_failed"));
            assert_eq!(
                mapped
                    .recovery_hint
                    .as_deref()
                    .is_some_and(|hint| hint.contains("sign in again")),
                kind == ProviderFailureKind::AuthError,
            );
        }
        assert!(!serde_json::to_string(&mapped)
            .unwrap()
            .contains("private-upstream-payload"));
    }
}
