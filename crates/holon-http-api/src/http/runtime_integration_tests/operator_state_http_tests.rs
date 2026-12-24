use super::*;
use crate::runtime::mutation_owner;

#[path = "operator_state_observation_http_tests.rs"]
mod observation_tests;

#[tokio::test]
async fn state_http_observes_the_published_cut_during_an_open_commit_window() -> Result<()> {
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    let (_home, host, runtime) =
        crate::runtime::http_test_support::host_backed_test_runtime().await;
    runtime.await_initial_resources().await;
    let _run_loop = runtime.pause_run_loop_for_monitor_test().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await?;
    let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));
    let uri = format!("/api/agents/{}/state", runtime.instance_agent_id());
    let read = || {
        let app = app.clone();
        let uri = uri.clone();
        async move {
            let response = app
                .oneshot(Request::builder().uri(uri).body(Body::empty())?)
                .await?;
            let status = response.status();
            let body = to_bytes(response.into_body(), usize::MAX).await?;
            Ok::<_, anyhow::Error>((status, serde_json::from_slice::<serde_json::Value>(&body)?))
        }
    };
    let (status, before) = read().await?;
    assert_eq!(status, StatusCode::OK, "{before}");
    let root = crate::runtime::http_test_support::mutation_owner(&runtime)
        .capture()?
        .unwrap();
    let mut reservation = crate::runtime::http_test_support::mutation_owner(&runtime)
        .reserve()
        .await?;
    reservation.begin("state-http-open-commit-window".into())?;
    assert!(matches!(
        crate::runtime::http_test_support::mutation_owner(&runtime).capture(),
        Err(mutation_owner::MutationOwnerError::NeedsReconcile(_))
    ));
    let frontier = fixture::bump_scheduler_audit_frontier(&runtime);
    let during = tokio::time::timeout(std::time::Duration::from_secs(1), read()).await;
    fixture::swap_scheduler_audit_frontier(&runtime, frontier);
    reservation.definitely_not_committed()?;
    drop(reservation);
    let (status, body) = during??;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["observation"]["status"], "committing");
    assert_eq!(
        body["observation"]["publication_generation"],
        root.token.generation
    );
    assert_eq!(body["observation"]["owner_epoch"], root.token.owner_epoch);
    assert_eq!(body["agent"], before["agent"]);
    assert_eq!(body["tasks"], before["tasks"]);
    assert_eq!(body["waits"], before["waits"]);
    assert_eq!(body["timers"], before["timers"]);
    let (status, after) = read().await?;
    assert_eq!(status, StatusCode::OK, "{after}");
    assert_eq!(after["observation"]["status"], "current");
    assert_eq!(
        after["observation"]["publication_generation"],
        root.token.generation
    );
    runtime
        .schedule_timer(3_600_000, None, Some("next State publication".into()))
        .await?;
    let next = crate::runtime::http_test_support::mutation_owner(&runtime)
        .capture()?
        .unwrap();
    assert!(next.token.generation > root.token.generation);
    let (status, committed) = read().await?;
    assert_eq!(status, StatusCode::OK, "{committed}");
    assert_eq!(
        committed["observation"]["publication_generation"],
        next.token.generation
    );
    let mut reservation = crate::runtime::http_test_support::mutation_owner(&runtime)
        .reserve()
        .await?;
    reservation.begin("state-http-second-open-commit-window".into())?;
    let during = tokio::time::timeout(std::time::Duration::from_secs(1), read()).await;
    reservation.definitely_not_committed()?;
    drop(reservation);
    let (status, body) = during??;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["observation"]["status"], "committing");
    assert_eq!(
        body["observation"]["publication_generation"],
        next.token.generation
    );
    assert_eq!(body["agent"], committed["agent"]);
    assert_eq!(body["timers"], committed["timers"]);
    drop((_refresh, _run_loop));
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn state_http_rejects_a_published_cut_after_identity_revision_or_incarnation_changes(
) -> Result<()> {
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    for incarnation_change in [false, true] {
        let (_home, host, runtime) =
            crate::runtime::http_test_support::host_backed_test_runtime().await;
        runtime.await_initial_resources().await;
        let run_loop = runtime.pause_run_loop_for_monitor_test().await;
        let refresh = runtime.hold_resource_refresh_for_test().await?;
        let root = crate::runtime::http_test_support::mutation_owner(&runtime)
            .capture()?
            .unwrap();
        let mut identity = root.identity.as_deref().unwrap().clone();
        identity.revision += 1;
        if incarnation_change {
            crate::runtime::http_test_support::clear_private_projection_fixture(
                &host,
                &identity.agent_id,
            )?;
            identity.incarnation += 1;
        }
        host.append_agent_identity(&identity)?;
        let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));
        let response = app
            .oneshot(
                Request::builder()
                    .uri(format!("/api/agents/{}/state", runtime.instance_agent_id()))
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await?)?;
        assert_eq!(body["code"], "runtime_db_busy", "{body}");
        assert_eq!(body["retryable"], true, "{body}");
        assert!(body.get("agent").is_none(), "{body}");
        assert!(body.get("observation").is_none(), "{body}");
        assert!(Arc::ptr_eq(
            &root,
            &crate::runtime::http_test_support::mutation_owner(&runtime)
                .capture()?
                .unwrap()
        ));
        drop((refresh, run_loop));
        host.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn state_and_runtime_status_http_serve_stale_on_transient_busy_without_crossing_identity_bump(
) -> Result<()> {
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    let (_home, host, runtime) =
        crate::runtime::http_test_support::host_backed_test_runtime().await;
    runtime.await_initial_resources().await;
    let run_loop = runtime.pause_run_loop_for_monitor_test().await;
    let refresh = runtime.hold_resource_refresh_for_test().await?;
    let mut app_state = crate::http::AppState::for_unix(host.clone());
    app_state.runtime_service = Some(crate::daemon::RuntimeServiceHandle::new(
        host.config().as_ref(),
    )?);
    let app = crate::http::router(app_state);
    let agent_id = runtime.instance_agent_id().to_owned();
    let state_uri = format!("/api/agents/{agent_id}/state");

    // 1. Prime both /api/agents/{id}/state and /api/control/runtime/status with fresh 200 builds.
    let warm_state = app
        .clone()
        .oneshot(Request::builder().uri(&state_uri).body(Body::empty())?)
        .await?;
    assert_eq!(warm_state.status(), StatusCode::OK);
    assert!(!warm_state
        .headers()
        .contains_key("x-holon-projection-stale"));
    let warm_state_json: serde_json::Value =
        serde_json::from_slice(&to_bytes(warm_state.into_body(), usize::MAX).await?)?;

    let warm_status = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/control/runtime/status")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(warm_status.status(), StatusCode::OK);
    assert!(!warm_status
        .headers()
        .contains_key("x-holon-projection-stale"));
    let warm_status_json: serde_json::Value =
        serde_json::from_slice(&to_bytes(warm_status.into_body(), usize::MAX).await?)?;

    // 2. Open a >500ms commit window so public_agent_activity_snapshots hits transient
    // observer-publication busy: /api/control/runtime/status serves bounded stale 200.
    let stale_before = crate::diagnostics::performance_snapshot()
        .projection_gate
        .stale_served;
    let owner = crate::runtime::http_test_support::mutation_owner(&runtime).clone();
    let mut reservation = owner.reserve().await?;
    reservation.begin("runtime-status-transient-busy-window".into())?;
    let status_during = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/control/runtime/status")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(status_during.status(), StatusCode::OK);
    assert_eq!(
        status_during
            .headers()
            .get("x-holon-projection-stale")
            .and_then(|v| v.to_str().ok()),
        Some("true")
    );
    let status_during_json: serde_json::Value =
        serde_json::from_slice(&to_bytes(status_during.into_body(), usize::MAX).await?)?;
    assert_eq!(status_during_json["healthy"], warm_status_json["healthy"]);
    reservation.definitely_not_committed()?;
    drop(reservation);

    // 3. Publish an incomplete domain cut (unprepared scheduler domains, as during recovery):
    // /api/agents/{id}/state serves bounded stale 200 with x-holon-projection-stale: true.
    let root = owner.capture()?.unwrap();
    fixture::publish_unprepared_scheduler_frontier(&runtime).await?;

    let state_during = app
        .clone()
        .oneshot(Request::builder().uri(&state_uri).body(Body::empty())?)
        .await?;
    assert_eq!(state_during.status(), StatusCode::OK);
    assert_eq!(
        state_during
            .headers()
            .get("x-holon-projection-stale")
            .and_then(|v| v.to_str().ok()),
        Some("true")
    );
    let state_during_json: serde_json::Value =
        serde_json::from_slice(&to_bytes(state_during.into_body(), usize::MAX).await?)?;
    assert_eq!(state_during_json["agent"], warm_state_json["agent"]);
    let stale_after = crate::diagnostics::performance_snapshot()
        .projection_gate
        .stale_served;
    assert!(
        stale_after >= stale_before + 2,
        "expected stale_served to increment for both routes (before={stale_before}, after={stale_after})"
    );

    // 4. Bumping identity.revision invalidates the prior AgentStateEpoch key so stale
    // pre-revision bytes are never served across an identity change.
    let mut bumped_identity = root.identity.as_deref().unwrap().clone();
    bumped_identity.revision += 1;
    host.append_agent_identity(&bumped_identity)?;
    let rejected = app
        .oneshot(Request::builder().uri(&state_uri).body(Body::empty())?)
        .await?;
    assert_eq!(rejected.status(), StatusCode::SERVICE_UNAVAILABLE);
    let rejected_body: serde_json::Value =
        serde_json::from_slice(&to_bytes(rejected.into_body(), usize::MAX).await?)?;
    assert_eq!(rejected_body["code"], "runtime_db_busy", "{rejected_body}");

    drop((refresh, run_loop));
    host.shutdown().await?;
    Ok(())
}
