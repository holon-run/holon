use std::{
    convert::Infallible,
    future::Future,
    pin::Pin,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    task::Context,
};

use axum::{
    body::{to_bytes, Body, Bytes},
    http::{Request, Response, StatusCode},
    routing::get,
    Router,
};
use futures_util::task::noop_waker;
use tower::{Layer, Service, ServiceExt};
use tower_http::trace::TraceLayer;

use super::in_flight::InFlightLayer;
use super::redact_request_path;

#[test]
fn callback_paths_hide_capabilities() {
    assert_eq!(
        redact_request_path("/api/callbacks/wake/opaque"),
        "/api/callbacks/wake/<redacted>"
    );
    assert_eq!(
        redact_request_path("/api/callbacks/enqueue/opaque"),
        "/api/callbacks/enqueue/<redacted>"
    );
    assert_eq!(redact_request_path("/api/agents"), "/api/agents");
}

fn get_request(uri: &str) -> Request<Body> {
    Request::builder().uri(uri).body(Body::empty()).unwrap()
}

async fn never() {
    std::future::pending::<()>().await
}

/// Router mirroring production ordering: the in-flight layer wraps the route
/// and the trace layer wraps the in-flight layer.
fn counting_router(counter: Arc<AtomicUsize>) -> Router {
    Router::new()
        .route("/ok", get(|| async { "ok" }))
        .route("/created", get(|| async { StatusCode::CREATED }))
        .route("/bad", get(|| async { StatusCode::BAD_REQUEST }))
        .route("/boom", get(|| async { StatusCode::INTERNAL_SERVER_ERROR }))
        .route("/pending", get(never))
        .route(
            "/stream",
            get(|| async {
                let chunks = futures_util::stream::iter(vec![Ok::<_, std::io::Error>(
                    Bytes::from_static(b"chunk"),
                )]);
                Response::new(Body::from_stream(chunks))
            }),
        )
        .route(
            "/upgrade",
            get(|| async {
                Response::builder()
                    .status(StatusCode::SWITCHING_PROTOCOLS)
                    .body(Body::empty())
                    .unwrap()
            }),
        )
        .layer(InFlightLayer::with_counter(counter))
        .layer(TraceLayer::new_for_http())
}

fn assert_returns_to(counter: &AtomicUsize, expected: usize) {
    assert_eq!(counter.load(Ordering::Relaxed), expected);
}

#[tokio::test]
async fn completed_request_returns_unit() {
    let counter = Arc::new(AtomicUsize::new(0));
    let response = counting_router(counter.clone())
        .oneshot(get_request("/ok"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_returns_to(&counter, 0);
}

#[tokio::test]
async fn early_client_responses_return_unit() {
    let counter = Arc::new(AtomicUsize::new(0));
    // 4xx is not a server failure but still must return the unit once.
    let response = counting_router(counter.clone())
        .oneshot(get_request("/bad"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_returns_to(&counter, 0);
}

#[tokio::test]
async fn server_error_response_returns_unit_once() {
    let counter = Arc::new(AtomicUsize::new(0));
    // 5xx triggers both `on_response` and `on_failure(Status)`; the counter
    // must still return exactly one unit, never two.
    let response = counting_router(counter.clone())
        .oneshot(get_request("/boom"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_returns_to(&counter, 0);
}

#[tokio::test]
async fn cancelled_pending_request_returns_unit() {
    let counter = Arc::new(AtomicUsize::new(0));
    let mut future = Box::pin(counting_router(counter.clone()).oneshot(get_request("/pending")));
    let waker = noop_waker();
    let mut cx = Context::from_waker(&waker);
    assert!(future.as_mut().poll(&mut cx).is_pending());
    assert_returns_to(&counter, 1);
    // Dropping the response future simulates a client disconnect before the
    // response headers were produced.
    drop(future);
    assert_returns_to(&counter, 0);
}

#[tokio::test]
async fn unpolled_request_future_returns_unit_on_drop() {
    let counter = Arc::new(AtomicUsize::new(0));
    let mut service = InFlightLayer::with_counter(counter.clone()).layer(tower::service_fn(
        |_req: Request<Body>| async {
            Ok::<Response<Body>, Infallible>(Response::new(Body::empty()))
        },
    ));
    let future = service.call(get_request("/"));
    // Accepting the request increments before the first poll.
    assert_returns_to(&counter, 1);
    drop(future);
    assert_returns_to(&counter, 0);
}

#[tokio::test]
async fn service_error_returns_unit() {
    let counter = Arc::new(AtomicUsize::new(0));
    let mut service = InFlightLayer::with_counter(counter.clone()).layer(tower::service_fn(
        |_req: Request<Body>| async { Err::<Response<Body>, &'static str>("boom") },
    ));
    let result = service.call(get_request("/")).await;
    assert!(result.is_err());
    assert_returns_to(&counter, 0);
}

#[tokio::test]
async fn streaming_body_does_not_change_counter_after_headers() {
    let counter = Arc::new(AtomicUsize::new(0));
    let response = counting_router(counter.clone())
        .oneshot(get_request("/stream"))
        .await
        .unwrap();
    // Unit returned when headers were ready, before the body streams.
    assert_returns_to(&counter, 0);
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(&bytes[..], b"chunk");
    // Consuming the body must not touch the counter again.
    assert_returns_to(&counter, 0);
}

#[tokio::test]
async fn switching_protocols_response_returns_unit_at_headers() {
    let counter = Arc::new(AtomicUsize::new(0));
    let response = counting_router(counter.clone())
        .oneshot(get_request("/upgrade"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
    // 101 returned the unit at response headers; the later upgrade session does
    // not change the value.
    assert_returns_to(&counter, 0);
}

async fn poll_pending<F>(future: &mut Pin<Box<F>>, cx: &mut Context<'_>)
where
    F: Future,
{
    assert!(future.as_mut().poll(cx).is_pending());
}

#[tokio::test]
async fn two_in_flight_cancel_then_finish_forward_order() {
    let counter = Arc::new(AtomicUsize::new(0));
    let app = counting_router(counter.clone());
    let mut first = Box::pin(app.clone().oneshot(get_request("/pending")));
    let mut second = Box::pin(app.clone().oneshot(get_request("/pending")));
    let waker = noop_waker();
    let mut cx = Context::from_waker(&waker);
    poll_pending(&mut first, &mut cx).await;
    poll_pending(&mut second, &mut cx).await;
    assert_returns_to(&counter, 2);

    // Cancelling the first returns only its own unit: B+2 -> B+1.
    drop(first);
    assert_returns_to(&counter, 1);
    // The second finishes only when its future is dropped: B+1 -> B.
    drop(second);
    assert_returns_to(&counter, 0);
}

#[tokio::test]
async fn two_in_flight_cancel_then_finish_reverse_order() {
    let counter = Arc::new(AtomicUsize::new(0));
    let app = counting_router(counter.clone());
    let mut first = Box::pin(app.clone().oneshot(get_request("/pending")));
    let mut second = Box::pin(app.clone().oneshot(get_request("/pending")));
    let waker = noop_waker();
    let mut cx = Context::from_waker(&waker);
    poll_pending(&mut first, &mut cx).await;
    poll_pending(&mut second, &mut cx).await;
    assert_returns_to(&counter, 2);

    // Reverse order: the second (last accepted) is cancelled first.
    drop(second);
    assert_returns_to(&counter, 1);
    drop(first);
    assert_returns_to(&counter, 0);
}

#[derive(Debug, Clone)]
struct CapturedEvent {
    level: tracing::Level,
    target: String,
    fields: std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Default)]
struct CaptureSubscriber {
    events: Arc<std::sync::Mutex<Vec<CapturedEvent>>>,
}

struct FieldRecorder(std::collections::BTreeMap<String, String>);

impl tracing::field::Visit for FieldRecorder {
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
        let mut recorder = FieldRecorder(std::collections::BTreeMap::new());
        event.record(&mut recorder);
        self.events.lock().unwrap().push(CapturedEvent {
            level: *event.metadata().level(),
            target: event.metadata().target().to_owned(),
            fields: recorder.0,
        });
    }
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

#[tokio::test]
async fn unified_5xx_logging_covers_upstream_metadata_fallback_and_forbids_leaks() {
    use crate::error::{
        http_error, record_http_error_metadata, HttpErrorCommitState, HttpErrorEnvelope,
        HttpServerErrorMetadata,
    };
    use axum::routing::post;
    use holon_config::ApiCorsConfigFile;
    use holon_domain::RuntimeErrorDomain;

    let api = Router::new()
        .route(
            "/control/agents/{agent_id}/prompt",
            post(|| async {
                let resp = http_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    HttpErrorEnvelope::new(
                        "runtime_invariant_violation",
                        "committed but invariant failed",
                    )
                    .domain(RuntimeErrorDomain::Runtime)
                    .retryable(false),
                );
                record_http_error_metadata(
                    HttpServerErrorMetadata::new(
                        "derived_publication",
                        RuntimeErrorDomain::Runtime,
                        "runtime_invariant_violation",
                        false,
                        HttpErrorCommitState::Committed,
                    )
                    .with_agent_id("agent-alpha")
                    .with_identity_incarnation(3)
                    .with_message_id("msg_abc123")
                    .with_delivery_id("delivery1_xyz789"),
                );
                resp
            }),
        )
        .route(
            "/other/{item_id}",
            get(|| async {
                http_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    HttpErrorEnvelope::new("runtime_db_busy", "busy")
                        .domain(RuntimeErrorDomain::Storage)
                        .retryable(true)
                        .context("stage", "storage_read")
                        .context("commit_state", "definitely_not_committed"),
                )
            }),
        )
        .route(
            "/bare-500/{secret_seg}",
            get(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
        )
        .route("/ok", get(|| async { StatusCode::OK }));

    let app = super::apply_http_layers(
        Router::new()
            .nest("/api", api)
            .fallback(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
        &ApiCorsConfigFile::default(),
    );

    let capture = CaptureSubscriber::default();
    let _guard = tracing::subscriber::set_default(capture.clone());

    // 1. Prompt route with rich upstream metadata + secret query/header/body
    let response = app
        .clone()
        .oneshot(
            Request::post("/api/control/agents/agent-alpha/prompt?token=SECRET_QUERY_1")
                .header("authorization", "Bearer SECRET_BEARER_1")
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"text":"SECRET_PROMPT_BODY","attachments":[{"data_base64":"U0VDUkVUX0FUVEFDSA=="}]}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let req_id_1 = response
        .headers()
        .get("x-request-id")
        .expect("x-request-id header must be set")
        .to_str()
        .unwrap()
        .to_owned();

    // 2. Non-prompt route using http_error(503, ...)
    let response = app
        .clone()
        .oneshot(
            Request::get("/api/other/SECRET_ITEM_SEG?k=SECRET_QUERY_2")
                .header("authorization", "Bearer SECRET_BEARER_2")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let req_id_2 = response
        .headers()
        .get("x-request-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();

    // 3. Bare 500 (missing metadata fallback) on matched route
    let response = app
        .clone()
        .oneshot(
            Request::get("/api/bare-500/SECRET_PATH_TOKEN?q=SECRET_QUERY_3")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let req_id_3 = response
        .headers()
        .get("x-request-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();

    // 4. Unmatched fallback returning bare 500
    let response = app
        .clone()
        .oneshot(
            Request::get("/unmatched/SECRET_UNMATCHED_URI?k=SECRET_QUERY_4")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let req_id_4 = response
        .headers()
        .get("x-request-id")
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();

    // 5. 200 OK must NOT emit ERROR
    let response = app.oneshot(get_request("/api/ok")).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let events = capture.events.lock().unwrap().clone();
    let errors: Vec<_> = events
        .iter()
        .filter(|event| event.level == tracing::Level::ERROR)
        .collect();
    assert_eq!(
        errors.len(),
        4,
        "expected exactly one ERROR per 5xx response (4 total), got: {errors:#?}"
    );

    // Verify all 4 ERROR records
    assert_eq!(errors[0].target, "holon::http");
    assert_eq!(errors[0].fields["request_id"], req_id_1);
    assert_eq!(errors[0].fields["method"], "POST");
    assert_eq!(
        errors[0].fields["route"],
        "/api/control/agents/{agent_id}/prompt"
    );
    assert_eq!(errors[0].fields["status"], "500");
    assert!(errors[0].fields.contains_key("elapsed_ms"));
    assert_eq!(errors[0].fields["stage"], "derived_publication");
    assert_eq!(errors[0].fields["domain"], "runtime");
    assert_eq!(
        errors[0].fields["reason_code"],
        "runtime_invariant_violation"
    );
    assert_eq!(errors[0].fields["retryable"], "false");
    assert_eq!(errors[0].fields["commit_state"], "committed");
    assert_eq!(errors[0].fields["agent_id"], "agent-alpha");
    assert_eq!(errors[0].fields["identity_incarnation"], "3");
    assert_eq!(errors[0].fields["message_id"], "msg_abc123");
    assert_eq!(errors[0].fields["delivery_id"], "delivery1_xyz789");

    assert_eq!(errors[1].fields["request_id"], req_id_2);
    assert_eq!(errors[1].fields["method"], "GET");
    assert_eq!(errors[1].fields["route"], "/api/other/{item_id}");
    assert_eq!(errors[1].fields["status"], "503");
    assert_eq!(errors[1].fields["stage"], "storage_read");
    assert_eq!(errors[1].fields["domain"], "storage");
    assert_eq!(errors[1].fields["reason_code"], "runtime_db_busy");
    assert_eq!(errors[1].fields["retryable"], "true");
    assert_eq!(errors[1].fields["commit_state"], "definitely_not_committed");

    assert_eq!(errors[2].fields["request_id"], req_id_3);
    assert_eq!(errors[2].fields["route"], "/api/bare-500/{secret_seg}");
    assert_eq!(errors[2].fields["stage"], "unknown");
    assert_eq!(errors[2].fields["domain"], "unknown");
    assert_eq!(errors[2].fields["reason_code"], "unclassified_server_error");
    assert_eq!(errors[2].fields["retryable"], "false");
    assert_eq!(errors[2].fields["commit_state"], "unknown");

    assert_eq!(errors[3].fields["request_id"], req_id_4);
    assert_eq!(errors[3].fields["route"], "<unmatched>");
    assert_eq!(errors[3].fields["reason_code"], "unclassified_server_error");

    let serialized_all = format!("{events:?}");
    for forbidden in [
        "SECRET_QUERY_1",
        "SECRET_QUERY_2",
        "SECRET_QUERY_3",
        "SECRET_QUERY_4",
        "SECRET_BEARER_1",
        "SECRET_BEARER_2",
        "SECRET_PROMPT_BODY",
        "U0VDUkVUX0FUVEFDSA",
        "SECRET_ITEM_SEG",
        "SECRET_PATH_TOKEN",
        "SECRET_UNMATCHED_URI",
    ] {
        assert!(
            !serialized_all.contains(forbidden),
            "5xx log leaked sensitive sample {forbidden}: {serialized_all}"
        );
    }
}

#[tokio::test]
async fn trace_layer_uses_route_aware_slow_and_large_thresholds() {
    use crate::response::{
        HTTP_AGGREGATE_LARGE_RESPONSE_WARN_BYTES, HTTP_LARGE_RESPONSE_WARN_BYTES,
        HTTP_SLOW_RESPONSE_WARN_AFTER,
    };
    use holon_config::ApiCorsConfigFile;

    let normal_aggregate_body = Bytes::from(vec![b'a'; 300 * 1024]);
    let upper_normal_aggregate_body = Bytes::from(vec![b'b'; 500 * 1024]);
    let oversized_aggregate_body =
        Bytes::from(vec![b'c'; HTTP_AGGREGATE_LARGE_RESPONSE_WARN_BYTES]);
    let oversized_entity_body = Bytes::from(vec![b'd'; HTTP_LARGE_RESPONSE_WARN_BYTES]);

    fn sized_response(body: Bytes) -> Response<Body> {
        let len = body.len().to_string();
        Response::builder()
            .status(StatusCode::OK)
            .header(axum::http::header::CONTENT_LENGTH, len)
            .body(Body::from(body))
            .unwrap()
    }

    let api = Router::new()
        .route(
            "/agents/snapshot",
            get({
                let body = normal_aggregate_body.clone();
                move || {
                    let body = body.clone();
                    async move { sized_response(body) }
                }
            }),
        )
        .route(
            "/agents/list",
            get({
                let body = upper_normal_aggregate_body.clone();
                move || {
                    let body = body.clone();
                    async move { sized_response(body) }
                }
            }),
        )
        .route(
            "/models",
            get({
                let body = normal_aggregate_body.clone();
                move || {
                    let body = body.clone();
                    async move { sized_response(body) }
                }
            }),
        )
        .route(
            "/agents/{agent_id}/state",
            get({
                let body = oversized_entity_body.clone();
                move || {
                    let body = body.clone();
                    async move { sized_response(body) }
                }
            }),
        );

    let app = super::apply_http_layers(
        Router::new().nest("/api", api).route(
            "/agents/snapshot",
            get({
                let body = oversized_aggregate_body.clone();
                move || {
                    let body = body.clone();
                    async move { sized_response(body) }
                }
            }),
        ),
        &ApiCorsConfigFile::default(),
    );

    let capture = CaptureSubscriber::default();
    let _guard = tracing::subscriber::set_default(capture.clone());

    // Fast aggregate routes (300–500 KiB) must not emit WARN.
    for uri in ["/api/agents/snapshot", "/api/agents/list", "/api/models"] {
        let response = app.clone().oneshot(get_request(uri)).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }
    let fast_events = capture.events.lock().unwrap().clone();
    assert!(
        fast_events
            .iter()
            .all(|event| event.level != tracing::Level::WARN),
        "fast aggregate responses must not emit WARN: {fast_events:#?}"
    );
    let fast_info_bytes: Vec<&str> = fast_events
        .iter()
        .filter(|event| event.level == tracing::Level::INFO && event.target == "holon::http")
        .filter_map(|event| event.fields.get("response_bytes").map(String::as_str))
        .collect();
    assert_eq!(
        fast_info_bytes,
        vec![
            normal_aggregate_body.len().to_string(),
            upper_normal_aggregate_body.len().to_string(),
            normal_aggregate_body.len().to_string(),
        ],
        "expected TraceLayer to observe Content-Length for fast aggregate routes"
    );

    // Oversized aggregate response (2 MiB) on unprefixed route must emit WARN.
    let response = app
        .clone()
        .oneshot(get_request("/agents/snapshot"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    // Single-entity route at 128 KiB must still emit WARN.
    let response = app
        .clone()
        .oneshot(get_request("/api/agents/a1/state"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    // Slow response (>= 2s) on an aggregate route must still emit WARN.
    let slow_app = super::apply_http_layers(
        Router::new().nest(
            "/api",
            Router::new().route(
                "/agents/snapshot",
                get(|| async {
                    tokio::time::sleep(
                        HTTP_SLOW_RESPONSE_WARN_AFTER + std::time::Duration::from_millis(20),
                    )
                    .await;
                    StatusCode::OK
                }),
            ),
        ),
        &ApiCorsConfigFile::default(),
    );
    let response = slow_app
        .oneshot(get_request("/api/agents/snapshot"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let events = capture.events.lock().unwrap().clone();
    let warns: Vec<_> = events
        .iter()
        .filter(|event| event.level == tracing::Level::WARN)
        .collect();
    assert_eq!(warns.len(), 3, "expected 3 WARN events, got: {warns:#?}");

    assert_eq!(warns[0].target, "holon::http");
    assert_eq!(warns[0].fields["reason"], "large");
    assert_eq!(
        warns[0].fields["large_threshold_bytes"],
        HTTP_AGGREGATE_LARGE_RESPONSE_WARN_BYTES.to_string()
    );
    assert_eq!(warns[1].target, "holon::http");
    assert_eq!(warns[1].fields["reason"], "large");
    assert_eq!(
        warns[1].fields["large_threshold_bytes"],
        HTTP_LARGE_RESPONSE_WARN_BYTES.to_string()
    );
    assert_eq!(warns[2].target, "holon::http");
    assert_eq!(warns[2].fields["reason"], "slow");
}
