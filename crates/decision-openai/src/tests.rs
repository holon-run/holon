use super::*;
use decision_core::{DecisionContext, DecisionProvider};
use std::{
    io::{Read, Write},
    net::TcpListener,
    thread,
};

fn request() -> DecisionRequest<Value, Value> {
    DecisionRequest {
        request_id: "req-1".into(),
        input: serde_json::json!({"text":"hello"}),
        candidates: vec![serde_json::json!("greeting")],
        schema: "classification".into(),
        schema_version: "1".into(),
        metadata: Default::default(),
        deadline_ms: None,
    }
}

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

#[test]
fn endpoint_normalization_supports_local_servers() {
    assert_eq!(
        normalize_endpoint("http://localhost:11434"),
        "http://localhost:11434/v1/chat/completions"
    );
    assert_eq!(
        normalize_endpoint("http://localhost:8000/v1/chat/completions"),
        "http://localhost:8000/v1/chat/completions"
    );
    assert_eq!(
        normalize_endpoint("http://localhost:8000/v1"),
        "http://localhost:8000/v1/chat/completions"
    );
}

#[test]
fn redacts_api_key_in_debug_output() {
    let debug = format!(
        "{:?}",
        OpenAiConfig::new("https://example.test", "model").with_api_key("secret")
    );
    assert!(!debug.contains("secret"));
    assert!(debug.contains("<redacted>"));
}

#[test]
fn content_parser_rejects_empty_choices_and_extracts_json_envelope() {
    let error = parse_content(r#"{"choices":[]}"#).expect_err("must fail");
    assert!(matches!(error, DecisionError::InvalidResponse(_)));

    let body = r#"{"choices":[{"message":{"content":"{\"schema_version\":\"1\"}"}}]}"#;
    assert_eq!(
        parse_content(body).expect("content"),
        r#"{"schema_version":"1"}"#
    );
}

#[tokio::test]
async fn contract_classifies_http_and_decode_errors() {
    let endpoint = test_server(
            Some(
                b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 7\r\nConnection: close\r\n\r\nlimited",
            ),
            Duration::ZERO,
        );
    let provider = OpenAiProvider::new(OpenAiConfig::new(endpoint, "test")).expect("provider");
    let error = provider
        .decide(
            request(),
            DecisionContext::with_timeout(Duration::from_secs(1)),
        )
        .await
        .expect_err("http error");
    assert!(matches!(
        error,
        DecisionError::Provider(message) if message.contains("429")
    ));

    let endpoint = test_server(
            Some(
                b"HTTP/1.1 200 OK\r\nContent-Length: 48\r\nConnection: close\r\n\r\n{\"choices\":[{\"message\":{\"content\":\"not json\"}}]}",
            ),
            Duration::ZERO,
        );
    let provider = OpenAiProvider::new(OpenAiConfig::new(endpoint, "test")).expect("provider");
    let error = provider
        .decide(
            request(),
            DecisionContext::with_timeout(Duration::from_secs(1)),
        )
        .await
        .expect_err("decode error");
    assert!(matches!(error, DecisionError::Serialization(_)));
}

#[tokio::test]
async fn rejects_oversized_request_before_http_call() {
    let provider = OpenAiProvider::new(
        OpenAiConfig::new("http://127.0.0.1:1", "test").with_max_request_bytes(1),
    )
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
        OpenAiProvider::new(OpenAiConfig::new(endpoint, "test").with_max_response_bytes(5))
            .expect("provider");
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
        OpenAiProvider::new(OpenAiConfig::new(endpoint, "test").with_max_response_bytes(5))
            .expect("provider");
    let result = provider.decide(request(), DecisionContext::new()).await;
    assert!(matches!(result, Err(DecisionError::ResourceExhausted(_))));
}

#[tokio::test]
async fn propagates_cancellation_and_deadline_to_http_request() {
    let provider = OpenAiProvider::new(
        OpenAiConfig::new(test_server(None, Duration::from_millis(250)), "test")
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

    let provider = OpenAiProvider::new(
        OpenAiConfig::new(test_server(None, Duration::from_millis(250)), "test")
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
    let provider = OpenAiProvider::new(
        OpenAiConfig::new(endpoint, "test").with_timeout(Duration::from_millis(100)),
    )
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
    let provider = OpenAiProvider::new(
        OpenAiConfig::new(endpoint, "test").with_timeout(Duration::from_secs(5)),
    )
    .expect("provider");
    let result = provider
        .decide(
            request(),
            DecisionContext::with_timeout(Duration::from_millis(20)),
        )
        .await;
    assert!(matches!(result, Err(DecisionError::DeadlineExceeded)));
}
