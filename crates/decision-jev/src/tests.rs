use super::*;
use decision_core::DecisionProvider;
use std::{
    io::{Read, Write},
    net::TcpListener,
    thread,
};

fn test_server(response: Option<&'static [u8]>, delay: Duration) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
    let address = listener.local_addr().expect("address");
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("connection");
        let mut request = [0_u8; 1024];
        let _ = stream.read(&mut request);
        thread::sleep(delay);
        if let Some(response) = response {
            stream.write_all(response).expect("response");
        }
    });
    format!("http://{address}")
}

fn drip_test_server(
    head: &'static [u8],
    chunks: &'static [&'static [u8]],
    gap: Duration,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
    let address = listener.local_addr().expect("address");
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("connection");
        let mut request = [0_u8; 1024];
        let _ = stream.read(&mut request);
        stream.write_all(head).expect("head");
        for chunk in chunks {
            thread::sleep(gap);
            stream.write_all(chunk).expect("chunk");
        }
    });
    format!("http://{address}")
}

fn request() -> DecisionRequest<Value, Value> {
    DecisionRequest {
        request_id: "req-1".into(),
        input: serde_json::json!({"text":"hello"}),
        candidates: vec![serde_json::json!("greeting")],
        schema: "classification".into(),
        schema_version: "1".into(),
        metadata: BTreeMap::new(),
        deadline_ms: None,
    }
}

#[test]
fn maps_choice_to_select_with_selected_confidence() {
    let result = map_response(
        JevResponse {
            answers: BTreeMap::from([(
                "decision".into(),
                JevAnswer::Choice {
                    choice: "candidate_0".into(),
                    probabilities: BTreeMap::from([
                        ("candidate_0".into(), 0.4),
                        ("candidate_1".into(), 0.6),
                    ]),
                },
            )]),
            provider_metadata: None,
        },
        &request(),
        Duration::from_millis(4),
    )
    .expect("mapping");
    assert!(matches!(
        &result.outcome,
        DecisionOutcome::Select { value } if value == &serde_json::json!("greeting")
    ));
    // confidence is the selected candidate's probability, not the maximum.
    assert_eq!(result.confidence, Some(0.4));
    assert_eq!(result.provenance.provider, "jev");
}

#[test]
fn redacts_api_key_in_debug_output() {
    let debug = format!(
        "{:?}",
        JevConfig::new("https://example.test").with_api_key("secret")
    );
    assert!(!debug.contains("secret"));
    assert!(debug.contains("<redacted>"));
}

#[test]
fn maps_noul_to_abstain() {
    let result = map_response(
        JevResponse {
            answers: BTreeMap::from([("decision".into(), JevAnswer::Boolean { probability: 0.1 })]),
            provider_metadata: None,
        },
        &request(),
        Duration::ZERO,
    )
    .expect("mapping");
    assert!(matches!(
        result.outcome,
        DecisionOutcome::Abstain { ref reason } if reason.contains("boolean")
    ));
}

#[test]
fn builds_vercel_evaluation_request() {
    let request = request();
    let wire = JevRequest::from_request(&request, "jev-latest").expect("request");
    assert_eq!(wire.model, "jev-latest");
    assert_eq!(wire.questions["decision"].question_type, "choice");
    assert_eq!(
        wire.questions["decision"].criteria["candidate_0"],
        serde_json::json!("\"greeting\"")
    );
}

#[tokio::test]
async fn contract_classifies_http_and_decode_errors() {
    let endpoint = test_server(
            Some(
                b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 7\r\nConnection: close\r\n\r\nfailure",
            ),
            Duration::ZERO,
        );
    let provider = JevProvider::new(JevConfig::new(endpoint)).expect("provider");
    let error = provider
        .decide(
            request(),
            DecisionContext::with_timeout(Duration::from_secs(1)),
        )
        .await
        .expect_err("http error");
    assert!(matches!(
        error,
        DecisionError::Provider(message) if message.contains("503")
    ));

    let endpoint = test_server(
        Some(b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nnot json"),
        Duration::ZERO,
    );
    let provider = JevProvider::new(JevConfig::new(endpoint)).expect("provider");
    let error = provider
        .decide(
            request(),
            DecisionContext::with_timeout(Duration::from_secs(1)),
        )
        .await
        .expect_err("decode error");
    assert!(matches!(error, DecisionError::Serialization(_)));
}

#[ignore = "requires a live Jev/Vercel endpoint and credentials"]
#[tokio::test]
async fn calls_jev_through_vercel_gateway() {
    let Some(api_key) = std::env::var("HOLON_LIVE_DECISION_JEV_VERCEL_API_KEY")
        .or_else(|_| std::env::var("AI_GATEWAY_API_KEY"))
        .ok()
        .filter(|value| !value.trim().is_empty())
    else {
        eprintln!(
            "skipping live decision-jev test: HOLON_LIVE_DECISION_JEV_VERCEL_API_KEY or \
                 AI_GATEWAY_API_KEY is not configured"
        );
        return;
    };
    let provider = JevProvider::new(JevConfig::vercel_gateway(api_key)).expect("provider");
    let result = provider
        .decide(request(), DecisionContext::default())
        .await
        .expect("Jev response");
    assert!(matches!(result.outcome, DecisionOutcome::Select { .. }));
}

#[tokio::test]
async fn rejects_oversized_request_before_http_call() {
    let provider = JevProvider::new(JevConfig::new("http://127.0.0.1:1").with_max_request_bytes(1))
        .expect("provider");
    let result = provider.decide(request(), DecisionContext::new()).await;
    assert!(matches!(result, Err(DecisionError::ResourceExhausted(_))));
}

#[tokio::test]
async fn rejects_response_exceeding_content_length_limit() {
    let endpoint = test_server(
        Some(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\n123456"),
        Duration::ZERO,
    );
    let provider =
        JevProvider::new(JevConfig::new(endpoint).with_max_response_bytes(5)).expect("provider");
    let result = provider.decide(request(), DecisionContext::new()).await;
    assert!(matches!(result, Err(DecisionError::ResourceExhausted(_))));
}

#[tokio::test]
async fn rejects_response_exceeding_incremental_limit_without_content_length() {
    let endpoint = test_server(
        Some(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n123456"),
        Duration::ZERO,
    );
    let provider =
        JevProvider::new(JevConfig::new(endpoint).with_max_response_bytes(5)).expect("provider");
    let result = provider.decide(request(), DecisionContext::new()).await;
    assert!(matches!(result, Err(DecisionError::ResourceExhausted(_))));
}

#[tokio::test]
async fn propagates_cancellation_and_deadline_to_http_request() {
    let provider = JevProvider::new(
        JevConfig::new(test_server(None, Duration::from_millis(250)))
            .with_timeout(Duration::from_secs(2)),
    )
    .expect("provider");
    let context = DecisionContext::new();
    let cancellation = context.cancellation_token();
    let task = tokio::spawn({
        let provider = provider.clone();
        let context = context.clone();
        async move { provider.decide(request(), context).await }
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    cancellation.cancel();
    assert!(matches!(
        task.await.expect("cancel task"),
        Err(DecisionError::Cancelled)
    ));

    let provider = JevProvider::new(
        JevConfig::new(test_server(None, Duration::from_millis(250)))
            .with_timeout(Duration::from_secs(2)),
    )
    .expect("provider");
    let result = provider
        .decide(
            request(),
            DecisionContext::with_timeout(Duration::from_millis(30)),
        )
        .await;
    assert!(matches!(result, Err(DecisionError::DeadlineExceeded)));
}

#[tokio::test]
async fn classifies_body_read_timeout_as_deadline_exceeded() {
    let endpoint = drip_test_server(
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n",
        &[b"xx"],
        Duration::from_millis(400),
    );
    let provider =
        JevProvider::new(JevConfig::new(endpoint).with_timeout(Duration::from_millis(100)))
            .expect("provider");
    let result = provider.decide(request(), DecisionContext::new()).await;
    assert!(matches!(result, Err(DecisionError::DeadlineExceeded)));
}

#[tokio::test]
async fn deadline_expiring_during_bounded_body_read_is_not_reported_as_success() {
    let endpoint = drip_test_server(
        b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\n",
        &[b"xx", b"xx", b"xx", b"xx"],
        Duration::from_millis(8),
    );
    let provider = JevProvider::new(JevConfig::new(endpoint).with_timeout(Duration::from_secs(5)))
        .expect("provider");
    let result = provider
        .decide(
            request(),
            DecisionContext::with_timeout(Duration::from_millis(20)),
        )
        .await;
    assert!(matches!(result, Err(DecisionError::DeadlineExceeded)));
}
