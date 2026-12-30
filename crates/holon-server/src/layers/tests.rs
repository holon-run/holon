use std::{
    convert::Infallible,
    future::Future,
    pin::Pin,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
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
    /// `request_id` recorded on the span that was current when the event was
    /// emitted. Ordinary INFO and slow/large WARN response events carry the
    /// request identity on the `http_request` span, not as event fields.
    span_request_id: Option<String>,
}

impl CapturedEvent {
    /// The request this record belongs to, if any.
    fn request_id(&self) -> Option<&str> {
        self.fields
            .get("request_id")
            .map(String::as_str)
            .or(self.span_request_id.as_deref())
    }
}

type FieldMap = std::collections::BTreeMap<String, String>;

#[derive(Clone, Default)]
struct CaptureSubscriber {
    events: Arc<std::sync::Mutex<Vec<CapturedEvent>>>,
    // Fields recorded per span and the stack of currently entered spans, so
    // an event can be tied back to the `http_request` span it fired inside.
    spans: Arc<
        std::sync::Mutex<
            std::collections::HashMap<
                tracing::span::Id,
                (FieldMap, &'static tracing::Metadata<'static>),
            >,
        >,
    >,
    next_span_id: Arc<AtomicU64>,
    entered: Arc<std::sync::Mutex<Vec<tracing::span::Id>>>,
}

struct FieldRecorder(FieldMap);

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
    fn new_span(&self, span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        let id = tracing::span::Id::from_u64(self.next_span_id.fetch_add(1, Ordering::SeqCst) + 1);
        let mut recorder = FieldRecorder(FieldMap::new());
        span.record(&mut recorder);
        self.spans
            .lock()
            .unwrap()
            .insert(id.clone(), (recorder.0, span.metadata()));
        id
    }
    fn record(&self, span: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        let mut recorder = FieldRecorder(FieldMap::new());
        values.record(&mut recorder);
        if let Some((fields, _)) = self.spans.lock().unwrap().get_mut(span) {
            fields.append(&mut recorder.0);
        }
    }
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut recorder = FieldRecorder(FieldMap::new());
        event.record(&mut recorder);
        let current = self.entered.lock().unwrap().last().cloned();
        let span_request_id = current.as_ref().and_then(|id| {
            self.spans
                .lock()
                .unwrap()
                .get(id)
                .and_then(|(fields, _)| fields.get("request_id").cloned())
        });
        self.events.lock().unwrap().push(CapturedEvent {
            level: *event.metadata().level(),
            target: event.metadata().target().to_owned(),
            fields: recorder.0,
            span_request_id,
        });
    }
    fn enter(&self, span: &tracing::span::Id) {
        self.entered.lock().unwrap().push(span.clone());
    }
    fn exit(&self, _span: &tracing::span::Id) {
        self.entered.lock().unwrap().pop();
    }
    // `Span::current()` asks the subscriber, so the diagnostics middleware can
    // record `request_id` on the entered `http_request` span like it does under
    // the real registry.
    fn current_span(&self) -> tracing_core::span::Current {
        let current = self.entered.lock().unwrap().last().cloned();
        current
            .and_then(|id| {
                self.spans
                    .lock()
                    .unwrap()
                    .get(&id)
                    .map(|(_, metadata)| (id, *metadata))
            })
            .map(|(id, metadata)| tracing_core::span::Current::new(id, metadata))
            .unwrap_or_else(tracing_core::span::Current::none)
    }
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

/// Mirrors `holon_http_api::ApiJson`: a rejected `extract_json` short-circuits
/// the handler, so the rejection response is the final response.
#[derive(serde::Deserialize)]
struct Probe {
    count: u32,
}

struct JsonProbe(Probe);

impl<S> axum::extract::FromRequest<S> for JsonProbe
where
    S: Send + Sync,
{
    type Rejection = crate::error::HttpJsonRejection;

    async fn from_request(
        request: Request<Body>,
        state: &S,
    ) -> std::result::Result<Self, Self::Rejection> {
        crate::error::extract_json(request, state)
            .await
            .map(JsonProbe)
    }
}

const SECRET_BODY_ERROR: &str = "SECRET_BODY_ERROR_DETAIL";

/// Body stream that stalls past the slow-response threshold before failing,
/// like a slow mobile upload that drops mid-request.
fn slow_failing_body(delay: std::time::Duration) -> Body {
    Body::from_stream(futures_util::stream::once(async move {
        tokio::time::sleep(delay).await;
        Err::<Bytes, std::io::Error>(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            SECRET_BODY_ERROR,
        ))
    }))
}

fn holon_http_events(capture: &CaptureSubscriber) -> Vec<CapturedEvent> {
    capture
        .events
        .lock()
        .unwrap()
        .iter()
        .filter(|event| event.target == "holon::http")
        .cloned()
        .collect()
}

fn assert_no_request_body_label(event: &CapturedEvent) {
    assert!(
        !event.fields.contains_key("stage") && !event.fields.contains_key("reason_code"),
        "response must not carry a request_body label: {event:?}"
    );
}

fn assert_request_body_label(event: &CapturedEvent, reason_code: &str) {
    assert_eq!(event.fields["stage"], "request_body", "{event:?}");
    assert_eq!(event.fields["reason_code"], reason_code, "{event:?}");
}

#[tokio::test]
async fn request_body_rejections_label_response_logs_without_cross_labeling() {
    use crate::error::{bad_request, http_error, HttpErrorEnvelope, HttpJsonRejection};
    use axum::routing::{get, post};
    use holon_config::ApiCorsConfigFile;

    let business_writes = Arc::new(AtomicUsize::new(0));
    let writes = business_writes.clone();
    let api = Router::new()
        .route(
            "/json/{item}",
            post(move |probe: JsonProbe| {
                let writes = writes.clone();
                async move {
                    writes.fetch_add(1, Ordering::SeqCst);
                    (StatusCode::OK, format!("count={}", probe.0.count))
                }
            }),
        )
        .route(
            "/swallow",
            // A handler that consumes the rejection and answers 5xx: the
            // rejection's label must not leak onto that server error.
            post(
                |result: std::result::Result<JsonProbe, HttpJsonRejection>| async move {
                    match result {
                        Ok(_) => StatusCode::OK,
                        Err(_) => StatusCode::INTERNAL_SERVER_ERROR,
                    }
                },
            ),
        )
        .route(
            "/swallow-bad-request",
            // A handler that consumes the rejection and answers a business 400
            // of its own: same status, but a different response, so it must
            // carry no request_body label.
            post(
                |result: std::result::Result<JsonProbe, HttpJsonRejection>| async move {
                    match result {
                        Ok(_) => (StatusCode::OK, axum::Json(serde_json::Value::Null)),
                        Err(_) => bad_request("business validation failed"),
                    }
                },
            ),
        )
        .route(
            "/swallow-conflict",
            // A handler that drops the rejection and answers a business 409:
            // the review's example of a different 4xx in the same request,
            // which must not inherit the rejection's label.
            post(
                |result: std::result::Result<JsonProbe, HttpJsonRejection>| async move {
                    match result {
                        Ok(_) => (StatusCode::OK, axum::Json(serde_json::Value::Null)),
                        Err(_) => http_error(
                            StatusCode::CONFLICT,
                            HttpErrorEnvelope::new("conflict", "business conflict"),
                        ),
                    }
                },
            ),
        )
        .route(
            "/bad-request",
            get(|| async { bad_request("business validation failed") }),
        )
        .route("/ok", get(|| async { StatusCode::OK }))
        .route(
            "/boom",
            get(|| async {
                http_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    HttpErrorEnvelope::new("runtime_invariant_violation", "boom"),
                )
            }),
        );
    let app = super::apply_http_layers(
        Router::new().nest("/api", api),
        &ApiCorsConfigFile::default(),
    );

    let capture = CaptureSubscriber::default();
    let _guard = tracing::subscriber::set_default(capture.clone());

    let json_to = |uri: &str, body: Body| {
        Request::post(uri)
            .header("authorization", "Bearer SECRET_BEARER_1")
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(body)
            .unwrap()
    };
    let json = |body: Body| json_to("/api/json/SECRET_ITEM_SEG?token=SECRET_QUERY_1", body);

    async fn send(app: &Router, request: Request<Body>) -> (StatusCode, String, String) {
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let request_id = response
            .headers()
            .get("x-request-id")
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let body = String::from_utf8(
            to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        (status, body, request_id)
    }

    let event_for = |request_id: &str| {
        let events = holon_http_events(&capture);
        let matches: Vec<_> = events
            .iter()
            .filter(|event| event.request_id() == Some(request_id))
            .collect();
        assert_eq!(
            matches.len(),
            1,
            "exactly one response event per request, got: {matches:#?}"
        );
        matches[0].clone()
    };

    // 1. Malformed JSON: ordinary INFO picks up the static label; the handler
    //    never runs, so no business write happens.
    let (status, body, req_1) =
        send(&app, json(Body::from(r#"{"text":"SECRET_PROMPT_BODY","#))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains(r#""code":"invalid_json""#), "{body}");
    assert!(body.contains(r#""retryable":false"#), "{body}");
    let event = event_for(&req_1);
    assert_eq!(event.level, tracing::Level::INFO);
    assert_eq!(event.fields["message"], "HTTP response");
    assert_eq!(event.fields["status"], "400");
    assert_request_body_label(&event, "invalid_json");

    // 2. Slow upload that times out: the slow WARN carries the label too.
    let (status, body, req_2) = send(
        &app,
        json(slow_failing_body(std::time::Duration::from_millis(2_100))),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body.contains(r#""code":"request_body_read_failed""#),
        "{body}"
    );
    assert!(!body.contains("retryable"), "{body}");
    let event = event_for(&req_2);
    assert_eq!(event.level, tracing::Level::WARN);
    assert_eq!(event.fields["message"], "slow or large HTTP response");
    assert!(
        event.fields["elapsed_ms"].parse::<u64>().unwrap() >= 2_000,
        "{event:?}"
    );
    assert_request_body_label(&event, "request_body_read_failed");

    // 3. Actually over the 2 MiB limit: 413 with the too-large label.
    let (status, body, req_3) = send(&app, json(Body::from(vec![b' '; 2 * 1024 * 1024 + 1]))).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert!(
        body.contains(r#""code":"request_body_too_large""#),
        "{body}"
    );
    let event = event_for(&req_3);
    assert_eq!(event.level, tracing::Level::INFO);
    assert_request_body_label(&event, "request_body_too_large");

    // 4. Missing JSON media type: 415 with its own label.
    let request = Request::post("/api/json/SECRET_ITEM_SEG")
        .body(Body::from("{}"))
        .unwrap();
    let (status, body, req_4) = send(&app, request).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert!(
        body.contains(r#""code":"missing_json_content_type""#),
        "{body}"
    );
    let event = event_for(&req_4);
    assert_request_body_label(&event, "missing_json_content_type");

    // 5. Unrelated business 400 right after a rejection: no label leaks across
    //    requests.
    let (status, _, req_5) = send(&app, get_request("/api/bad-request")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let event = event_for(&req_5);
    assert_eq!(event.level, tracing::Level::INFO);
    assert_eq!(event.fields["status"], "400");
    assert_no_request_body_label(&event);

    // 6. Success is untouched.
    let (status, _, req_6) = send(&app, get_request("/api/ok")).await;
    assert_eq!(status, StatusCode::OK);
    let event = event_for(&req_6);
    assert_eq!(event.level, tracing::Level::INFO);
    assert_no_request_body_label(&event);

    // 7. The 5xx contract stays a single ERROR with server metadata fallback
    //    and never a request_body stage.
    let (status, _, req_7) = send(&app, get_request("/api/boom")).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let event = event_for(&req_7);
    assert_eq!(event.level, tracing::Level::ERROR);
    assert_eq!(event.fields["message"], "HTTP 5xx response");
    assert_eq!(event.fields["stage"], "handler");
    assert_eq!(event.fields["reason_code"], "runtime_invariant_violation");

    // 8. A handler that turns a rejection into a 5xx: one ERROR, no label.
    let (status, _, req_8) = send(&app, json_to("/api/swallow", Body::from("{"))).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let event = event_for(&req_8);
    assert_eq!(event.level, tracing::Level::ERROR);
    assert_eq!(event.fields["message"], "HTTP 5xx response");
    assert_eq!(event.fields["stage"], "unknown");
    assert_eq!(event.fields["reason_code"], "unclassified_server_error");

    // 9. A valid body reaches the handler exactly once and stays unlabeled.
    let (status, body, req_9) = send(&app, json(Body::from(r#"{"count":2}"#))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "count=2");
    assert_no_request_body_label(&event_for(&req_9));
    assert_eq!(business_writes.load(Ordering::SeqCst), 1);

    // 10. Concurrent rejection + business 400 keep per-request labels apart.
    //     A wrong field type keeps Axum's 422 and shares the `invalid_json`
    //     label with syntax errors; the neighboring business 400 stays bare.
    let (rejected, business) = tokio::join!(
        send(&app, json(Body::from(r#"{"count":"many"}"#))),
        send(&app, get_request("/api/bad-request"))
    );
    assert_eq!(rejected.0, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        rejected.1.contains(r#""code":"invalid_json""#),
        "{rejected:?}"
    );
    assert_eq!(business.0, StatusCode::BAD_REQUEST);
    assert_request_body_label(&event_for(&rejected.2), "invalid_json");
    assert_no_request_body_label(&event_for(&business.2));
    assert_eq!(business_writes.load(Ordering::SeqCst), 1);

    // 11. A handler that swallows the rejection and answers a business 400 of
    //     its own: the same status as the rejection, but a different response,
    //     so no request_body label.
    let (status, body, req_11) =
        send(&app, json_to("/api/swallow-bad-request", Body::from("{"))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body.contains(r#""code":"bad_request""#) && !body.contains("invalid_json"),
        "{body}"
    );
    let event = event_for(&req_11);
    assert_eq!(event.level, tracing::Level::INFO);
    assert_no_request_body_label(&event);
    assert_eq!(business_writes.load(Ordering::SeqCst), 1);

    // 12. The review's example: a business 409 built after the rejection was
    //     dropped. Only the rejection response itself carries the label, so
    //     any other final 4xx in that request stays bare.
    let (status, body, req_12) =
        send(&app, json_to("/api/swallow-conflict", Body::from("{"))).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body.contains(r#""code":"conflict""#) && !body.contains("invalid_json"),
        "{body}"
    );
    let event = event_for(&req_12);
    assert_eq!(event.level, tracing::Level::INFO);
    assert_no_request_body_label(&event);
    assert_eq!(business_writes.load(Ordering::SeqCst), 1);

    // Exactly one event per request: 13 requests, 13 events.
    let events = holon_http_events(&capture);
    assert_eq!(events.len(), 13, "{events:#?}");
    assert_eq!(
        events
            .iter()
            .filter(|event| event.level == tracing::Level::ERROR)
            .count(),
        2
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event.level == tracing::Level::WARN)
            .count(),
        1
    );

    let serialized_all = format!("{events:?}");
    for forbidden in [
        "SECRET_PROMPT_BODY",
        "SECRET_BODY_ERROR_DETAIL",
        "SECRET_QUERY_1",
        "SECRET_BEARER_1",
        "SECRET_ITEM_SEG",
    ] {
        assert!(
            !serialized_all.contains(forbidden),
            "response log leaked sensitive sample {forbidden}: {serialized_all}"
        );
    }
}

#[tokio::test]
async fn rejection_without_response_scope_does_not_panic() {
    // `extract_json` outside the response layer needs no request-scoped slot:
    // the label travels with the rejection response itself.
    let request = Request::post("/probe")
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(Body::from("{"))
        .unwrap();
    let rejection = crate::error::extract_json::<serde_json::Value, ()>(request, &())
        .await
        .expect_err("request must be rejected");
    assert_eq!(rejection.status(), StatusCode::BAD_REQUEST);
    let response = axum::response::IntoResponse::into_response(rejection);
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}
