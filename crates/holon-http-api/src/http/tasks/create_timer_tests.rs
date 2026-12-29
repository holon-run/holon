//! `POST /api/control/agents/{agent_id}/timers`: predictable request
//! validation is a 400 with a stable code and no timer row, and post-commit
//! failures report the real commit boundary (#6044).
use super::*;
use axum::{body::to_bytes, http::Request};
use tower::ServiceExt;

const AGENT: &str = "create-timer-fixture";
/// Long enough that no timer fires while the test runs.
const QUIET_DURATION_MS: u64 = 3_600_000;

/// Keeps the home directory alive for as long as the runtime is used.
async fn host() -> (tempfile::TempDir, RuntimeHost) {
    let (home, host) = crate::http::tests::control_token_test_host();
    host.create_named_agent(AGENT, None).await.unwrap();
    // Load the runtime now so arming faults does not race the first request.
    host.get_operator_agent(AGENT).await.unwrap();
    (home, host)
}

async fn post(state: &AppState, body: Value) -> (StatusCode, Value) {
    let response = crate::http::router(state.clone())
        .oneshot(
            Request::post(format!("/api/control/agents/{AGENT}/timers"))
                .header("content-type", "application/json")
                .header("authorization", "Bearer secret")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

async fn timer_ids(state: &AppState) -> Vec<String> {
    let response = crate::http::router(state.clone())
        .oneshot(
            Request::get(format!("/api/agents/{AGENT}/timers"))
                .header("authorization", "Bearer secret")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let wire: Value = serde_json::from_slice(&bytes).unwrap();
    wire.as_array()
        .unwrap()
        .iter()
        .map(|timer| timer["id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn predictable_request_errors_are_400_with_stable_codes_and_no_timer_row() {
    let (_home, host) = host().await;
    let state = AppState::for_tcp(host.clone());
    let cases: Vec<(&str, Value, &str)> = vec![
        ("missing duration", json!({}), "timer_duration_required"),
        (
            "unpaired expression",
            json!({"calendar_expression": "0 9 * * *"}),
            "timer_schedule_fields_unpaired",
        ),
        (
            "unpaired timezone",
            json!({"timezone": "UTC"}),
            "timer_schedule_fields_unpaired",
        ),
        (
            "empty expression",
            json!({"calendar_expression": "   ", "timezone": "UTC"}),
            "timer_calendar_expression_empty",
        ),
        (
            "wrong field count",
            json!({"calendar_expression": "0 9 * *", "timezone": "UTC"}),
            "timer_calendar_expression_invalid",
        ),
        (
            "out of range field",
            json!({"calendar_expression": "99 99 * * *", "timezone": "UTC"}),
            "timer_calendar_expression_invalid",
        ),
        (
            "not an expression",
            json!({"calendar_expression": "every tuesday", "timezone": "UTC"}),
            "timer_calendar_expression_invalid",
        ),
        (
            "impossible date",
            json!({"calendar_expression": "0 0 30 2 *", "timezone": "UTC"}),
            "timer_calendar_no_future_occurrence",
        ),
        (
            "expression too long",
            json!({"calendar_expression": format!("0 9 * * {}", "x".repeat(300)), "timezone": "UTC"}),
            "timer_calendar_expression_too_long",
        ),
        (
            "unknown timezone",
            json!({"calendar_expression": "0 9 * * *", "timezone": "Mars/Olympus"}),
            "timer_timezone_invalid",
        ),
        (
            "blank timezone",
            json!({"calendar_expression": "0 9 * * *", "timezone": "  "}),
            "timer_timezone_invalid",
        ),
        (
            "duration deadline overflow",
            json!({"duration_ms": i64::MAX}),
            "timer_duration_out_of_range",
        ),
        (
            "zero interval",
            json!({"duration_ms": QUIET_DURATION_MS, "interval_ms": 0}),
            "timer_interval_invalid",
        ),
        (
            "schedule conflict",
            json!({"duration_ms": QUIET_DURATION_MS, "calendar_expression": "0 9 * * *"}),
            "timer_schedule_conflict",
        ),
        (
            "i64::MAX interval",
            json!({"duration_ms": QUIET_DURATION_MS, "interval_ms": i64::MAX}),
            "timer_interval_out_of_range",
        ),
        (
            "u64::MAX interval",
            json!({"duration_ms": QUIET_DURATION_MS, "interval_ms": u64::MAX}),
            "timer_interval_out_of_range",
        ),
        (
            "invalid content",
            json!({"duration_ms": QUIET_DURATION_MS, "title": "", "instruction": "x"}),
            "invalid_timer_content",
        ),
    ];
    for (label, body, code) in &cases {
        let (status, wire) = post(&state, body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {wire}");
        assert_eq!(wire["code"], *code, "{label}");
        assert_eq!(wire["domain"], "validation", "{label}");
        assert_eq!(wire["retryable"], false, "{label}");
        let text = wire.to_string();
        for leak in [
            "anyhow",
            "crates/",
            "/home/",
            "src/",
            ".rs",
            "injected",
            "Mars/Olympus",
        ] {
            assert!(!text.contains(leak), "{label}: leaked {leak:?} in {text}");
        }
    }
    assert!(
        timer_ids(&state).await.is_empty(),
        "rejected requests must not create timer rows"
    );
    // Malformed wire values keep the framework's existing JSON rejection path
    // (422 `invalid_json`); this change only covers deserialized requests.
    let (status, wire) = post(&state, json!({"duration_ms": -1})).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(wire["code"], "invalid_json");
    assert!(timer_ids(&state).await.is_empty());
}

#[tokio::test]
async fn post_commit_audit_failures_report_the_created_timer() {
    let (_home, host) = host().await;
    let state = AppState::for_tcp(host.clone());
    let runtime = host.get_operator_agent(AGENT).await.unwrap();
    for fault in [
        holon_runtime::runtime::TimerCreationFault::CreatedAudit,
        holon_runtime::runtime::TimerCreationFault::RequestAudit,
    ] {
        runtime.fail_next_timer_creation_for_test(fault);
        let (status, wire) = post(
            &state,
            json!({"duration_ms": QUIET_DURATION_MS, "title": format!("{fault:?}")}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{fault:?}: {wire}");
        assert!(timer_ids(&state)
            .await
            .contains(&wire["id"].as_str().unwrap().to_owned()));
    }
    assert_eq!(timer_ids(&state).await.len(), 2);
}

#[tokio::test]
async fn post_commit_loop_failure_is_committed_and_not_retryable() {
    let (_home, host) = host().await;
    let state = AppState::for_tcp(host.clone());
    let runtime = host.get_operator_agent(AGENT).await.unwrap();
    runtime
        .fail_next_timer_creation_for_test(holon_runtime::runtime::TimerCreationFault::SpawnLoop);
    let (status, wire) = post(&state, json!({"duration_ms": QUIET_DURATION_MS})).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{wire}");
    assert_eq!(wire["code"], "timer_create_post_commit_failed");
    assert_eq!(wire["retryable"], false);
    assert_eq!(wire["domain"], "runtime");
    assert_eq!(wire["context"]["commit_state"], "committed");
    assert_eq!(wire["context"]["stage"], "spawn_timer_loop");
    let timer_id = wire["context"]["timer_id"].as_str().unwrap();
    assert!(!timer_id.is_empty());
    assert!(!wire.to_string().contains("injected"));
    assert_eq!(timer_ids(&state).await, vec![timer_id.to_owned()]);
    // A caller that follows `retryable: false` does not resend, so no second
    // timer appears; a resend would create one, which is why the error is
    // marked non-retryable rather than transient.
    runtime
        .fail_next_timer_creation_for_test(holon_runtime::runtime::TimerCreationFault::SpawnLoop);
    let (_, resent) = post(&state, json!({"duration_ms": QUIET_DURATION_MS})).await;
    assert_ne!(resent["context"]["timer_id"], timer_id);
    assert_eq!(timer_ids(&state).await.len(), 2);
}
