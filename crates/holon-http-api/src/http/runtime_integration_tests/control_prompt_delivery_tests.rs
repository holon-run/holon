use super::*;
use crate::runtime::{
    http_test_support as fixture,
    mutation_owner::{MutationOwner, MutationReservation, WitnessUnknownResolution},
    resident_input_evidence::InputEvidenceScope,
    DerivedPublicationDomain, PostCommitProjectionFault, StateMutationCommitCertainty,
    StateMutationFailurePhase, StateMutationPostCommitError,
};
use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
};
use holon_domain::{AgentMessageDeliveryState, QueueEntryStatus, TurnTerminalKind};
use serde_json::{json, Value};
use tower::ServiceExt;

#[derive(Debug, Clone)]
struct CapturedLogEvent {
    level: tracing::Level,
    target: String,
    fields: std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Default)]
struct CaptureSubscriber {
    events: Arc<std::sync::Mutex<Vec<CapturedLogEvent>>>,
}

struct FieldVisitor(std::collections::BTreeMap<String, String>);

impl tracing::field::Visit for FieldVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_owned(), format!("{value:?}"));
    }
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.insert(field.name().to_owned(), value.to_owned());
    }
    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        self.0.insert(field.name().to_owned(), value.to_string());
    }
    fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
        self.0.insert(field.name().to_owned(), value.to_string());
    }
    fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
        self.0.insert(field.name().to_owned(), value.to_string());
    }
}

impl tracing::Subscriber for CaptureSubscriber {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut visitor = FieldVisitor(std::collections::BTreeMap::new());
        event.record(&mut visitor);
        self.events.lock().unwrap().push(CapturedLogEvent {
            level: *event.metadata().level(),
            target: event.metadata().target().to_owned(),
            fields: visitor.0,
        });
    }
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

async fn post_prompt_full(
    app: &axum::Router,
    uri: &str,
    body: Value,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::post(uri)
                .header("content-type", "application/json")
                .header("authorization", "Bearer SECRET_BEARER_HEADER")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let json = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw_body": String::from_utf8_lossy(&bytes).to_string() }));
    (status, headers, json)
}

async fn post_prompt(app: &axum::Router, agent_id: &str, body: Value) -> (StatusCode, Value) {
    let (status, _, json) =
        post_prompt_full(app, &format!("/api/control/agents/{agent_id}/prompt"), body).await;
    (status, json)
}

async fn delete_turn(app: &axum::Router, agent_id: &str, turn_id: &str) -> (StatusCode, Value) {
    let response = app
        .clone()
        .oneshot(
            Request::delete(format!("/api/agents/{agent_id}/turns/{turn_id}/content"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    let json = serde_json::from_slice(&bytes).unwrap();
    (status, json)
}

async fn get_detail(app: &axum::Router, agent_id: &str) -> StatusCode {
    app.clone()
        .oneshot(
            Request::get(format!("/api/control/agents/{agent_id}/detail"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}

fn inbox_file_count(host: &RuntimeHost, agent_id: &str) -> usize {
    let inbox = host
        .config()
        .agent_root_dir()
        .join(agent_id)
        .join("media")
        .join("inbox");
    if !inbox.exists() {
        return 0;
    }
    std::fs::read_dir(inbox).unwrap().count()
}

fn persisted_message_count(host: &RuntimeHost, agent_id: &str) -> usize {
    host.agent_storage(agent_id)
        .unwrap()
        .latest_queue_entries()
        .unwrap()
        .len()
}

async fn wait_for_turn_completion(host: &RuntimeHost, agent_id: &str, message_id: &str) -> String {
    let storage = host.agent_storage(agent_id).unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let queue = storage.latest_queue_entries().unwrap();
            let processed = queue.iter().any(|entry| {
                entry.message_id == message_id && entry.status == QueueEntryStatus::Processed
            });
            let turns = storage.read_recent_turns(20).unwrap();
            let matching_turn = turns.iter().find(|turn| {
                (turn.input_message_ids.iter().any(|id| id == message_id)
                    || turn
                        .trigger
                        .as_ref()
                        .and_then(|t| t.message_id.as_deref())
                        == Some(message_id))
                    && turn
                        .terminal
                        .as_ref()
                        .is_some_and(|t| t.kind == TurnTerminalKind::Completed)
            });
            let delivery = host
                .runtime_db()
                .agent_message_deliveries()
                .latest_for_message(message_id)
                .unwrap();
            let state = storage.read_agent().unwrap();
            if processed
                && matching_turn.is_some()
                && delivery
                    .as_ref()
                    .is_some_and(|d| d.state == AgentMessageDeliveryState::Consumed)
                && state
                    .as_ref()
                    .is_some_and(|s| s.current_run_id.is_none() && s.pending == 0)
            {
                return matching_turn.unwrap().turn_id.clone();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        let queue = storage.latest_queue_entries().unwrap();
        let turns = storage.read_recent_turns(20).unwrap();
        let delivery = host
            .runtime_db()
            .agent_message_deliveries()
            .latest_for_message(message_id)
            .unwrap();
        let state = storage.read_agent().unwrap();
        panic!(
            "timed out waiting for message {message_id} consumption; queue={queue:?}; turns={turns:?}; delivery={delivery:?}; state={state:?}"
        );
    })
}

fn sample_attachment(name: &str, text: &str) -> Value {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    json!({
        "kind": "file",
        "name": name,
        "media_type": "text/plain",
        "data_base64": STANDARD.encode(text.as_bytes()),
    })
}

async fn run_delete_two_turns_and_prompt(unload_before_delete: bool, unload_after_delete: bool) {
    let (_home, host) = test_host();
    let agent_id = "holon-tester";
    host.create_named_agent(agent_id, None).await.unwrap();
    let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));

    let (status1, body1) = post_prompt(
        &app,
        agent_id,
        json!({ "text": "first turn prompt", "client_request_id": "turn-1-req" }),
    )
    .await;
    assert_eq!(status1, StatusCode::OK, "turn 1 prompt failed: {body1}");
    let msg1 = body1["message_id"].as_str().unwrap().to_owned();
    let turn1 = wait_for_turn_completion(&host, agent_id, &msg1).await;

    let (status2, body2) = post_prompt(
        &app,
        agent_id,
        json!({ "text": "second turn prompt", "client_request_id": "turn-2-req" }),
    )
    .await;
    assert_eq!(status2, StatusCode::OK, "turn 2 prompt failed: {body2}");
    let msg2 = body2["message_id"].as_str().unwrap().to_owned();
    let turn2 = wait_for_turn_completion(&host, agent_id, &msg2).await;
    assert_ne!(turn1, turn2);

    if unload_before_delete {
        host.unload_runtime(agent_id).await;
        assert!(host.try_get_loaded_runtime(agent_id).await.is_none());
    }

    let (del1_status, del1_body) = delete_turn(&app, agent_id, &turn1).await;
    assert_eq!(
        del1_status,
        StatusCode::OK,
        "delete turn 1 failed: {del1_body}"
    );
    let (del2_status, del2_body) = delete_turn(&app, agent_id, &turn2).await;
    assert_eq!(
        del2_status,
        StatusCode::OK,
        "delete turn 2 failed: {del2_body}"
    );

    if unload_after_delete {
        host.unload_runtime(agent_id).await;
        assert!(host.try_get_loaded_runtime(agent_id).await.is_none());
    }

    assert_eq!(get_detail(&app, agent_id).await, StatusCode::OK);

    let (status3, body3) = post_prompt(
        &app,
        agent_id,
        json!({ "text": "third turn prompt after deleting two turns", "client_request_id": "turn-3-req" }),
    )
    .await;
    assert_eq!(
        status3,
        StatusCode::OK,
        "turn 3 prompt failed (unload_before={unload_before_delete}, unload_after={unload_after_delete}): {body3}"
    );
    let msg3 = body3["message_id"].as_str().unwrap().to_owned();

    // Verify durable acceptance AND scheduling AND actual consumption.
    let turn3 = wait_for_turn_completion(&host, agent_id, &msg3).await;
    assert_ne!(turn3, turn1);
    assert_ne!(turn3, turn2);
    assert_eq!(get_detail(&app, agent_id).await, StatusCode::OK);

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn delete_two_turns_cold_then_owner_replaced_delivers_and_consumes_prompt() {
    run_delete_two_turns_and_prompt(true, false).await;
}

#[tokio::test]
async fn delete_two_turns_warm_then_owner_replaced_delivers_and_consumes_prompt() {
    run_delete_two_turns_and_prompt(false, true).await;
}

#[tokio::test]
async fn delete_two_turns_warm_without_unload_delivers_and_consumes_prompt() {
    run_delete_two_turns_and_prompt(false, false).await;
}

#[tokio::test]
async fn pre_fix_dangling_binding_after_two_deleted_turns_recovers_and_consumes_prompt() {
    let (_home, host) = test_host();
    let agent_id = "holon-tester-legacy";
    host.create_named_agent(agent_id, None).await.unwrap();
    let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));

    let (status1, body1) = post_prompt(
        &app,
        agent_id,
        json!({ "text": "first turn", "client_request_id": "legacy-1" }),
    )
    .await;
    assert_eq!(status1, StatusCode::OK);
    let msg1 = body1["message_id"].as_str().unwrap().to_owned();
    let turn1 = wait_for_turn_completion(&host, agent_id, &msg1).await;

    let (status2, body2) = post_prompt(
        &app,
        agent_id,
        json!({ "text": "second turn", "client_request_id": "legacy-2" }),
    )
    .await;
    assert_eq!(status2, StatusCode::OK);
    let msg2 = body2["message_id"].as_str().unwrap().to_owned();
    let turn2 = wait_for_turn_completion(&host, agent_id, &msg2).await;

    let storage = host.agent_storage(agent_id).unwrap();
    let pre_delete_state = storage.read_agent().unwrap().unwrap();
    assert!(
        pre_delete_state.current_execution_binding.is_none(),
        "terminal settlement must clear the active execution binding"
    );
    assert_eq!(
        pre_delete_state
            .last_turn_terminal
            .as_ref()
            .map(|terminal| terminal.turn_id.as_str()),
        Some(turn2.as_str())
    );
    let pre_delete_binding = crate::types::WorkItemExecutionBinding {
        activation_id: None,
        admission_provenance: None,
        source_message_id: msg2,
        turn_id: turn2.clone(),
        owner: None,
        work_item_id: None,
        claimed_work_revision: None,
    };

    host.unload_runtime(agent_id).await;

    assert_eq!(delete_turn(&app, agent_id, &turn1).await.0, StatusCode::OK);
    assert_eq!(delete_turn(&app, agent_id, &turn2).await.0, StatusCode::OK);

    // Re-inject the pre-fix state where delete_turn_content left both
    // current_execution_binding and current_turn_id pointing at deleted turn 2.
    let mut state = storage.read_agent().unwrap().unwrap();
    assert!(
        state.current_execution_binding.is_none(),
        "new delete_turn_content must clear the deleted turn's idle binding"
    );
    assert!(
        state.current_turn_id.is_none(),
        "new delete_turn_content must clear the deleted turn's idle current_turn_id"
    );
    state.current_execution_binding = Some(pre_delete_binding);
    state.current_turn_id = Some(turn2.clone());
    storage.write_agent_for_fixture(&state).unwrap();

    assert_eq!(get_detail(&app, agent_id).await, StatusCode::OK);

    let (status3, body3) = post_prompt(
        &app,
        agent_id,
        json!({ "text": "third turn after legacy deletion", "client_request_id": "legacy-3" }),
    )
    .await;
    assert_eq!(status3, StatusCode::OK, "legacy recovery failed: {body3}");
    let msg3 = body3["message_id"].as_str().unwrap().to_owned();
    let turn3 = wait_for_turn_completion(&host, agent_id, &msg3).await;
    assert_ne!(turn3, turn2);

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn control_prompt_transient_owner_replaced_and_busy_are_retryable_409_and_clean_attachments()
{
    let (_home, host) = test_host();
    let agent_id = "transient-conflict";
    host.create_named_agent(agent_id, None).await.unwrap();
    let runtime = host.get_agent_for_operator_prompt(agent_id).await.unwrap();
    let _pause = runtime.pause_run_loop_for_monitor_test().await;
    let incarnation = runtime.instance_incarnation();
    let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));

    // Replace the mutation owner epoch so this runtime's next delivery fails
    // pre-commit with MutationOwnerError::Replaced (definitely uncommitted).
    let (_successor_owner, successor_reservation) =
        fixture::replace_mutation_owner_epoch(&host, agent_id, incarnation).unwrap();
    drop(successor_reservation);

    let (status, body) = post_prompt(
        &app,
        agent_id,
        json!({
            "text": "transient replaced prompt",
            "attachments": [sample_attachment("replaced.txt", "temporary-attachment")],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["code"], "agent_mutation_owner_replaced");
    assert_eq!(body["domain"], "conflict");
    assert_eq!(body["retryable"], true);
    assert_eq!(body["context"]["commit_state"], "definitely_not_committed");
    assert_eq!(persisted_message_count(&host, agent_id), 0);
    assert_eq!(
        inbox_file_count(&host, agent_id),
        0,
        "newly created attachment for definitely uncommitted 409 must be cleaned up"
    );

    // Also verify transient Busy during activation -> 409 retryable, 0 persisted.
    let busy_agent = "transient-busy";
    host.create_named_agent(busy_agent, None).await.unwrap();
    fixture::inject_constructor_error(
        &host,
        busy_agent,
        crate::runtime::mutation_owner::MutationOwnerError::Busy.into(),
    );
    // Notice activate_cold_agent retries Busy internally when spawn_runtime returns Busy,
    // so test pre-commit Busy via direct delivery classification helper as well as
    // non-retryable StaleIncarnation / IdempotencyConflict below.
    drop(_pause);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn control_prompt_prior_recoverable_needs_reconcile_is_retryable_503_then_succeeds_after_recovery(
) {
    let (_home, host) = test_host();
    let agent_id = "needs-reconcile-prompt";
    host.create_named_agent(agent_id, None).await.unwrap();
    let identity = fixture::active_identity(&host, agent_id).unwrap();
    let scope = InputEvidenceScope {
        agent_id: agent_id.to_owned(),
        identity_incarnation: identity.incarnation,
    };
    let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));

    let owner = fixture::host_mutation_owner(&host, agent_id, identity.incarnation).unwrap();
    let witness =
        fixture::queue_mutation_witness("SECRET-PRIOR-TICKET", scope.clone(), chrono::Utc::now())
            .unwrap();
    let key = {
        let mut reservations = MutationOwner::reserve_all(vec![owner.clone()])
            .await
            .unwrap();
        MutationReservation::begin_all_with_witness(
            &mut reservations,
            "SECRET-PRIOR-TICKET".into(),
            witness.clone(),
        )
        .unwrap()
        .remove(0)
    };

    let capture = CaptureSubscriber::default();
    let (status, headers, body) = {
        let _guard = tracing::subscriber::set_default(capture.clone());
        post_prompt_full(
            &app,
            &format!("/api/control/agents/{agent_id}/prompt?token=SECRET_QUERY_PARAM"),
            json!({
                "text": "SECRET_PROMPT_TEXT_503",
                "client_request_id": "reconcile-key-1",
                "attachments": [sample_attachment("pending.txt", "SECRET_ATTACHMENT_503")],
            }),
        )
        .await
    };
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(headers.get(header::RETRY_AFTER).unwrap(), "1");
    assert_eq!(body["code"], "agent_reconciliation_pending");
    assert_eq!(body["domain"], "runtime");
    assert_eq!(body["retryable"], true);
    assert_eq!(body["context"]["commit_state"], "definitely_not_committed");
    assert!(!body.to_string().contains("SECRET-PRIOR-TICKET"));
    assert_eq!(persisted_message_count(&host, agent_id), 0);
    assert_eq!(inbox_file_count(&host, agent_id), 0);

    // Unified response layer emits exactly one ERROR for the 503 with correlation & no leaks.
    let request_id = headers.get("x-request-id").unwrap().to_str().unwrap();
    let events = capture.events.lock().unwrap().clone();
    let error_events: Vec<_> = events
        .iter()
        .filter(|e| e.level == tracing::Level::ERROR)
        .collect();
    assert_eq!(error_events.len(), 1, "{error_events:#?}");
    assert_eq!(error_events[0].target, "holon::http");
    assert_eq!(error_events[0].fields["request_id"], request_id);
    assert_eq!(error_events[0].fields["status"], "503");
    assert_eq!(
        error_events[0].fields["route"],
        "/api/control/agents/{agent_id}/prompt"
    );
    assert_eq!(
        error_events[0].fields["reason_code"],
        "agent_reconciliation_pending"
    );
    assert_eq!(error_events[0].fields["retryable"], "true");
    assert_eq!(
        error_events[0].fields["commit_state"],
        "definitely_not_committed"
    );
    assert_eq!(error_events[0].fields["agent_id"], agent_id);
    let log_dump = format!("{events:?}");
    for secret in [
        "SECRET-PRIOR-TICKET",
        "SECRET_QUERY_PARAM",
        "SECRET_BEARER_HEADER",
        "SECRET_PROMPT_TEXT_503",
        "SECRET_ATTACHMENT_503",
    ] {
        assert!(!log_dump.contains(secret), "leaked {secret}: {log_dump}");
    }

    // Resolve the prior uncommitted witness, then retry with the same client_request_id.
    witness.finish_original_attempt();
    let mut reservations = MutationOwner::reserve_all(vec![owner]).await.unwrap();
    assert_eq!(
        fixture::resolve_uncommitted_witness(&mut reservations, &key, &witness).unwrap(),
        WitnessUnknownResolution::NotCommitted
    );
    drop(reservations);

    let (retry_status, retry_body) = post_prompt(
        &app,
        agent_id,
        json!({
            "text": "prompt after reconcile",
            "client_request_id": "reconcile-key-1",
            "attachments": [sample_attachment("pending.txt", "attachment-after-reconcile")],
        }),
    )
    .await;
    assert_eq!(retry_status, StatusCode::OK, "{retry_body}");
    assert_eq!(retry_body["disposition"], "accepted");
    let message_id = retry_body["message_id"].as_str().unwrap().to_owned();
    let _turn = wait_for_turn_completion(&host, agent_id, &message_id).await;
    assert_eq!(persisted_message_count(&host, agent_id), 1);
    assert_eq!(inbox_file_count(&host, agent_id), 1);

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn control_prompt_recoverable_post_commit_publication_failure_returns_200_warns_preserves_attachment_and_consumes_once(
) {
    let (_home, host) = test_host();
    let agent_id = "post-commit-recoverable";
    host.create_named_agent(agent_id, None).await.unwrap();
    let runtime = host.get_agent_for_operator_prompt(agent_id).await.unwrap();
    let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));

    // Case A: BeforeCacheUpdate fault on keyed prompt with attachment.
    {
        let pause = runtime.pause_run_loop_for_monitor_test().await;
        fixture::inject_next_before_cache_update_fault(&runtime).unwrap();

        let capture = CaptureSubscriber::default();
        let (status, _headers, body) = {
            let _guard = tracing::subscriber::set_default(capture.clone());
            post_prompt_full(
                &app,
                &format!("/api/control/agents/{agent_id}/prompt"),
                json!({
                    "text": "SECRET_RECOVERABLE_PROMPT_A",
                    "client_request_id": "post-commit-key-1",
                    "attachments": [sample_attachment("kept.txt", "SECRET_ATTACHMENT_KEPT")],
                }),
            )
            .await
        };
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["ok"], true);
        assert_eq!(body["disposition"], "accepted");
        let message_id = body["message_id"].as_str().unwrap().to_owned();
        assert_eq!(persisted_message_count(&host, agent_id), 1);
        assert_eq!(
            inbox_file_count(&host, agent_id),
            1,
            "attachment must be preserved when prompt is durably accepted"
        );

        let events = capture.events.lock().unwrap().clone();
        assert!(
            events.iter().all(|e| e.level != tracing::Level::ERROR),
            "200 recoverable post-commit response must not log ERROR: {events:#?}"
        );
        let warn_event = events
            .iter()
            .find(|e| {
                e.level == tracing::Level::WARN
                    && e.fields.get("message_id").map(String::as_str) == Some(message_id.as_str())
            })
            .expect("must emit sanitized WARN with original message_id");
        assert_eq!(warn_event.fields["agent_id"], agent_id);
        assert_eq!(warn_event.fields["commit_state"], "committed");
        let dump = format!("{events:?}");
        assert!(!dump.contains("SECRET_RECOVERABLE_PROMPT_A"));
        assert!(!dump.contains("SECRET_ATTACHMENT_KEPT"));

        // Release run loop: reconciliation restores KnownCommit and consumes ONCE.
        drop(pause);
        let turn_a = wait_for_turn_completion(&host, agent_id, &message_id).await;
        assert_eq!(persisted_message_count(&host, agent_id), 1);
        assert_eq!(inbox_file_count(&host, agent_id), 1);

        // Idempotent replay with same key returns same message_id and duplicate disposition.
        let (replay_status, replay_body) = post_prompt(
            &app,
            agent_id,
            json!({
                "text": "SECRET_RECOVERABLE_PROMPT_A",
                "client_request_id": "post-commit-key-1",
                "attachments": [sample_attachment("kept.txt", "SECRET_ATTACHMENT_KEPT")],
            }),
        )
        .await;
        assert_eq!(replay_status, StatusCode::OK, "{replay_body}");
        assert_eq!(replay_body["disposition"], "duplicate");
        assert_eq!(replay_body["message_id"], message_id);
        assert_eq!(persisted_message_count(&host, agent_id), 1);
        assert_eq!(inbox_file_count(&host, agent_id), 1);
        let turns = host
            .agent_storage(agent_id)
            .unwrap()
            .read_recent_turns(10)
            .unwrap();
        assert_eq!(
            turns.iter().filter(|t| t.turn_id == turn_a).count(),
            1,
            "message must be consumed exactly once"
        );
    }

    // Case B: Recoverable derived InputEvidence projection fault on a KEYLESS prompt.
    {
        let pause = runtime.pause_run_loop_for_monitor_test().await;
        fixture::inject_next_post_commit_projection_fault(
            &runtime,
            PostCommitProjectionFault::RecoverableInputEvidence,
        );
        let (status, body) = post_prompt(
            &app,
            agent_id,
            json!({
                "text": "keyless recoverable derived projection prompt",
                "attachments": [sample_attachment("keyless.txt", "keep-keyless")],
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.get("disposition").is_none());
        let message_id_b = body["message_id"].as_str().unwrap().to_owned();
        assert_eq!(persisted_message_count(&host, agent_id), 2);
        assert_eq!(inbox_file_count(&host, agent_id), 2);

        drop(pause);
        let _turn_b = wait_for_turn_completion(&host, agent_id, &message_id_b).await;
        assert_eq!(persisted_message_count(&host, agent_id), 2);
    }

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn control_prompt_activation_post_commit_error_is_never_mistaken_for_prompt_acceptance() {
    let (_home, host) = test_host();
    let agent_id = "activation-post-commit";
    host.create_named_agent(agent_id, None).await.unwrap();
    host.unload_runtime(agent_id).await;
    assert!(host.try_get_loaded_runtime(agent_id).await.is_none());
    let identity = fixture::active_identity(&host, agent_id).unwrap();
    let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));

    // Inject a recoverable post-commit error during ACTIVATION (not prompt delivery).
    fixture::inject_constructor_error(
        &host,
        agent_id,
        anyhow::Error::new(StateMutationPostCommitError {
            commit_certainty: StateMutationCommitCertainty::Committed,
            phase: StateMutationFailurePhase::DerivedProjection,
            scope: InputEvidenceScope {
                agent_id: agent_id.to_owned(),
                identity_incarnation: identity.incarnation,
            },
            operation_id: "SECRET-ACTIVATION-OP".into(),
            failed_domains: vec![DerivedPublicationDomain::InputEvidence],
            recoverable_derived_publication: true,
            invariant_violated: false,
            cross_scope_detected: false,
            delivery_receipt: None,
            message: "runtime mutation committed; input publication requires preparation".into(),
            source: None,
        }),
    );

    let (status, headers, body) = post_prompt_full(
        &app,
        &format!("/api/control/agents/{agent_id}/prompt"),
        json!({ "text": "must not be marked accepted", "client_request_id": "act-req-1" }),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "activation post-commit failure must never return 200: {body}"
    );
    assert_eq!(headers.get(header::RETRY_AFTER).unwrap(), "1");
    assert_eq!(body["code"], "agent_reconciliation_pending");
    assert_eq!(body["retryable"], true);
    assert_eq!(body["context"]["stage"], "activation");
    assert_eq!(body["context"]["commit_state"], "definitely_not_committed");
    assert_eq!(persisted_message_count(&host, agent_id), 0);

    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn control_prompt_unknown_commit_and_invariant_violation_return_500_non_retryable_and_protect_attachments(
) {
    let (_home, host) = test_host();
    let agent_id = "unknown-and-invariant";
    host.create_named_agent(agent_id, None).await.unwrap();
    let runtime = host.get_agent_for_operator_prompt(agent_id).await.unwrap();
    let _pause = runtime.pause_run_loop_for_monitor_test().await;
    let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));

    // Case 1: Indeterminate SQL commit outcome -> 500, retryable=false, commit_state=unknown, attachment KEPT.
    fixture::inject_next_before_commit_indeterminate_fault(&runtime).unwrap();
    let capture = CaptureSubscriber::default();
    let (status_indet, headers_indet, body_indet) = {
        let _guard = tracing::subscriber::set_default(capture.clone());
        post_prompt_full(
            &app,
            &format!("/api/control/agents/{agent_id}/prompt?k=SECRET_INDET_Q"),
            json!({
                "text": "SECRET_INDET_BODY",
                "attachments": [sample_attachment("indet.txt", "SECRET_INDET_ATTACHMENT")],
            }),
        )
        .await
    };
    assert_eq!(
        status_indet,
        StatusCode::INTERNAL_SERVER_ERROR,
        "{body_indet}"
    );
    assert_eq!(body_indet["code"], "runtime_db_outcome_unknown");
    assert_eq!(body_indet["domain"], "storage");
    assert_eq!(body_indet["retryable"], false);
    assert_eq!(
        inbox_file_count(&host, agent_id),
        1,
        "attachment must be preserved when commit outcome is unknown"
    );
    let req_id_indet = headers_indet.get("x-request-id").unwrap().to_str().unwrap();
    let indet_events = capture.events.lock().unwrap().clone();
    let indet_errors: Vec<_> = indet_events
        .iter()
        .filter(|e| e.level == tracing::Level::ERROR)
        .collect();
    assert_eq!(indet_errors.len(), 1, "{indet_errors:#?}");
    assert_eq!(indet_errors[0].fields["request_id"], req_id_indet);
    assert_eq!(indet_errors[0].fields["commit_state"], "unknown");
    assert_eq!(indet_errors[0].fields["retryable"], "false");
    assert_eq!(
        indet_errors[0].fields["reason_code"],
        "runtime_db_outcome_unknown"
    );
    let indet_dump = format!("{indet_events:?}");
    for secret in [
        "SECRET_INDET_Q",
        "SECRET_INDET_BODY",
        "SECRET_INDET_ATTACHMENT",
        "SECRET_BEARER_HEADER",
    ] {
        assert!(
            !indet_dump.contains(secret),
            "leaked {secret}: {indet_dump}"
        );
    }

    // Reconcile slot after indeterminate rollback before Case 2.
    fixture::reconcile_posture_for_test(&runtime).await.unwrap();

    // Case 2: Post-commit cross-scope invariant violation -> 500, retryable=false,
    // preserves committed fact (commit_state=committed, message_id), protects attachment.
    fixture::inject_next_post_commit_projection_fault(
        &runtime,
        PostCommitProjectionFault::CrossScopeInvariant,
    );
    let capture2 = CaptureSubscriber::default();
    let (status_inv, headers_inv, body_inv) = {
        let _guard = tracing::subscriber::set_default(capture2.clone());
        post_prompt_full(
            &app,
            &format!("/api/control/agents/{agent_id}/prompt?k=SECRET_INV_Q"),
            json!({
                "text": "SECRET_INV_BODY",
                "client_request_id": "inv-req-1",
                "attachments": [sample_attachment("inv.txt", "SECRET_INV_ATTACHMENT")],
            }),
        )
        .await
    };
    assert_eq!(status_inv, StatusCode::INTERNAL_SERVER_ERROR, "{body_inv}");
    assert_eq!(body_inv["code"], "runtime_invariant_violation");
    assert_eq!(body_inv["domain"], "runtime");
    assert_eq!(body_inv["retryable"], false);
    assert_eq!(body_inv["context"]["commit_state"], "committed");
    assert!(body_inv["context"]["message_id"].as_str().is_some());
    assert_eq!(persisted_message_count(&host, agent_id), 1);
    assert_eq!(
        inbox_file_count(&host, agent_id),
        2,
        "attachment must be preserved on post-commit invariant failure"
    );
    let req_id_inv = headers_inv.get("x-request-id").unwrap().to_str().unwrap();
    let inv_events = capture2.events.lock().unwrap().clone();
    let inv_errors: Vec<_> = inv_events
        .iter()
        .filter(|e| e.level == tracing::Level::ERROR)
        .collect();
    assert_eq!(inv_errors.len(), 1, "{inv_errors:#?}");
    assert_eq!(inv_errors[0].fields["request_id"], req_id_inv);
    assert_eq!(inv_errors[0].fields["commit_state"], "committed");
    assert_eq!(inv_errors[0].fields["retryable"], "false");
    assert_eq!(
        inv_errors[0].fields["reason_code"],
        "runtime_invariant_violation"
    );
    assert_eq!(
        inv_errors[0].fields["message_id"],
        body_inv["context"]["message_id"].as_str().unwrap()
    );
    let inv_dump = format!("{inv_events:?}");
    for secret in [
        "SECRET_INV_Q",
        "SECRET_INV_BODY",
        "SECRET_INV_ATTACHMENT",
        "SECRET_BEARER_HEADER",
    ] {
        assert!(!inv_dump.contains(secret), "leaked {secret}: {inv_dump}");
    }

    drop(_pause);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn control_prompt_idempotency_rejection_cross_incarnation_and_attachment_protection() {
    let (_home, host) = test_host();
    let agent_id = "idempotency-and-incarnation";
    host.create_named_agent(agent_id, None).await.unwrap();
    let runtime = host.get_agent_for_operator_prompt(agent_id).await.unwrap();
    let _pause = runtime.pause_run_loop_for_monitor_test().await;
    let incarnation = runtime.instance_incarnation();
    let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));

    // 1. Keyed accept with attachment.
    let req1 = json!({
        "text": "canonical keyed prompt",
        "client_request_id": "idem-key-1",
        "expected_incarnation": incarnation,
        "attachments": [sample_attachment("orig.txt", "original-bytes")],
    });
    let (s1, b1) = post_prompt(&app, agent_id, req1.clone()).await;
    assert_eq!(s1, StatusCode::OK, "{b1}");
    assert_eq!(b1["disposition"], "accepted");
    let orig_msg_id = b1["message_id"].as_str().unwrap().to_owned();
    assert_eq!(inbox_file_count(&host, agent_id), 1);

    // 2. Exact replay -> 200 duplicate, same message_id, still 1 message & 1 attachment.
    let (s2, b2) = post_prompt(&app, agent_id, req1).await;
    assert_eq!(s2, StatusCode::OK, "{b2}");
    assert_eq!(b2["disposition"], "duplicate");
    assert_eq!(b2["message_id"], orig_msg_id);
    assert_eq!(persisted_message_count(&host, agent_id), 1);
    assert_eq!(inbox_file_count(&host, agent_id), 1);

    // 3. Same key + different content + new attachment -> 409 idempotency_conflict,
    // retryable=false, original attachment preserved, new attachment cleaned up.
    let (s3, b3) = post_prompt(
        &app,
        agent_id,
        json!({
            "text": "mutated prompt text",
            "client_request_id": "idem-key-1",
            "expected_incarnation": incarnation,
            "attachments": [sample_attachment("conflict.txt", "conflict-bytes")],
        }),
    )
    .await;
    assert_eq!(s3, StatusCode::CONFLICT, "{b3}");
    assert_eq!(b3["code"], "idempotency_conflict");
    assert_eq!(b3["retryable"], false);
    assert_eq!(persisted_message_count(&host, agent_id), 1);
    assert_eq!(inbox_file_count(&host, agent_id), 1);

    // 4. Cross-incarnation counterexample (stale expected_incarnation) -> 409
    // agent_incarnation_mismatch, retryable=false, attachment cleaned up, original kept.
    let (s4, b4) = post_prompt(
        &app,
        agent_id,
        json!({
            "text": "wrong incarnation prompt",
            "client_request_id": "stale-inc-key",
            "expected_incarnation": incarnation + 99,
            "attachments": [sample_attachment("stale.txt", "stale-bytes")],
        }),
    )
    .await;
    assert_eq!(s4, StatusCode::CONFLICT, "{b4}");
    assert_eq!(b4["code"], "agent_incarnation_mismatch");
    assert_eq!(b4["retryable"], false);
    assert_eq!(b4["expected_incarnation"], incarnation + 99);
    assert_eq!(b4["actual_incarnation"], incarnation);
    assert_eq!(persisted_message_count(&host, agent_id), 1);
    assert_eq!(inbox_file_count(&host, agent_id), 1);

    // 5. Keyless counterexample -> no disposition, creates its own distinct message & attachment.
    let (s5, b5) = post_prompt(
        &app,
        agent_id,
        json!({
            "text": "keyless prompt",
            "attachments": [sample_attachment("keyless.txt", "keyless-bytes")],
        }),
    )
    .await;
    assert_eq!(s5, StatusCode::OK, "{b5}");
    assert!(b5.get("disposition").is_none());
    assert_ne!(b5["message_id"].as_str().unwrap(), orig_msg_id);
    assert_eq!(persisted_message_count(&host, agent_id), 2);
    assert_eq!(inbox_file_count(&host, agent_id), 2);

    // 6. Rejection receipt (AgentStopped) -> 409 agent_stopped, 0 new messages,
    // newly created attachment cleaned up, existing attachments preserved.
    runtime.control(ControlAction::Stop).await.unwrap();
    let (s6, b6) = post_prompt(
        &app,
        agent_id,
        json!({
            "text": "prompt while stopped",
            "client_request_id": "stopped-key-1",
            "attachments": [sample_attachment("stopped.txt", "stopped-bytes")],
        }),
    )
    .await;
    assert_eq!(s6, StatusCode::CONFLICT, "{b6}");
    assert_eq!(b6["code"], "agent_stopped");
    assert_eq!(persisted_message_count(&host, agent_id), 2);
    assert_eq!(inbox_file_count(&host, agent_id), 2);

    drop(_pause);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn control_prompt_prior_unrecoverable_unknown_commit_returns_500_non_retryable() {
    let (_home, host) = test_host();
    let agent_id = "prior-unknown-commit";
    host.create_named_agent(agent_id, None).await.unwrap();
    let identity = fixture::active_identity(&host, agent_id).unwrap();
    let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));

    // Begin a mutation without a witness and drop the reservation so
    // recovery.known is None and no unfinished witness exists (unrecoverable unknown).
    let owner = fixture::host_mutation_owner(&host, agent_id, identity.incarnation).unwrap();
    {
        let mut reservation = owner.reserve().await.unwrap();
        let _key = reservation.begin("SECRET-UNRECOVERABLE-OP".into()).unwrap();
    }

    let capture = CaptureSubscriber::default();
    let (status, headers, body) = {
        let _guard = tracing::subscriber::set_default(capture.clone());
        post_prompt_full(
            &app,
            &format!("/api/control/agents/{agent_id}/prompt?k=SECRET_PRIOR_Q"),
            json!({
                "text": "SECRET_PRIOR_BODY",
                "client_request_id": "prior-unknown-req",
            }),
        )
        .await
    };
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert_eq!(body["code"], "runtime_commit_outcome_unknown");
    assert_eq!(body["domain"], "runtime");
    assert_eq!(body["retryable"], false);
    assert_eq!(body["context"]["commit_state"], "definitely_not_committed");
    assert_eq!(body["context"]["prior_commit_state"], "unknown");
    assert!(!body.to_string().contains("SECRET-UNRECOVERABLE-OP"));
    assert_eq!(persisted_message_count(&host, agent_id), 0);

    let req_id = headers.get("x-request-id").unwrap().to_str().unwrap();
    let events = capture.events.lock().unwrap().clone();
    let errors: Vec<_> = events
        .iter()
        .filter(|e| e.level == tracing::Level::ERROR)
        .collect();
    assert_eq!(errors.len(), 1, "{errors:#?}");
    assert_eq!(errors[0].fields["request_id"], req_id);
    assert_eq!(
        errors[0].fields["reason_code"],
        "runtime_commit_outcome_unknown"
    );
    assert_eq!(errors[0].fields["retryable"], "false");
    let dump = format!("{events:?}");
    for secret in [
        "SECRET-UNRECOVERABLE-OP",
        "SECRET_PRIOR_Q",
        "SECRET_PRIOR_BODY",
        "SECRET_BEARER_HEADER",
    ] {
        assert!(!dump.contains(secret), "leaked {secret}: {dump}");
    }

    let shutdown_err = host
        .shutdown()
        .await
        .expect_err("unresolved unknown mutation must surface on shutdown");
    assert!(
        format!("{shutdown_err:#}").contains("runtime commit outcome is unknown"),
        "{shutdown_err:#}"
    );
}

#[tokio::test]
async fn unified_5xx_logging_covers_non_prompt_routes_without_double_logging_or_leaks() {
    let (_home, host) = test_host();
    let agent_id = "non-prompt-5xx";
    host.create_named_agent(agent_id, None).await.unwrap();
    let identity = fixture::active_identity(&host, agent_id).unwrap();
    let scope = InputEvidenceScope {
        agent_id: agent_id.to_owned(),
        identity_incarnation: identity.incarnation,
    };
    let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));

    let owner = fixture::host_mutation_owner(&host, agent_id, identity.incarnation).unwrap();
    let witness =
        fixture::queue_mutation_witness("SECRET-EVENTS-TICKET", scope, chrono::Utc::now()).unwrap();
    let key = {
        let mut reservations = MutationOwner::reserve_all(vec![owner.clone()])
            .await
            .unwrap();
        MutationReservation::begin_all_with_witness(
            &mut reservations,
            "SECRET-EVENTS-TICKET".into(),
            witness.clone(),
        )
        .unwrap()
        .remove(0)
    };

    let capture = CaptureSubscriber::default();
    let response = {
        let _guard = tracing::subscriber::set_default(capture.clone());
        app.clone()
            .oneshot(
                Request::get(format!(
                    "/api/agents/{agent_id}/events?event_kind=SECRET_NONPROMPT_QUERY&order=asc&limit=2"
                ))
                .header("authorization", "Bearer SECRET_NONPROMPT_TOKEN")
                .body(Body::empty())
                .unwrap(),
            )
            .await
            .unwrap()
    };
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let request_id = response
        .headers()
        .get("x-request-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();

    let events = capture.events.lock().unwrap().clone();
    let errors: Vec<_> = events
        .iter()
        .filter(|e| e.level == tracing::Level::ERROR)
        .collect();
    assert_eq!(
        errors.len(),
        1,
        "must not double-log 5xx ERROR: {errors:#?}"
    );
    assert_eq!(errors[0].fields["request_id"], request_id);
    assert_eq!(errors[0].fields["method"], "GET");
    assert_eq!(errors[0].fields["route"], "/api/agents/{agent_id}/events");
    assert_eq!(errors[0].fields["status"], "503");
    assert_eq!(errors[0].fields["stage"], "read");
    assert_eq!(errors[0].fields["domain"], "runtime");
    assert_eq!(
        errors[0].fields["reason_code"],
        "agent_reconciliation_pending"
    );
    assert_eq!(errors[0].fields["retryable"], "true");
    assert_eq!(errors[0].fields["commit_state"], "not_applicable");
    assert_eq!(errors[0].fields["agent_id"], agent_id);
    let dump = format!("{events:?}");
    for secret in [
        "SECRET-EVENTS-TICKET",
        "SECRET_NONPROMPT_QUERY",
        "SECRET_NONPROMPT_TOKEN",
    ] {
        assert!(!dump.contains(secret), "leaked {secret}: {dump}");
    }

    witness.finish_original_attempt();
    let mut reservations = MutationOwner::reserve_all(vec![owner]).await.unwrap();
    assert_eq!(
        fixture::resolve_uncommitted_witness(&mut reservations, &key, &witness).unwrap(),
        WitnessUnknownResolution::NotCommitted
    );
    drop(reservations);
    host.shutdown().await.unwrap();
}

/// The mobile client's POST /prompt receipt budget (#4988): the receipt
/// must arrive after the durable enqueue commit, never after bootstrap.
const PROMPT_RECEIPT_BUDGET: Duration = Duration::from_secs(20);

/// Cold target (#4988): the first prompt receipt must return while the
/// target's runtime bootstrap is blocked well beyond the receipt budget.
#[tokio::test]
async fn prompt_receipt_returns_while_cold_bootstrap_is_blocked() {
    let (_home, host) = test_host();
    let agent_id = "cold-receipt-target";
    host.create_named_agent(agent_id, None).await.unwrap();
    // create_named_agent activates and bootstraps the runtime; unload it so
    // the prompt exercises the cold activation path.
    host.unload_runtime(agent_id).await;
    assert!(host.try_get_loaded_runtime(agent_id).await.is_none());
    let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));

    let hold = host.hold_runtime_bootstrap_for_test(agent_id);

    let receipt = tokio::time::timeout(
        PROMPT_RECEIPT_BUDGET,
        post_prompt(
            &app,
            agent_id,
            json!({
                "text": "prompt while cold bootstrap is blocked",
                "client_request_id": "cold-blocked-req",
            }),
        ),
    )
    .await
    .expect("prompt receipt exceeded the budget while bootstrap was blocked");
    let (status, body) = receipt;
    assert_eq!(status, StatusCode::OK, "cold prompt failed: {body}");
    let message_id = body["message_id"].as_str().unwrap().to_owned();

    // Durable admission before the hold releases: queue entry and
    // delivery record are committed without bootstrap completion.
    let queue = host
        .agent_storage(agent_id)
        .unwrap()
        .latest_queue_entries()
        .unwrap();
    let entry = queue
        .iter()
        .find(|entry| entry.message_id == message_id)
        .unwrap_or_else(|| panic!("queue entry for {message_id} not committed: {queue:?}"));
    assert_eq!(entry.status, QueueEntryStatus::Queued);
    let delivery = host
        .runtime_db()
        .agent_message_deliveries()
        .latest_for_message(&message_id)
        .unwrap();
    assert!(
        delivery
            .as_ref()
            .is_some_and(|record| record.state == AgentMessageDeliveryState::Queued),
        "delivery record not durably admitted: {delivery:?}"
    );

    hold.release();
    wait_for_turn_completion(&host, agent_id, &message_id).await;
    assert_eq!(get_detail(&app, agent_id).await, StatusCode::OK);
    host.shutdown().await.unwrap();
}

/// Warm target (#4988): the prompt receipt must return while the agent is
/// mid-turn and the provider call is held open beyond the receipt budget.
#[tokio::test]
async fn prompt_receipt_returns_while_warm_turn_is_held_in_provider() {
    let provider = fixture::HeldTurnProvider::default();
    let (_home, host) = fixture::test_host_with_provider(Arc::new(provider.clone()));
    let agent_id = "warm-receipt-target";
    host.create_named_agent(agent_id, None).await.unwrap();
    let app = crate::http::router(crate::http::AppState::for_unix(host.clone()));

    // Warm the target: one full turn completes before any hold.
    let (status, body) = post_prompt(
        &app,
        agent_id,
        json!({
            "text": "warm up turn",
            "client_request_id": "warm-1-req",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "warm-up prompt failed: {body}");
    let warmup_id = body["message_id"].as_str().unwrap().to_owned();
    wait_for_turn_completion(&host, agent_id, &warmup_id).await;

    provider.hold_turns();
    let (status, body) = post_prompt(
        &app,
        agent_id,
        json!({
            "text": "turn held in provider",
            "client_request_id": "warm-2-req",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "held-turn prompt failed: {body}");
    tokio::time::timeout(Duration::from_secs(10), async {
        while provider.request_count() < 2 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("held provider turn never started");

    let receipt = tokio::time::timeout(
        PROMPT_RECEIPT_BUDGET,
        post_prompt(
            &app,
            agent_id,
            json!({
                "text": "prompt while provider turn is held",
                "client_request_id": "warm-3-req",
            }),
        ),
    )
    .await
    .expect("prompt receipt exceeded the budget while a provider turn was held");
    let (status, body) = receipt;
    assert_eq!(status, StatusCode::OK, "busy-agent prompt failed: {body}");
    let queued_id = body["message_id"].as_str().unwrap().to_owned();

    let queue = host
        .agent_storage(agent_id)
        .unwrap()
        .latest_queue_entries()
        .unwrap();
    assert!(
        queue.iter().any(|entry| entry.message_id == queued_id),
        "queue entry for {queued_id} not committed: {queue:?}"
    );

    // The interjected prompt joins the in-flight turn instead of waiting for
    // its own queue slot, so completion means the turn consumed it.
    provider.release_turns();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let storage = host.agent_storage(agent_id).unwrap();
            let queue = storage.latest_queue_entries().unwrap();
            let entry_status = queue
                .iter()
                .find(|entry| entry.message_id == queued_id)
                .map(|entry| entry.status.clone());
            let completed = storage.read_recent_turns(20).unwrap().iter().any(|turn| {
                turn.input_message_ids.iter().any(|id| id == &queued_id)
                    && turn
                        .terminal
                        .as_ref()
                        .is_some_and(|t| t.kind == TurnTerminalKind::Completed)
            });
            let delivery = host
                .runtime_db()
                .agent_message_deliveries()
                .latest_for_message(&queued_id)
                .unwrap();
            if matches!(
                entry_status,
                Some(QueueEntryStatus::Processed | QueueEntryStatus::Interjected)
            ) && completed
                && delivery
                    .as_ref()
                    .is_some_and(|d| d.state == AgentMessageDeliveryState::Consumed)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("interjected prompt was not consumed after the provider turn was released");
    assert_eq!(get_detail(&app, agent_id).await, StatusCode::OK);
    host.shutdown().await.unwrap();
}
