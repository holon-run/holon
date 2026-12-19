use super::*;
use crate::runtime::http_test_support::{
    reject_quarantined_constructor as reject_constructor, restart_fixture_host,
};
use crate::types::AgentMessageSendRequest;

#[tokio::test]
async fn quarantine_rejects_operator_control_and_peer_delivery_without_target_changes() {
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    let (_home, host) = test_host();
    let target = "isolated-peer";
    host.create_named_agent(target, None).await.unwrap();
    let host = restart_fixture_host(host).await;
    let sender = host.default_runtime().await.unwrap();
    let storage = host.agent_storage(target).unwrap();
    let before_state = storage.read_agent().unwrap();
    let before_queue = storage.latest_queue_entries().unwrap();
    reject_constructor(&host, target);

    let runtime_service = crate::daemon::RuntimeServiceHandle::new(host.config().as_ref()).unwrap();
    let app = crate::http::router(crate::http::AppState::for_unix_with_runtime_service(
        host.clone(),
        Some(runtime_service),
    ));
    let response = app
        .clone()
        .oneshot(
            Request::post(format!("/api/control/agents/{target}/control"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"action":"start"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let body = std::str::from_utf8(&body).unwrap();
    assert!(body.contains("agent_quarantined"));
    assert!(!body.contains(target));

    let response = app
        .oneshot(
            Request::get("/api/control/runtime/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    let status: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(status["healthy"], true);
    assert_eq!(status["activity"]["quarantined_agent_count"], 1);
    // The authenticated status exposes the live list from the same single
    // snapshot as the count (#4976): only fixed fields, sorted by agent_id,
    // with no free text and no omitted remainder in the normal case.
    assert_eq!(
        status["activity"]["quarantined_agents"],
        serde_json::json!([{
            "agent_id": target,
            "stage": "storage_constructor",
            "reason": "projection_changed",
        }])
    );
    assert_eq!(status["activity"]["quarantined_agents_omitted"], 0);

    let error = sender
        .agent_messaging_service()
        .send(
            AgentMessageSendRequest {
                target_agent_id: target.to_owned(),
                content: MessageBody::Text {
                    text: "synthetic peer delivery".into(),
                },
                client_idempotency_key: "quarantine-peer-test".into(),
                correlation_id: None,
                causation_id: None,
                requested_priority: Some(Priority::Normal),
                forward: false,
                reply_context_id: None,
            },
            AuthorityClass::RuntimeInstruction,
        )
        .await
        .err()
        .expect("peer delivery must not reach an isolated target");
    assert!(error.is::<crate::host::AgentQuarantined>(), "{error:#}");
    assert!(host.try_get_loaded_runtime(target).await.is_none());
    assert_eq!(storage.read_agent().unwrap(), before_state);
    assert_eq!(storage.latest_queue_entries().unwrap(), before_queue);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn quarantine_callback_routes_preserve_auth_and_do_not_enqueue() {
    use crate::types::{
        CallbackDeliveryMode, ExternalTriggerRecord, ExternalTriggerScope, ExternalTriggerStatus,
    };
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    let (_home, host) = test_host();
    let agent_id = host.config().default_agent_id.clone();
    let wake_token = {
        let runtime = host.default_runtime().await.unwrap();
        let capability = runtime
            .default_external_trigger(CallbackDeliveryMode::WakeHint)
            .await
            .unwrap();
        capability
            .trigger_url
            .rsplit('/')
            .next()
            .unwrap()
            .to_owned()
    };

    let host = restart_fixture_host(host).await;
    assert!(!host.bootstrap_mode_active());
    fixture::inject_constructor_error(
        &host,
        &agent_id,
        anyhow!("synthetic callback internal detail"),
    );
    reject_constructor(&host, &agent_id);

    let pending = || -> usize {
        host.runtime_db()
            .connection()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM queue_entries", [], |row| row.get(0))
            .unwrap()
    };
    let baseline = pending();
    let app = crate::http::router(crate::http::AppState::for_tcp(host.clone()));

    // Invalid wake token is still rejected before touching runtime or inbox.
    let invalid_response = app
        .clone()
        .oneshot(
            Request::post("/api/callbacks/wake/invalid")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(invalid_response.status(), StatusCode::FORBIDDEN);

    // Retired enqueue route returns 404.
    let retired_response = app
        .clone()
        .oneshot(
            Request::post(format!("/api/callbacks/enqueue/{wake_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(retired_response.status(), StatusCode::NOT_FOUND);

    // Valid wake token commits to inbox.db without activating the quarantined runtime
    // or writing directly into queue_entries.
    let wake_response = app
        .clone()
        .oneshot(
            Request::post(format!("/api/callbacks/wake/{wake_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(wake_response.status(), StatusCode::ACCEPTED);
    assert_eq!(
        wake_response
            .headers()
            .get("deprecation")
            .and_then(|v| v.to_str().ok()),
        Some("true")
    );
    let body = to_bytes(wake_response.into_body(), 4096).await.unwrap();
    let body_text = std::str::from_utf8(&body).unwrap();
    assert!(!body_text.contains(&wake_token));
    assert!(!body_text.contains("synthetic callback internal detail"));
    assert!(host.try_get_loaded_runtime(&agent_id).await.is_none());
    assert_eq!(pending(), baseline);
    host.shutdown().await.unwrap();

    // Seeded legacy enqueue-mode token sent to /callbacks/wake is rejected as mode mismatch.
    let (_home2, host2) = test_host();
    let agent_id2 = host2.config().default_agent_id.clone();
    let enqueue_token = {
        let record = ExternalTriggerRecord {
            external_trigger_id: crate::ids::external_trigger_id(),
            target_agent_id: agent_id2.clone(),
            scope: ExternalTriggerScope::Agent,
            delivery_mode: CallbackDeliveryMode::EnqueueMessage,
            token_hash: String::new(),
            token: None,
            status: ExternalTriggerStatus::Active,
            created_at: Utc::now(),
            revoked_at: None,
            last_delivered_at: None,
            delivery_count: 0,
        };
        fixture::seed_callback_fixture(host2.runtime_db(), record).unwrap()
    };
    let host2 = restart_fixture_host(host2).await;
    fixture::inject_constructor_error(
        &host2,
        &agent_id2,
        anyhow!("synthetic callback internal detail"),
    );
    reject_constructor(&host2, &agent_id2);
    let app2 = crate::http::router(crate::http::AppState::for_tcp(host2.clone()));
    let mismatch_response = app2
        .oneshot(
            Request::post(format!("/api/callbacks/wake/{enqueue_token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(mismatch_response.status(), StatusCode::FORBIDDEN);
    assert!(host2.try_get_loaded_runtime(&agent_id2).await.is_none());
    host2.shutdown().await.unwrap();
}

#[tokio::test]
async fn post_commit_startup_quarantine_http_returns_503_preserves_auth_and_recovers_via_retry() {
    use crate::runtime::http_test_support::{
        CommittedPublicationDomainTag, PostCommitFaultHooks, PostCommitInjectedDomainFault,
        PostCommitInjectedRebuildFault,
    };
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;

    let (_home, host) = test_host();
    let target = "a-http-post-commit";
    host.create_named_agent(target, None).await.unwrap();
    {
        let runtime = host
            .try_get_loaded_runtime(target)
            .await
            .expect("created agent loaded");
        let now = Utc::now();
        for idx in 1..=4 {
            let task = crate::types::TaskRecord {
                id: format!("task-http-post-commit-{idx}"),
                agent_id: target.into(),
                kind: crate::types::TaskKind::CommandTask,
                status: crate::types::TaskStatus::Running,
                created_at: now,
                updated_at: now,
                parent_message_id: None,
                work_item_id: None,
                summary: None,
                detail: None,
                recovery: None,
            };
            crate::runtime::http_test_support::persist_task_transition(
                &runtime,
                &task,
                "http_post_commit_fixture_task",
            )
            .await
            .unwrap();
        }
        drop(runtime);
        host.unload_runtime(target).await;
    }

    let host = restart_fixture_host(host).await;
    host.set_post_commit_fault_hooks_for_test(
        target,
        Some(PostCommitFaultHooks {
            on_install: Some(Arc::new(|_scope, _op_id| {
                vec![PostCommitInjectedDomainFault::LocalDomain {
                    domain: CommittedPublicationDomainTag::Task,
                    raw_error_message: "Bearer HTTP_SECRET_5593".into(),
                }]
            })),
            on_rebuild: Some(Arc::new(|_scope, _op_id, _attempt| {
                PostCommitInjectedRebuildFault::LocalRebuildFailure {
                    raw_error_message: "api_key=HTTP_SECRET_5593".into(),
                }
            })),
        }),
    );
    host.recover_orphaned_queue_claims_at_startup()
        .await
        .unwrap();

    let runtime_service = crate::daemon::RuntimeServiceHandle::new(host.config().as_ref()).unwrap();
    let app = crate::http::router(crate::http::AppState::for_unix_with_runtime_service(
        host.clone(),
        Some(runtime_service),
    ));

    // Authorized control delivery receives 503 agent_quarantined without leaking target or secrets.
    let control_resp = app
        .clone()
        .oneshot(
            Request::post(format!("/api/control/agents/{target}/control"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"action":"start"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(control_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
    let control_body = to_bytes(control_resp.into_body(), 4096).await.unwrap();
    let control_text = std::str::from_utf8(&control_body).unwrap();
    assert!(control_text.contains("agent_quarantined"), "{control_text}");
    assert!(!control_text.contains("HTTP_SECRET_5593"));

    // Invalid callback credential still returns 403 (auth precedence preserved).
    let tcp_app = crate::http::router(crate::http::AppState::for_tcp(host.clone()));
    let invalid_cb = tcp_app
        .oneshot(
            Request::post("/api/callbacks/wake/invalid-cred-5593")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(invalid_cb.status(), StatusCode::FORBIDDEN);

    // Authenticated status reports post-commit startup quarantine.
    let status_resp = app
        .clone()
        .oneshot(
            Request::get("/api/control/runtime/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(status_resp.status(), StatusCode::OK);
    let status_body = to_bytes(status_resp.into_body(), 64 * 1024).await.unwrap();
    let status: serde_json::Value = serde_json::from_slice(&status_body).unwrap();
    assert_eq!(status["activity"]["quarantined_agent_count"], 1);
    assert_eq!(
        status["activity"]["quarantined_agents"],
        serde_json::json!([{
            "agent_id": target,
            "stage": "startup_recovery",
            "reason": "committed_publication_requires_preparation",
        }])
    );

    // Backwards-compatible empty, `{}`, and `null` (holon-client default) bodies
    // must parse cleanly and execute same-incarnation retry rather than 400.
    for compat_body in ["", "{}", "null"] {
        let compat_resp = app
            .clone()
            .oneshot(
                Request::post(format!("/api/control/agents/{target}/quarantine/retry"))
                    .header("content-type", "application/json")
                    .body(Body::from(compat_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            compat_resp.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "retry body {compat_body:?} should execute retry and stay quarantined while fault persists"
        );
    }

    // Wrong expected_incarnation on the public HTTP retry endpoint is rejected before activation.
    let wrong_inc_resp = app
        .clone()
        .oneshot(
            Request::post(format!("/api/control/agents/{target}/quarantine/retry"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"expected_incarnation":999}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_ne!(wrong_inc_resp.status(), StatusCode::OK);
    let wrong_inc_body = to_bytes(wrong_inc_resp.into_body(), 4096).await.unwrap();
    let wrong_inc_text = std::str::from_utf8(&wrong_inc_body).unwrap();
    assert!(
        wrong_inc_text.contains("agent_incarnation_mismatch"),
        "{wrong_inc_text}"
    );

    // Clear fault and invoke explicit quarantine retry endpoint with matching expected_incarnation -> recovers cleanly.
    let active_inc = crate::runtime::http_test_support::active_identity(&host, target)
        .unwrap()
        .incarnation;
    host.set_post_commit_fault_hooks_for_test(target, None);
    let retry_resp = app
        .clone()
        .oneshot(
            Request::post(format!("/api/control/agents/{target}/quarantine/retry"))
                .header("content-type", "application/json")
                .body(Body::from(format!(
                    r#"{{"expected_incarnation":{active_inc}}}"#
                )))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(retry_resp.status(), StatusCode::OK);
    let retry_body = to_bytes(retry_resp.into_body(), 4096).await.unwrap();
    let retry_json: serde_json::Value = serde_json::from_slice(&retry_body).unwrap();
    assert_eq!(retry_json["status"], "recovered");
    assert_eq!(retry_json["agent_id"], target);

    let after_resp = app
        .oneshot(
            Request::get("/api/control/runtime/status")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let after_body = to_bytes(after_resp.into_body(), 64 * 1024).await.unwrap();
    let after_status: serde_json::Value = serde_json::from_slice(&after_body).unwrap();
    assert_eq!(after_status["activity"]["quarantined_agent_count"], 0);
    assert_eq!(
        after_status["activity"]["quarantined_agents"],
        serde_json::json!([])
    );

    host.shutdown().await.unwrap();
}
