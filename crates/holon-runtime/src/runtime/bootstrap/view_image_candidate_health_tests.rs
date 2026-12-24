use super::*;

use crate::config::ResolvedViewImageVisionSelection;
use crate::types::{ViewImageSelectedMode, ViewImageVisionCandidate, ViewImageVisionSelection};

fn candidate(
    provider: &str,
    model: &str,
    model_ref: &str,
    reason: &str,
) -> ViewImageVisionCandidate {
    ViewImageVisionCandidate {
        provider: provider.to_string(),
        model: model.to_string(),
        model_ref: model_ref.to_string(),
        image_input: true,
        reason: reason.to_string(),
    }
}

fn configured_selection(
    candidates: Vec<ViewImageVisionCandidate>,
) -> ResolvedViewImageVisionSelection {
    let selection = ViewImageVisionSelection {
        selected_mode: ViewImageSelectedMode::NativeImageWithObservation,
        requested_model: None,
        resolved_model: Some("openai@default/vision-a".to_string()),
        selection_source: Some("automatic".to_string()),
        contract_version: Some(crate::config::VIEW_IMAGE_CONTRACT_VERSION.to_string()),
        vision_provider: Some("openai".to_string()),
        vision_model: Some("vision-a".to_string()),
        selection_reason: "current_primary_model_supports_image_input".to_string(),
        primary_provider: Some("openai".to_string()),
        primary_model: Some("vision-a".to_string()),
        candidates,
    };
    ResolvedViewImageVisionSelection {
        selected_route: Some(ModelRouteRef::parse_compatible("openai@default/vision-a").unwrap()),
        primary_route: ModelRouteRef::parse_compatible("openai@default/vision-a").unwrap(),
        selection,
    }
}

fn two_candidates() -> ResolvedViewImageVisionSelection {
    configured_selection(vec![
        candidate(
            "openai",
            "vision-a",
            "openai@default/vision-a",
            VIEW_IMAGE_SUPPORTED_CANDIDATE_REASON,
        ),
        candidate(
            "anthropic",
            "vision-b",
            "anthropic@default/vision-b",
            VIEW_IMAGE_SUPPORTED_CANDIDATE_REASON,
        ),
    ])
}

#[test]
fn explicit_view_image_health_does_not_reset_or_advance_automatic_candidates() {
    let now = Instant::now();
    let mut health = ViewImageCandidateHealth::default();
    let automatic = two_candidates();
    health.record_protocol_failure(&automatic, now);
    let mut explicit = automatic.clone();
    explicit.selection.selection_source = Some("explicit_call".to_string());
    explicit.selected_route =
        Some(ModelRouteRef::parse_compatible("anthropic@default/vision-b").unwrap());
    explicit.selection.candidates.truncate(1);
    health.record_protocol_failure(&explicit, now);
    health.record_protocol_failure(&explicit, now);
    assert_eq!(health.candidate_refs.len(), 2);
    assert_eq!(
        health.failures[automatic.selected_route.as_ref().unwrap()].consecutive_protocol_failures,
        1,
    );
    assert_eq!(
        health
            .select_candidate(automatic.clone(), now)
            .selected_route,
        automatic.selected_route,
    );
    health.record_success(&explicit);
    assert!(health.explicit_failures.is_empty());
    assert_eq!(
        health.failures[automatic.selected_route.as_ref().unwrap()].consecutive_protocol_failures,
        1,
    );
}

#[test]
fn repeated_validation_failures_cool_candidate_and_successful_fallback_decays_it() {
    let now = Instant::now();
    let mut health = ViewImageCandidateHealth::default();
    let primary = two_candidates();

    assert_eq!(
        health
            .record_protocol_failure(&primary, now)
            .unwrap()
            .consecutive_protocol_failures,
        1
    );
    assert_eq!(
        health
            .select_candidate(primary.clone(), now)
            .selected_route
            .as_ref()
            .map(ModelRouteRef::as_string)
            .as_deref(),
        Some("openai@default/vision-a")
    );

    let opened = health.record_protocol_failure(&primary, now).unwrap();
    assert!(opened.circuit_open);
    assert_eq!(opened.cooldown_seconds, 5 * 60);
    let fallback = health.select_candidate(primary.clone(), now);
    assert_eq!(
        fallback
            .selected_route
            .as_ref()
            .map(ModelRouteRef::as_string),
        Some("anthropic@default/vision-b".to_string())
    );
    assert_eq!(
        fallback.selection.selected_mode,
        ViewImageSelectedMode::VisionAdapter
    );
    assert_eq!(
        fallback.selection.selection_reason,
        VIEW_IMAGE_CANDIDATE_COOLDOWN_FALLBACK_REASON
    );
    assert!(!should_refresh_view_image_discovery(&fallback));

    health.record_success(&fallback);
    health.record_success(&fallback);
    assert_eq!(
        health
            .failures
            .get(&ModelRouteRef::parse_compatible("openai@default/vision-a").unwrap())
            .unwrap()
            .consecutive_protocol_failures,
        0
    );
    assert_eq!(
        health
            .select_candidate(primary.clone(), now + Duration::from_secs(299))
            .selected_route
            .as_ref()
            .map(ModelRouteRef::as_string),
        Some("anthropic@default/vision-b".to_string())
    );
    let recovered_candidate =
        health.select_candidate(primary.clone(), now + Duration::from_secs(301));
    assert_eq!(
        recovered_candidate
            .selected_route
            .as_ref()
            .map(ModelRouteRef::as_string),
        Some("openai@default/vision-a".to_string())
    );
    health.record_success(&recovered_candidate);
    let next_failure = health
        .record_protocol_failure(&recovered_candidate, now + Duration::from_secs(302))
        .unwrap();
    assert_eq!(next_failure.consecutive_protocol_failures, 1);
    assert!(!next_failure.circuit_open);
}

#[test]
fn candidate_list_changes_reset_health_without_admitting_unsupported_routes() {
    let now = Instant::now();
    let mut health = ViewImageCandidateHealth::default();
    let initial = two_candidates();
    health.record_protocol_failure(&initial, now);
    health.record_protocol_failure(&initial, now);
    assert_eq!(
        health
            .select_candidate(initial.clone(), now)
            .selected_route
            .as_ref()
            .map(ModelRouteRef::as_string),
        Some("anthropic@default/vision-b".to_string())
    );

    let changed = configured_selection(vec![
        candidate(
            "openai",
            "vision-a",
            "openai@default/vision-a",
            VIEW_IMAGE_SUPPORTED_CANDIDATE_REASON,
        ),
        candidate(
            "custom",
            "vision-c",
            "custom@default/vision-c",
            "provider_transport_unsupported_for_view_image_observation",
        ),
    ]);
    assert_eq!(
        health
            .select_candidate(changed.clone(), now)
            .selected_route
            .as_ref()
            .map(ModelRouteRef::as_string)
            .as_deref(),
        Some("openai@default/vision-a")
    );
    health.record_protocol_failure(&changed, now);
    health.record_protocol_failure(&changed, now);
    let unavailable = health.select_candidate(changed, now);
    assert_eq!(
        unavailable.selection.selected_mode,
        ViewImageSelectedMode::Unavailable
    );
    assert_eq!(unavailable.selected_route, None);
    assert_eq!(
        unavailable.selection.selection_reason,
        VIEW_IMAGE_ALL_CANDIDATES_COOLING_REASON
    );
    assert!(!should_refresh_view_image_discovery(&unavailable));

    let mut no_candidates = configured_selection(Vec::new());
    no_candidates.selection.selected_mode = ViewImageSelectedMode::Unavailable;
    no_candidates.selection.vision_provider = None;
    no_candidates.selection.vision_model = None;
    no_candidates.selection.selection_reason = "no_configured_view_image_candidates".to_string();
    no_candidates.selected_route = None;
    assert!(should_refresh_view_image_discovery(&no_candidates));
}

#[tokio::test]
async fn fresh_runtime_state_does_not_inherit_candidate_cooldowns() {
    let selection = two_candidates();
    let runtime_dir = tempfile::tempdir().unwrap();
    let workspace_dir = tempfile::tempdir().unwrap();
    let previous_runtime = RuntimeHandle::new(
        "default",
        runtime_dir.path().to_path_buf(),
        workspace_dir.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        ContextConfig::default(),
    )
    .unwrap();
    previous_runtime
        .record_view_image_candidate_protocol_failure(&selection)
        .await;
    previous_runtime
        .record_view_image_candidate_protocol_failure(&selection)
        .await;
    assert_eq!(
        previous_runtime
            .select_healthy_view_image_candidate(selection.clone())
            .await
            .selected_route
            .as_ref()
            .map(ModelRouteRef::as_string)
            .as_deref(),
        Some("anthropic@default/vision-b")
    );

    drop(previous_runtime);
    let restarted_runtime = RuntimeHandle::new(
        "default",
        runtime_dir.path().to_path_buf(),
        workspace_dir.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        ContextConfig::default(),
    )
    .unwrap();
    assert_eq!(
        restarted_runtime
            .select_healthy_view_image_candidate(selection)
            .await
            .selected_route
            .as_ref()
            .map(ModelRouteRef::as_string)
            .as_deref(),
        Some("openai@default/vision-a")
    );
}

#[tokio::test]
async fn concurrent_protocol_failures_update_candidate_health_atomically() {
    let runtime_dir = tempfile::tempdir().unwrap();
    let workspace_dir = tempfile::tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        runtime_dir.path().to_path_buf(),
        workspace_dir.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        ContextConfig::default(),
    )
    .unwrap();
    let selection = two_candidates();

    let (first, second) = tokio::join!(
        runtime.record_view_image_candidate_protocol_failure(&selection),
        runtime.record_view_image_candidate_protocol_failure(&selection)
    );
    let mut counts = [
        first.unwrap().consecutive_protocol_failures,
        second.unwrap().consecutive_protocol_failures,
    ];
    counts.sort_unstable();
    assert_eq!(counts, [1, 2]);
    assert_eq!(
        runtime
            .select_healthy_view_image_candidate(selection)
            .await
            .selected_route
            .as_ref()
            .map(ModelRouteRef::as_string)
            .as_deref(),
        Some("anthropic@default/vision-b")
    );
}
