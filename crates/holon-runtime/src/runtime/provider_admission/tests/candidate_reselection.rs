use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use tracing_subscriber::prelude::*;

type ConcurrentFailure = (
    RuntimeDb,
    ProviderAdmissionLease,
    ProviderAdmissionScope,
    DateTime<Utc>,
);

fn cool_primary(failure: &Mutex<Option<ConcurrentFailure>>) {
    let (db, lease, scope, now) = failure.lock().unwrap().take().unwrap();
    assert!(db
        .record_provider_admission_failure(
            &lease,
            &scope,
            ProviderCooldownPolicy::Transport,
            now,
            Some(now + Duration::minutes(10)),
            "concurrent/request",
        )
        .unwrap());
}

struct CoolOnRetry(Arc<Mutex<Option<ConcurrentFailure>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CoolOnRetry {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        // The provider has recorded the failed HTTP attempt and scheduled backoff.
        if event.metadata().fields().field("backoff_source").is_some()
            && event.metadata().fields().field("max_attempts").is_some()
        {
            cool_primary(&self.0);
        }
    }
}

#[test]
fn real_http_tool_continuation_reselects_an_independent_cooling_candidate() {
    run_tool_continuation_reselection(CoolingBoundary::FirstResponse);
}

#[test]
fn real_http_tool_continuation_reselection_preserves_retry_usage() {
    run_tool_continuation_reselection(CoolingBoundary::Retry);
}

#[test]
fn real_http_stale_tool_continuation_reselects_without_replaying_the_tool() {
    run_tool_continuation_reselection(CoolingBoundary::ReservedToolContinuation);
}

#[derive(Clone, Copy)]
enum CoolingBoundary {
    FirstResponse,
    Retry,
    ReservedToolContinuation,
}

fn run_tool_continuation_reselection(boundary: CoolingBoundary) {
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(tool_continuation_reselection(boundary));
        })
        .unwrap()
        .join()
        .unwrap();
}

async fn tool_continuation_reselection(boundary: CoolingBoundary) {
    use crate::runtime_db::provider_admission::ProviderAdmissionReservation;
    use axum::{routing::post, Json, Router};

    let retry_before_cooling = matches!(boundary, CoolingBoundary::Retry);
    let stale_after_tool = matches!(boundary, CoolingBoundary::ReservedToolContinuation);
    let failure = Arc::new(Mutex::<Option<ConcurrentFailure>>::new(None));
    let _subscriber = retry_before_cooling.then(|| {
        tracing::subscriber::set_default(
            tracing_subscriber::registry().with(CoolOnRetry(failure.clone())),
        )
    });
    let pending_failure = failure.clone();
    let primary_calls = Arc::new(AtomicUsize::new(0));
    let observed_primary = primary_calls.clone();
    let primary_requests = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let observed_primary_requests = primary_requests.clone();
    let primary = Router::new().fallback(post(move |Json(body): Json<serde_json::Value>| {
        let failure = pending_failure.clone();
        let calls = observed_primary.clone();
        let bodies = observed_primary_requests.clone();
        async move {
            bodies.lock().unwrap().push(body);
            let call = calls.fetch_add(1, Ordering::SeqCst);
            if retry_before_cooling && call == 1 {
                return Json(serde_json::json!({
                    "id": "resp-empty", "status": "completed",
                    "usage": {"input_tokens": 7, "output_tokens": 11},
                    "output": []
                }));
            }
            assert_eq!(call, 0, "cooled A must not receive a continuation");
            if !retry_before_cooling && !stale_after_tool {
                cool_primary(&failure);
            }
            Json(serde_json::json!({
                "id": "resp-tool", "status": "completed",
                "usage": {"input_tokens": 1, "output_tokens": 1},
                "output": [{
                    "type": "function_call",
                    "id": "fc-tool",
                    "status": "completed",
                    "call_id": "call-tool",
                    "name": "GetAgent",
                    "arguments": "{}"
                }]
            }))
        }
    }));
    let fallback_calls = Arc::new(AtomicUsize::new(0));
    let observed_fallback = fallback_calls.clone();
    let requests = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
    let observed_requests = requests.clone();
    let fallback = Router::new().fallback(post(move |Json(body): Json<serde_json::Value>| {
        let calls = observed_fallback.clone();
        let requests = observed_requests.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            requests.lock().unwrap().push(body);
            Json(serde_json::json!({
                "id": "msg-fallback", "type": "message", "role": "assistant",
                "model": "claude-sonnet-4-6", "stop_reason": "end_turn",
                "content": [{"type": "text", "text": "continued once"}],
                "usage": {"input_tokens": 1, "output_tokens": 1}
            }))
        }
    }));
    let primary_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fallback_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let primary_url = format!("http://{}", primary_listener.local_addr().unwrap());
    let fallback_url = format!("http://{}", fallback_listener.local_addr().unwrap());
    let primary_server =
        tokio::spawn(async move { axum::serve(primary_listener, primary).await.unwrap() });
    let fallback_server =
        tokio::spawn(async move { axum::serve(fallback_listener, fallback).await.unwrap() });
    let (_home, runtime) = continuation_runtime_with_urls([&primary_url, &fallback_url]);
    runtime.enqueue(operator()).await.unwrap();
    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime)
        .poll()
        .await
        .unwrap()
    else {
        panic!("healthy initial input")
    };
    let admission = scheduled.dispatch_plan.provider_admission.as_ref().unwrap();
    let episode_key = admission.episode_key.clone();
    let ProviderAdmissionReservation::Granted(lease) = runtime
        .runtime_db()
        .reserve_provider_admission(&admission.candidate.scopes, runtime.now(), PROBE_LEASE)
        .unwrap()
    else {
        panic!("concurrent healthy reservation")
    };
    *failure.lock().unwrap() = Some((
        runtime.runtime_db().clone(),
        lease,
        admission.candidate.connection.clone(),
        runtime.now(),
    ));
    if stale_after_tool {
        let failure = failure.clone();
        let mut dispatches = 0;
        *admission.dispatch_barrier.lock().unwrap() = Some(Box::new(move || {
            dispatches += 1;
            if dispatches == 2 {
                // The real tool ran and the continuation payload is built;
                // cool its scope before the single admit and HTTP send.
                cool_primary(&failure);
            }
        }));
    }
    let message = scheduled.message.clone();
    let terminal = Box::pin(runtime.process_message_with_plan_deferred(
        scheduled.message,
        scheduled.dispatch_plan,
        &scheduled.scheduler_decision,
    ))
    .await
    .expect("independent B must continue after A cools");
    assert!(runtime
        .commit_queue_terminal_settlement(
            crate::types::QueueEntryRecord {
                message_id: message.id.clone(),
                agent_id: message.agent_id.clone(),
                priority: message.priority,
                status: crate::types::QueueEntryStatus::Processed,
                created_at: message.created_at,
                updated_at: runtime.now(),
            },
            Vec::new(),
            true,
            Some(&terminal),
        )
        .await
        .unwrap());
    let primary_body = primary_requests.lock().unwrap()[0].to_string();
    assert!(
        !primary_body.contains("function_call_output") && !primary_body.contains("tool_result"),
        "cooled A must not receive the tool replay"
    );
    assert_eq!(
        primary_calls.load(Ordering::SeqCst),
        if retry_before_cooling { 2 } else { 1 }
    );
    assert_eq!(fallback_calls.load(Ordering::SeqCst), 1);
    let tools = runtime.storage().read_recent_tool_executions(10).unwrap();
    assert_eq!(
        tools
            .iter()
            .filter(|tool| tool.tool_name == "GetAgent")
            .count(),
        1
    );
    let requests = requests.lock().unwrap();
    let messages = requests[0]["messages"].as_array().unwrap();
    assert!(
        messages.iter().any(
            |message| message["content"].as_array().is_some_and(|blocks| {
                blocks.iter().any(|block| {
                    block["type"] == "tool_result" && block["tool_use_id"] == "call-tool"
                })
            })
        ),
        "B must receive the original tool result"
    );
    assert!(
        requests[0].to_string().contains("continue"),
        "original input retained"
    );
    let episode = runtime
        .runtime_db()
        .provider_recovery_episode(&episode_key)
        .unwrap()
        .unwrap();
    assert_eq!(
        episode.total_requests,
        if retry_before_cooling { 3 } else { 2 },
        "only actual HTTP requests are charged"
    );
    if stale_after_tool {
        assert!(failure.lock().unwrap().is_none());
        let events = runtime.storage().read_recent_events(256).unwrap();
        let rejection = events
            .iter()
            .find(|event| {
                event.kind == "provider_dispatch_rejected"
                    && event.data["denial"]
                        .as_str()
                        .is_some_and(|denial| denial.starts_with("ScopeCooling"))
            })
            .expect("the built tool continuation must be rejected before HTTP");
        assert_eq!(rejection.data["dispatch_occurred"], false);
        assert_eq!(rejection.data["prior_dispatches"], 1);
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "provider_attempt_failed")
                .count(),
            0,
            "the rejected continuation is not a failed HTTP request"
        );
    }
    if retry_before_cooling {
        assert!(failure.lock().unwrap().is_none(), "retry boundary cooled A");
        let events = runtime.storage().read_recent_events(256).unwrap();
        let round = events
            .iter()
            .find(|event| {
                event.data["round"] == 2
                    && event.data["provider_attempt_timeline"]["winning_model_ref"]
                        .as_str()
                        .is_some_and(|model| model.contains("claude"))
            })
            .expect("completed continuation round");
        let timeline = &round.data["provider_attempt_timeline"];
        let attempts = timeline["attempts"].as_array().unwrap();
        assert_eq!(attempts.len(), 2, "A retry failure and B success retained");
        assert_eq!(attempts[0]["token_usage"]["input_tokens"], 7);
        assert_eq!(attempts[0]["token_usage"]["output_tokens"], 11);
        assert_eq!(attempts[1]["token_usage"]["input_tokens"], 1);
        assert_eq!(timeline["aggregated_token_usage"]["input_tokens"], 8);
        assert_eq!(timeline["aggregated_token_usage"]["output_tokens"], 12);
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "provider_attempt_failed")
                .count(),
            1,
            "one real failed HTTP attempt; local guard denial is not HTTP"
        );
    }
    assert!(runtime
        .runtime_db()
        .provider_queue_parking("default", &message.id)
        .unwrap()
        .is_none());
    primary_server.abort();
    fallback_server.abort();
}

#[test]
fn context_overflow_recovery_quota_does_not_reset_after_route_reselection() {
    std::thread::Builder::new()
        .name("context-reselection-quota".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(context_overflow_recovery_quota_across_route_reselection());
        })
        .unwrap()
        .join()
        .unwrap();
}

async fn context_overflow_recovery_quota_across_route_reselection() {
    use crate::runtime::tests::{
        support::public_tools_prompt_budget_estimated_tokens,
        turns::publish_committed_history_fixture,
    };
    use crate::runtime_db::provider_admission::ProviderAdmissionReservation;
    use axum::{http::StatusCode, response::IntoResponse, routing::post, Json, Router};

    let failure = Arc::new(Mutex::<Option<ConcurrentFailure>>::new(None));
    let pending_failure = failure.clone();
    let primary_calls = Arc::new(AtomicUsize::new(0));
    let observed_primary = primary_calls.clone();
    let primary_sizes = Arc::new(Mutex::new(Vec::<usize>::new()));
    let observed_primary_sizes = primary_sizes.clone();
    let primary = Router::new().fallback(post(move |body: axum::body::Bytes| {
        let failure = pending_failure.clone();
        let calls = observed_primary.clone();
        let sizes = observed_primary_sizes.clone();
        async move {
            sizes.lock().unwrap().push(body.len());
            match calls.fetch_add(1, Ordering::SeqCst) {
                0 => (
                    StatusCode::BAD_REQUEST,
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    r#"{"error":{"code":"context_length_exceeded","message":"Your input exceeds the context window of this model."}}"#,
                )
                    .into_response(),
                1 => {
                    cool_primary(&failure);
                    Json(serde_json::json!({
                        "id": "resp-recovered-tool",
                        "status": "completed",
                        "usage": {"input_tokens": 256, "output_tokens": 12},
                        "output": [{
                            "type": "function_call",
                            "id": "fc-tool",
                            "status": "completed",
                            "call_id": "call-tool",
                            "name": "GetAgent",
                            "arguments": "{}"
                        }]
                    }))
                    .into_response()
                }
                call => panic!("cooled primary must not receive call {call}"),
            }
        }
    }));

    let fallback_calls = Arc::new(AtomicUsize::new(0));
    let observed_fallback = fallback_calls.clone();
    let fallback = Router::new().fallback(post(move |_body: axum::body::Bytes| {
        let calls = observed_fallback.clone();
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            (
                StatusCode::BAD_REQUEST,
                [(axum::http::header::CONTENT_TYPE, "application/json")],
                r#"{"type":"error","error":{"type":"invalid_request_error","message":"prompt is too long: 210000 tokens > 200000 maximum"}}"#,
            )
                .into_response()
        }
    }));

    let primary_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let fallback_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let primary_url = format!("http://{}", primary_listener.local_addr().unwrap());
    let fallback_url = format!("http://{}", fallback_listener.local_addr().unwrap());
    let primary_server =
        tokio::spawn(async move { axum::serve(primary_listener, primary).await.unwrap() });
    let fallback_server =
        tokio::spawn(async move { axum::serve(fallback_listener, fallback).await.unwrap() });

    let (_home, runtime) = continuation_runtime_with_urls([&primary_url, &fallback_url]);
    let historical_repeats =
        public_tools_prompt_budget_estimated_tokens() * 7 / 8 * 4 / "historical context".len();
    publish_committed_history_fixture(
        &runtime,
        "turn-reselection-overflow-history",
        1,
        None,
        "historical context".repeat(historical_repeats),
    )
    .await;

    runtime.enqueue(operator()).await.unwrap();
    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime)
        .poll()
        .await
        .unwrap()
    else {
        panic!("healthy initial input")
    };
    let admission = scheduled.dispatch_plan.provider_admission.as_ref().unwrap();
    let ProviderAdmissionReservation::Granted(lease) = runtime
        .runtime_db()
        .reserve_provider_admission(&admission.candidate.scopes, runtime.now(), PROBE_LEASE)
        .unwrap()
    else {
        panic!("concurrent healthy reservation")
    };
    *failure.lock().unwrap() = Some((
        runtime.runtime_db().clone(),
        lease,
        admission.candidate.connection.clone(),
        runtime.now(),
    ));

    let terminal = Box::pin(runtime.process_message_with_plan_deferred(
        scheduled.message,
        scheduled.dispatch_plan,
        &scheduled.scheduler_decision,
    ))
    .await
    .expect("post-recovery overflow after route switch must terminate cleanly with handoff");

    assert_eq!(
        terminal.terminal.kind,
        crate::types::TurnTerminalKind::Aborted
    );
    assert_eq!(
        primary_calls.load(Ordering::SeqCst),
        2,
        "primary should see initial 400 and single recovery retry 200"
    );
    let sizes = primary_sizes.lock().unwrap();
    assert!(
        sizes[1] < sizes[0],
        "primary recovery retry must be smaller than initial request: {sizes:?}"
    );
    assert_eq!(
        fallback_calls.load(Ordering::SeqCst),
        1,
        "route reselection must recalculate budget without granting a second recovery retry"
    );
    let events = runtime.storage().read_recent_events(256).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == "turn_context_length_recovery")
            .count(),
        1
    );
    assert!(
        events.iter().any(|e| e.kind == "provider_switch"),
        "route switch event must be recorded"
    );
    let exceeded = events
        .iter()
        .find(|e| e.kind == "turn_context_length_exceeded")
        .expect("reselected route overflow must emit turn_context_length_exceeded");
    assert_eq!(exceeded.data["recovery_phase"], "post_recovery_overflow");
    primary_server.abort();
    fallback_server.abort();
}
