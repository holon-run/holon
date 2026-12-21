use super::*;
use crate::config::ModelRouteRef;
use crate::runtime::tests::support::LifecycleHarness;

fn sample_wait(not_before: DateTime<Utc>) -> ProviderCooldownWait {
    ProviderCooldownWait {
        turn_id: Some("turn-1".into()),
        turn_index: 3,
        attempt_id: Some("attempt-1".into()),
        model: Some(ModelRouteRef::parse_compatible("openai/gpt-4o").unwrap()),
        started_at: Utc::now(),
        not_before,
        cause: ProviderCooldownCauseSummary {
            failure_kind: Some("rate_limited".into()),
            http_status: Some(429),
            occurred_at: Some(Utc::now()),
            retry_after: Some(ProviderCooldownRetryAfter {
                source: ProviderCooldownRetryAfterSource::ServerHeader,
                seconds: Some(30),
                policy: None,
            }),
            incident_id: Some("incident-1".into()),
            detail_unavailable_reason: None,
        },
    }
}

fn agent_state_changed_payloads(runtime: &LifecycleHarness) -> Vec<serde_json::Value> {
    runtime
        .runtime()
        .storage()
        .read_recent_events(50)
        .unwrap()
        .into_iter()
        .filter(|event| event.kind == "agent_state_changed")
        .map(|event| event.data)
        .collect()
}

#[tokio::test]
async fn begin_extend_end_surface_queryable_state_and_events() {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let deadline = Utc::now() + chrono::Duration::seconds(11);
    let source_before = runtime.capture_committed_state().await.unwrap();
    assert!(source_before.provider_cooldown_wait.is_none());

    runtime
        .begin_provider_cooldown_wait(sample_wait(deadline))
        .await
        .unwrap();
    let state = runtime.agent_state().await.unwrap();
    let wait = state.provider_cooldown_wait.expect("wait visible in state");
    assert_eq!(wait.not_before, deadline);
    assert_eq!(wait.cause.failure_kind.as_deref(), Some("rate_limited"));
    assert_eq!(
        runtime.capture_committed_state().await.unwrap().as_ref(),
        source_before.as_ref(),
        "begin must not project the wait into source State"
    );

    let extended_deadline = deadline + chrono::Duration::seconds(600);
    assert!(runtime
        .extend_provider_cooldown_wait(extended_deadline, None)
        .await
        .unwrap());
    let state = runtime.agent_state().await.unwrap();
    assert_eq!(
        state
            .provider_cooldown_wait
            .expect("wait retained")
            .not_before,
        extended_deadline
    );
    assert_eq!(
        runtime.capture_committed_state().await.unwrap().as_ref(),
        source_before.as_ref(),
        "extend must not mutate source State"
    );

    assert!(runtime
        .end_provider_cooldown_wait(ProviderCooldownWaitEndOutcome::Resumed)
        .await
        .unwrap());
    let state = runtime.agent_state().await.unwrap();
    assert!(state.provider_cooldown_wait.is_none());
    assert_eq!(
        runtime.capture_committed_state().await.unwrap().as_ref(),
        source_before.as_ref(),
        "end must not mutate source State"
    );

    let events = agent_state_changed_payloads(&harness);
    assert_eq!(events.len(), 3, "begin, extend, end each emit one event");
    let parsed_deadline = DateTime::parse_from_rfc3339(
        events[0]["provider_cooldown_wait"]["not_before"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(parsed_deadline.with_timezone(&Utc), deadline);
    let parsed_extended = DateTime::parse_from_rfc3339(
        events[1]["provider_cooldown_wait"]["not_before"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(parsed_extended.with_timezone(&Utc), extended_deadline);
    assert_eq!(
        events[1]["provider_cooldown_wait"]["cause"]["failure_kind"],
        "rate_limited"
    );
    assert!(events[2]["provider_cooldown_wait"].is_null());
    assert_eq!(
        events[2]["provider_cooldown_wait_ended"]["outcome"],
        serde_json::json!("resumed")
    );
    assert_eq!(
        events[2]["provider_cooldown_wait_ended"]["turn_id"],
        serde_json::json!("turn-1")
    );

    // Ending again is a no-op that emits nothing.
    assert!(!runtime
        .end_provider_cooldown_wait(ProviderCooldownWaitEndOutcome::Cancelled)
        .await
        .unwrap());
    assert_eq!(agent_state_changed_payloads(&harness).len(), 3);
}

#[tokio::test]
async fn identical_begin_and_unchanged_extend_emit_no_events() {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    let deadline = Utc::now() + chrono::Duration::seconds(11);
    let wait = sample_wait(deadline);

    runtime
        .begin_provider_cooldown_wait(wait.clone())
        .await
        .unwrap();
    runtime
        .begin_provider_cooldown_wait(wait.clone())
        .await
        .unwrap();
    assert!(runtime
        .extend_provider_cooldown_wait(deadline, None)
        .await
        .unwrap());
    assert!(runtime
        .extend_provider_cooldown_wait(deadline, Some(wait.cause))
        .await
        .unwrap());
    assert_eq!(agent_state_changed_payloads(&harness).len(), 1);
}

#[tokio::test]
async fn wait_is_not_persisted_across_runtime_restart() {
    let mut harness = LifecycleHarness::new();
    let durable_before = {
        let runtime = harness.runtime();
        let before = runtime.agent_state().await.unwrap().total_model_rounds;
        let deadline = Utc::now() + chrono::Duration::seconds(600);
        runtime
            .begin_provider_cooldown_wait(sample_wait(deadline))
            .await
            .unwrap();
        // Force a durable state persist while waiting; the wait must not
        // leak into the persisted payload.
        {
            let mut guard = runtime.begin_mutation().await.unwrap();
            assert!(guard.state.provider_cooldown_wait.is_none());
            assert!(guard.committed_state().provider_cooldown_wait.is_none());
            guard.state.total_model_rounds = before + 1;
            guard.persist_state(&runtime.inner.storage).await.unwrap();
        }
        before
    };
    harness.restart();
    let state = harness.runtime().agent_state().await.unwrap();
    assert!(state.provider_cooldown_wait.is_none());
    // The durable delta reached storage, proving the persist really ran
    // while the wait stayed out of the persisted payload.
    assert_eq!(state.total_model_rounds, durable_before + 1);
}

#[tokio::test]
async fn abort_and_validation_failure_clear_summary_and_emit_outcome() {
    for outcome in [
        ProviderCooldownWaitEndOutcome::Cancelled,
        ProviderCooldownWaitEndOutcome::ValidationFailed,
    ] {
        let harness = LifecycleHarness::new();
        let runtime = harness.runtime();
        let deadline = Utc::now() + chrono::Duration::seconds(11);
        runtime
            .begin_provider_cooldown_wait(sample_wait(deadline))
            .await
            .unwrap();
        let summary = runtime.agent_summary().await.unwrap();
        assert!(summary.provider_cooldown_wait.is_some());
        let slim = crate::http_dto::SlimAgentDto::from(&*summary);
        assert!(slim.agent.provider_cooldown_wait.is_some());
        assert!(slim.into_agent_summary().provider_cooldown_wait.is_some());

        assert!(runtime.end_provider_cooldown_wait(outcome).await.unwrap());
        assert!(runtime
            .agent_summary()
            .await
            .unwrap()
            .provider_cooldown_wait
            .is_none());
        assert!(!runtime.end_provider_cooldown_wait(outcome).await.unwrap());
        let events = agent_state_changed_payloads(&harness);
        assert_eq!(events.len(), 2);
        assert!(events[1]["provider_cooldown_wait"].is_null());
        assert_eq!(
            events[1]["provider_cooldown_wait_ended"]["outcome"],
            serde_json::to_value(outcome).unwrap()
        );
    }
}

#[tokio::test]
async fn committed_runtime_failure_clears_only_the_transient_wait() {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    runtime
        .begin_provider_cooldown_wait(sample_wait(Utc::now() + chrono::Duration::seconds(11)))
        .await
        .unwrap();
    runtime
        .record_runtime_loop_failure(&anyhow::anyhow!("cooldown failure fixture"))
        .await;
    let source = runtime.capture_committed_state().await.unwrap();
    assert!(source.last_runtime_failure.is_some());
    assert!(source.provider_cooldown_wait.is_none());
    assert!(runtime
        .agent_summary()
        .await
        .unwrap()
        .provider_cooldown_wait
        .is_none());
}

#[test]
fn cause_summary_converts_sanitized_cooldown_cause() {
    let cause = crate::runtime_db::provider_admission::ProviderCooldownCause {
        failure_kind: "rate_limited".into(),
        http_status: Some(429),
        occurred_at: Utc::now(),
        server_not_before: None,
        incident_id: Some("incident-9".into()),
        details_available: false,
    };
    let summary = cooldown_cause_summary(cause);
    assert_eq!(summary.failure_kind.as_deref(), Some("rate_limited"));
    assert_eq!(summary.http_status, Some(429));
    assert_eq!(summary.incident_id.as_deref(), Some("incident-9"));
    assert_eq!(
        summary.detail_unavailable_reason.as_deref(),
        Some("cause_details_unavailable")
    );
    assert!(summary.retry_after.is_none());
}

#[test]
fn cause_summary_marks_server_retry_after_origin() {
    let occurred_at = Utc::now();
    let cause = crate::runtime_db::provider_admission::ProviderCooldownCause {
        failure_kind: "server_error".into(),
        http_status: Some(503),
        occurred_at,
        server_not_before: Some(occurred_at + chrono::Duration::seconds(120)),
        incident_id: None,
        details_available: true,
    };
    let summary = cooldown_cause_summary(cause);
    let retry_after = summary.retry_after.expect("server deadline mapped");
    assert_eq!(
        retry_after.source,
        ProviderCooldownRetryAfterSource::ServerHeader
    );
    assert_eq!(retry_after.seconds, Some(120));
    assert!(summary.detail_unavailable_reason.is_none());
}
