use super::*;
use chrono::Utc;

fn status(
    state: ModelDiscoveryCacheState,
    supports_auto_refresh: bool,
) -> ModelDiscoveryCacheStatus {
    ModelDiscoveryCacheStatus {
        provider: ProviderId::parse("my-gateway").unwrap(),
        endpoint: holon_provider::config::ProviderEndpointId::default_endpoint(),
        state,
        supports_auto_refresh,
        credential_configured: true,
        refresh_in_flight: false,
        fetched_at: Some(Utc::now()),
        age_seconds: Some(10),
        ttl_seconds: 86_400,
        model_count: 0,
    }
}

#[test]
fn unusable_discovery_cache_explains_reason_and_refresh_command() {
    let provider = ProviderId::parse("my-gateway").unwrap();
    for (state, reason) in [
        (
            ModelDiscoveryCacheState::Missing,
            "has no model discovery cache yet",
        ),
        (
            ModelDiscoveryCacheState::Stale,
            "has a stale model discovery cache",
        ),
        (
            ModelDiscoveryCacheState::Unauthenticated,
            "is not authenticated for model discovery",
        ),
    ] {
        let hint = model_catalog_rejection_hint_for(&provider, &status(state, true))
            .expect("actionable hint");
        assert_eq!(
                hint,
                format!(
                    "provider my-gateway {reason}; run `holon config models refresh --provider my-gateway` to discover the gateway's models, or register this model under models.catalog"
                )
            );
    }
}

#[test]
fn fresh_or_unsupported_status_keeps_the_generic_hint() {
    let provider = ProviderId::parse("my-gateway").unwrap();
    assert!(model_catalog_rejection_hint_for(
        &provider,
        &status(ModelDiscoveryCacheState::Fresh, true)
    )
    .is_none());
    assert!(model_catalog_rejection_hint_for(
        &provider,
        &status(ModelDiscoveryCacheState::Missing, false)
    )
    .is_none());
    assert!(model_catalog_rejection_hint_for(
        &provider,
        &status(ModelDiscoveryCacheState::Unsupported, true)
    )
    .is_none());
}
