use super::*;
use crate::runtime::mutation_owner::{
    MutationOwner, MutationOwnerError, MutationReservation, RecoveryPhase, WitnessUnknownResolution,
};
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use serde_json::Value;
use tower::ServiceExt;

async fn state_response(app: &axum::Router, agent_id: &str) -> Result<(StatusCode, Value)> {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/agents/{agent_id}/state"))
                .body(Body::empty())?,
        )
        .await?;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await?;
    Ok((status, serde_json::from_slice(&bytes)?))
}

fn assert_reconciliation_pending((status, body): &(StatusCode, Value)) {
    assert_eq!(*status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["code"], "agent_reconciliation_pending");
    assert_eq!(body["domain"], "runtime");
    assert_eq!(body["retryable"], true);
    assert!(body.get("observation").is_none(), "{body}");
    assert!(body.get("agent").is_none(), "{body}");
}

fn assert_historical_state((status, body): &(StatusCode, Value), before: &Value) {
    assert_eq!(*status, StatusCode::OK, "{body}");
    let mut observation = before["observation"].clone();
    observation["status"] = "reconciliation_pending".into();
    assert_eq!(body["observation"], observation);
    for field in ["agent", "tasks", "waits", "timers", "work_items"] {
        assert_eq!(body[field], before[field], "{field}");
    }
}

#[tokio::test]
async fn state_http_rejects_identity_change_and_rename_commit_windows() -> Result<()> {
    for rename in [false, true] {
        let (_home, host, runtime) =
            crate::runtime::http_test_support::host_backed_test_runtime().await;
        runtime.await_initial_resources().await;
        let run_loop = runtime.pause_run_loop_for_monitor_test().await;
        let refresh = runtime.hold_resource_refresh_for_test().await?;
        let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));
        let agent_id = runtime.instance_agent_id();
        assert_eq!(state_response(&app, agent_id).await?.0, StatusCode::OK);
        let root = crate::runtime::http_test_support::mutation_owner(&runtime)
            .capture()?
            .unwrap();
        let mut reservation = crate::runtime::http_test_support::mutation_owner(&runtime)
            .reserve()
            .await?;
        if rename {
            reservation.begin_identity_rename(
                "state-identity-rename-window".into(),
                root.identity.as_ref().unwrap().clone(),
            )?;
        } else {
            MutationReservation::begin_all_identity_change(
                std::slice::from_mut(&mut reservation),
                "state-identity-change-window".into(),
            )?;
        }
        let response =
            tokio::time::timeout(Duration::from_secs(2), state_response(&app, agent_id)).await;
        fixture::commit_snapshot_for_test(&reservation, &root)?;
        drop(reservation);
        assert_reconciliation_pending(&response??);
        let mut recovery = crate::runtime::http_test_support::mutation_owner(&runtime)
            .reserve()
            .await?;
        let record = recovery.recovery()?.unwrap();
        assert_eq!(record.phase, RecoveryPhase::NeedsReconcile);
        assert!(fixture::observe_known_commit(&record));
        let response =
            tokio::time::timeout(Duration::from_secs(2), state_response(&app, agent_id)).await??;
        assert_reconciliation_pending(&response);
        fixture::reconcile_known_commit(&mut recovery, record)?;
        drop(recovery);
        drop((refresh, run_loop));
        host.shutdown().await?;
    }
    Ok(())
}

#[tokio::test]
async fn state_http_observes_known_commit_awaiting_reconciliation_without_repair() -> Result<()> {
    let (_home, host, runtime) =
        crate::runtime::http_test_support::host_backed_test_runtime().await;
    runtime.await_initial_resources().await;
    let run_loop = runtime.pause_run_loop_for_monitor_test().await;
    let refresh = runtime.hold_resource_refresh_for_test().await?;
    let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));
    let agent_id = runtime.instance_agent_id();
    let (status, before) = state_response(&app, agent_id).await?;
    assert_eq!(status, StatusCode::OK);
    let root = crate::runtime::http_test_support::mutation_owner(&runtime)
        .capture()?
        .unwrap();
    let key = {
        let mut reservation = crate::runtime::http_test_support::mutation_owner(&runtime)
            .reserve()
            .await?;
        let key = reservation.begin("state-known-interrupted-publication".into())?;
        fixture::commit_snapshot_for_test(&reservation, &root)?;
        // Reads keep the preceding complete cut without acknowledging or
        // repairing this acknowledged but not yet published write.
        key
    };
    let mut recovery = crate::runtime::http_test_support::mutation_owner(&runtime)
        .reserve()
        .await?;
    let record = recovery.recovery()?.unwrap();
    assert_eq!(record.key, key);
    assert_eq!(record.phase, RecoveryPhase::NeedsReconcile);
    assert!(fixture::observe_known_commit(&record));
    assert!(matches!(
        crate::runtime::http_test_support::mutation_owner(&runtime).capture(),
        Err(MutationOwnerError::NeedsReconcile(actual)) if actual == key
    ));
    let frontier = fixture::bump_scheduler_audit_frontier(&runtime);
    for _ in 0..2 {
        let response =
            tokio::time::timeout(Duration::from_secs(2), state_response(&app, agent_id)).await??;
        assert_historical_state(&response, &before);
        let (observed, _) = crate::runtime::http_test_support::mutation_owner(&runtime)
            .capture_state_observation()?
            .unwrap();
        assert!(Arc::ptr_eq(&root, &observed));
        assert!(matches!(
            crate::runtime::http_test_support::mutation_owner(&runtime).capture_with_token(),
            Err(MutationOwnerError::NeedsReconcile(actual)) if actual == key
        ));
    }
    fixture::swap_scheduler_audit_frontier(&runtime, frontier);
    assert_eq!(
        recovery.recovery()?.unwrap().phase,
        RecoveryPhase::NeedsReconcile,
        "a State read must not reconcile the owner"
    );
    fixture::reconcile_known_commit(&mut recovery, record)?;
    drop(recovery);
    assert_eq!(state_response(&app, agent_id).await?.0, StatusCode::OK);
    drop((refresh, run_loop));
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn state_http_observes_unknown_original_commit_outcome_without_resolving_it() -> Result<()> {
    use crate::runtime::resident_input_evidence::InputEvidenceScope;

    let (_home, host, runtime) =
        crate::runtime::http_test_support::host_backed_test_runtime().await;
    runtime.await_initial_resources().await;
    let run_loop = runtime.pause_run_loop_for_monitor_test().await;
    let refresh = runtime.hold_resource_refresh_for_test().await?;
    let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));
    let agent_id = runtime.instance_agent_id();
    let (status, before) = state_response(&app, agent_id).await?;
    assert_eq!(status, StatusCode::OK);
    let owner = crate::runtime::http_test_support::mutation_owner(&runtime).clone();
    let token = owner.capture_with_token()?.0;
    let witness = fixture::queue_mutation_witness(
        "state-unknown-original-outcome",
        InputEvidenceScope {
            agent_id: agent_id.into(),
            identity_incarnation: fixture::identity_incarnation(&runtime),
        },
        runtime.now(),
    )?;
    let key = {
        let mut reservations = MutationOwner::reserve_all(vec![owner.clone()]).await?;
        MutationReservation::begin_all_with_witness(
            &mut reservations,
            "state-unknown-original-outcome".into(),
            witness.clone(),
        )?
        .remove(0)
    };
    let mut reservations = MutationOwner::reserve_all(vec![owner.clone()]).await?;
    let record = reservations[0].recovery()?.unwrap();
    assert_eq!(record.key, key);
    assert_eq!(record.phase, RecoveryPhase::NeedsReconcile);
    assert!(!fixture::observe_known_commit(&record) && record.committed_state.is_none());
    assert!(!witness.original_attempt_finished());
    let response =
        tokio::time::timeout(Duration::from_secs(2), state_response(&app, agent_id)).await??;
    assert_historical_state(&response, &before);
    assert!(!response
        .1
        .to_string()
        .contains("state-unknown-original-outcome"));
    assert!(!witness.original_attempt_finished());
    assert!(!fixture::observe_known_commit(
        &reservations[0].recovery()?.unwrap()
    ));
    assert!(matches!(
        owner.capture(),
        Err(MutationOwnerError::NeedsReconcile(actual)) if actual == key
    ));

    // Only the original producer can establish that no write occurred.
    witness.finish_original_attempt();
    assert_eq!(
        fixture::resolve_uncommitted_witness(&mut reservations, &key, &witness)?,
        WitnessUnknownResolution::NotCommitted
    );
    drop(reservations);
    assert_eq!(owner.capture_with_token()?.0, token);
    assert_eq!(state_response(&app, agent_id).await?.0, StatusCode::OK);
    drop((refresh, run_loop));
    host.shutdown().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn state_http_keeps_parent_200_across_delete_agent_and_background_cleanup() -> Result<()> {
    let (_home, host, parent) = crate::runtime::http_test_support::host_backed_test_runtime().await;
    parent.wait_for_bootstrap().await?;
    parent.await_initial_resources().await;
    let run_loop = parent.pause_run_loop_for_monitor_test().await;
    let refresh = parent.hold_resource_refresh_for_test().await?;
    let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));
    let parent_id = parent.instance_agent_id().to_string();

    let assert_parent_http_200 =
        |stage: &str, (status, body): &(StatusCode, Value), expected_obs: &Value| {
            assert_eq!(*status, StatusCode::OK, "{stage}: {body}");
            assert_eq!(body["observation"], *expected_obs, "{stage}: {body}");
        };

    let (status, initial_body) = state_response(&app, &parent_id).await?;
    assert_eq!(status, StatusCode::OK, "{initial_body}");
    let expected_obs = initial_body["observation"].clone();
    assert_eq!(expected_obs["status"], "current");

    // 1. Single loaded child deletion with admission paused before SQL ACK and before reconcile.
    let child = fixture::seed_supervised_ephemeral_child(&host, &parent_id, "http-del-child-0")?;
    let loaded_child = host.get_or_create_agent(&child.agent_id).await?;
    loaded_child.wait_for_bootstrap().await?;
    loaded_child.await_initial_resources().await;
    let child_loop = loaded_child.pause_run_loop_for_monitor_test().await;
    assert_eq!(
        state_response(&app, &child.agent_id).await?.0,
        StatusCode::OK
    );

    let hook = crate::host::ParentDeletionAdmissionHook::pause_before_sql_and_after_ack();
    host.install_parent_deletion_admission_hook_for_test(hook.clone());
    let delete_parent = parent.clone();
    let delete_child_id = child.agent_id.clone();
    let delete_incarnation = child.incarnation;
    let delete_task = tokio::spawn(async move {
        fixture::execute_delete_agent_tool(&delete_parent, &delete_child_id, delete_incarnation)
            .await
    });

    // In-admission (before SQL commit): parent HTTP 200; loaded child HTTP 503.
    tokio::time::timeout(Duration::from_secs(5), hook.wait_before_sql()).await?;
    assert_parent_http_200(
        "in_admission_before_sql",
        &state_response(&app, &parent_id).await?,
        &expected_obs,
    );
    assert_reconciliation_pending(&state_response(&app, &child.agent_id).await?);
    hook.release_before_sql();

    // Post-ACK (before reconcile): parent HTTP 200; loaded child HTTP 503.
    tokio::time::timeout(Duration::from_secs(5), hook.wait_after_ack()).await?;
    assert_parent_http_200(
        "post_ack_before_reconcile",
        &state_response(&app, &parent_id).await?,
        &expected_obs,
    );
    assert_reconciliation_pending(&state_response(&app, &child.agent_id).await?);
    hook.release_after_ack();

    // Post-reconcile (before background deletion): parent HTTP 200.
    assert!(delete_task.await??);
    assert_parent_http_200(
        "post_reconcile_single",
        &state_response(&app, &parent_id).await?,
        &expected_obs,
    );
    drop(child_loop);

    // 2. Consecutive batch DeleteAgent calls + background deletion + task gaps + completion.
    let mut all_child_ids = vec![child.agent_id];
    for idx in 1..4 {
        let next = fixture::seed_supervised_ephemeral_child(
            &host,
            &parent_id,
            &format!("http-del-child-{idx}"),
        )?;
        assert!(
            fixture::execute_delete_agent_tool(&parent, &next.agent_id, next.incarnation).await?
        );
        assert_parent_http_200(
            &format!("after_batch_admit_{idx}"),
            &state_response(&app, &parent_id).await?,
            &expected_obs,
        );
        all_child_ids.push(next.agent_id);
    }

    for (idx, child_id) in all_child_ids.iter().enumerate() {
        let job_host = host.clone();
        let job_child_id = child_id.clone();
        let job_task = tokio::spawn(async move {
            fixture::execute_deletion_job_for_agent(&job_host, &job_child_id).await
        });
        assert_parent_http_200(
            &format!("during_bg_job_{idx}"),
            &state_response(&app, &parent_id).await?,
            &expected_obs,
        );
        job_task.await??;
        assert_parent_http_200(
            &format!("after_bg_job_gap_{idx}"),
            &state_response(&app, &parent_id).await?,
            &expected_obs,
        );
    }

    assert_parent_http_200(
        "after_all_bg_jobs_complete",
        &state_response(&app, &parent_id).await?,
        &expected_obs,
    );

    // 3. Genuine parent identity change (rename) still returns 503 while pending,
    //    recovers to 200 on rollback / unknown-rollback reconciliation, and leaves
    //    first read immediately 200 with updated identity after rename_agent.
    let before_identity = host.agent_identity_record(&parent_id)?.unwrap();
    let parent_owner = fixture::mutation_owner(&parent).clone();
    {
        let mut reservation = parent_owner.reserve().await?;
        reservation.begin_identity_rename(
            crate::ids::audit_event_id(),
            std::sync::Arc::new(before_identity.clone()),
        )?;
        assert_reconciliation_pending(&state_response(&app, &parent_id).await?);
    }
    // Dropped without commit (unknown rename outcome): remains 503 until reconciled.
    assert_reconciliation_pending(&state_response(&app, &parent_id).await?);
    let reservations = fixture::reserve_mutation_scopes(
        &host,
        &[(parent_id.clone(), fixture::identity_incarnation(&parent))],
    )
    .await?;
    drop(reservations);
    assert_parent_http_200(
        "after_unknown_rename_rollback_reconcile",
        &state_response(&app, &parent_id).await?,
        &expected_obs,
    );

    host.rename_agent(&parent_id, "HTTP Renamed Parent", "operator", None)
        .await?;
    let (status, renamed_body) = state_response(&app, &parent_id).await?;
    assert_eq!(status, StatusCode::OK, "{renamed_body}");
    assert_eq!(renamed_body["observation"]["status"], "current");
    assert_eq!(
        renamed_body["agent"]["identity"]["name"],
        "HTTP Renamed Parent"
    );

    drop((refresh, run_loop));
    host.shutdown().await?;
    Ok(())
}
