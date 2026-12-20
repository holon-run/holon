use super::*;
use crate::types::{
    CallbackDeliveryMode, ExternalTriggerRecord, ExternalTriggerScope, ExternalTriggerStatus,
};

fn record(
    status: ExternalTriggerStatus,
    token: Option<&str>,
    token_hash: &str,
) -> ExternalTriggerRecord {
    ExternalTriggerRecord {
        external_trigger_id: "trigger-1".to_string(),
        target_agent_id: "agent-1".to_string(),
        scope: ExternalTriggerScope::Agent,
        delivery_mode: CallbackDeliveryMode::WakeHint,
        token: token.map(ToString::to_string),
        token_hash: token_hash.to_string(),
        status,
        created_at: chrono::Utc::now(),
        revoked_at: None,
        last_delivered_at: None,
        delivery_count: 0,
    }
}

#[test]
fn reveal_decision_requires_active_token_and_matching_hash() {
    let hash = crate::callbacks::hash_callback_token("secret-token");

    let active = evaluate_external_trigger_reveal(&record(
        ExternalTriggerStatus::Active,
        Some("secret-token"),
        &hash,
    ));
    assert!(matches!(
        active,
        ExternalTriggerRevealDecision::Reveal { ref token } if token == "secret-token"
    ));

    let revoked = evaluate_external_trigger_reveal(&record(
        ExternalTriggerStatus::Revoked,
        Some("secret-token"),
        &hash,
    ));
    assert!(matches!(
        revoked,
        ExternalTriggerRevealDecision::TriggerNotActive
    ));

    let missing =
        evaluate_external_trigger_reveal(&record(ExternalTriggerStatus::Active, None, &hash));
    assert!(matches!(
        missing,
        ExternalTriggerRevealDecision::TokenUnavailable
    ));

    let empty =
        evaluate_external_trigger_reveal(&record(ExternalTriggerStatus::Active, Some(""), &hash));
    assert!(matches!(
        empty,
        ExternalTriggerRevealDecision::TokenUnavailable
    ));

    let mismatched = evaluate_external_trigger_reveal(&record(
        ExternalTriggerStatus::Active,
        Some("other-token"),
        &hash,
    ));
    assert!(matches!(
        mismatched,
        ExternalTriggerRevealDecision::TokenUnavailable
    ));
}

#[test]
fn external_trigger_cursor_round_trips_and_rejects_malformed_input() {
    let encoded = encode_external_trigger_cursor("2026-11-19T04:00:00.000Z", "trigger-1");
    let decoded = decode_external_trigger_cursor(&encoded).expect("cursor decodes");
    assert_eq!(decoded.0, "2026-11-19T04:00:00.000Z");
    assert_eq!(decoded.1, "trigger-1");

    assert!(decode_external_trigger_cursor("not-base64!!").is_none());
    assert!(decode_external_trigger_cursor("aGk").is_none());
    let empty_pair = encode_external_trigger_cursor("", "");
    assert!(decode_external_trigger_cursor(&empty_pair).is_none());
}

#[test]
fn external_trigger_fingerprint_takes_sixteen_lowercase_hex_chars() {
    assert_eq!(
        external_trigger_fingerprint(&"a".repeat(64)),
        "a".repeat(16)
    );
    assert_eq!(external_trigger_fingerprint("short"), "short");
}

/// `/health` is the unauthenticated listen-first probe (#4713): while
/// startup recovery is in flight it answers 200 with a structured
/// starting phase instead of refusing connections, and the phase names
/// are fixed contract asserted here.
#[tokio::test]
async fn health_route_reports_starting_phase_then_ready_without_token() {
    use crate::daemon::RuntimeStartupPhase;
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4","fallbacks":[]}}"#,
    )
    .unwrap();
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    for provider in config.providers.values_mut() {
        provider.credential = None;
        provider.codex_home = None;
    }
    let host = RuntimeHost::new_with_provider(
        config.clone(),
        Arc::new(crate::provider::StubProvider::new("unused")),
    )
    .unwrap();
    // `RuntimeServiceHandle` needs a DaemonConfig; AppConfig implements it.
    let runtime_service = crate::daemon::RuntimeServiceHandle::new_starting(&config).unwrap();
    let state = crate::http::AppState::for_tcp_with_runtime_service(
        host.clone(),
        Some(runtime_service.clone()),
    );

    let send = |state: crate::http::AppState| async move {
        let response = crate::http::router(state)
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/health")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        (status, value)
    };

    // Starting window: unauthenticated, HTTP 200, structured phase.
    let (status, body) = send(state).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["healthy"], false);
    assert_eq!(body["startup"]["phase"], "starting");
    assert!(body["startup"]["phase_elapsed_ms"].is_u64());
    assert!(body["startup"]["elapsed_ms"].is_u64());
    assert_eq!(body["startup"]["progress"]["pending"], 0);

    // Reconciling phase is published under its fixed name.
    runtime_service.set_startup_phase(RuntimeStartupPhase::PreparingDefaultAgent);
    let (status, body) = send(crate::http::AppState::for_tcp_with_runtime_service(
        host.clone(),
        Some(runtime_service.clone()),
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["startup"]["phase"], "preparing_default_agent");

    // Ready is terminal and healthy flips on the same handle.
    runtime_service.mark_healthy();
    let (status, body) = send(crate::http::AppState::for_tcp_with_runtime_service(
        host.clone(),
        Some(runtime_service.clone()),
    ))
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["healthy"], true);
    assert_eq!(body["startup"]["phase"], "ready");

    host.shutdown().await.unwrap();
}
