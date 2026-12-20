use super::*;
use decision_core::DecisionProvider;
use serde_json::json;
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    net::TcpListener,
    thread,
};

fn request(metadata: BTreeMap<String, String>) -> DecisionRequest<Value, Value> {
    DecisionRequest {
        request_id: "req-1".into(),
        input: json!({"text": "hello"}),
        candidates: vec![json!({"id": "a"}), json!({"id": "b"})],
        schema: "choose one".into(),
        schema_version: "1".into(),
        metadata,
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

fn auth_test_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
    let address = listener.local_addr().expect("address");
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("connection");
        let mut request = [0_u8; 4096];
        let length = stream.read(&mut request).expect("request");
        let request = String::from_utf8_lossy(&request[..length]).to_ascii_lowercase();
        let response: &[u8] = if request.contains("authorization: bearer secret") {
            b"HTTP/1.1 200 OK\r\nContent-Length: 86\r\nConnection: close\r\n\r\n{\"model\":\"gpt-6-luna\",\"answers\":{\"decision\":{\"type\":\"choice\",\"choice\":\"candidate_1\"}}}"
        } else {
            b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 7\r\nConnection: close\r\n\r\nmissing"
        };
        stream.write_all(response).expect("response");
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
fn normalizes_endpoint() {
    assert_eq!(
        normalize_endpoint("https://api.openai.com"),
        "https://api.openai.com/v1/decisions"
    );
    assert_eq!(
        normalize_endpoint("http://localhost:8000/v1"),
        "http://localhost:8000/v1/decisions"
    );
    assert_eq!(
        normalize_endpoint("http://localhost:8000/v1/decisions"),
        "http://localhost:8000/v1/decisions"
    );
}

#[test]
fn redacts_api_key() {
    let debug = format!(
        "{:?}",
        OpenAiDecisionsConfig::default_api().with_api_key("secret")
    );
    assert!(!debug.contains("secret"));
    assert!(debug.contains("<redacted>"));
}

#[test]
fn builds_decisions_request_with_choice_predicate_and_score_questions() {
    for (case, question_type) in [
        ("case=choice", None),
        ("case=predicate", Some("predicate")),
        ("case=score", Some("score")),
    ] {
        let metadata = match question_type {
            Some(question_type) => BTreeMap::from([(
                "openai_decisions.question_type".to_string(),
                question_type.to_string(),
            )]),
            None => BTreeMap::new(),
        };
        let body = build_request_body("gpt-6-luna", &request(metadata)).unwrap();
        assert_eq!(
            body["questions"]["decision"]["type"],
            question_type.unwrap_or("choice"),
            "{case}"
        );
        if question_type.is_none() {
            assert_eq!(body["model"], "gpt-6-luna");
            assert_eq!(
                body["questions"]["decision"]["criteria"]["candidate_0"]["id"],
                "a"
            );
        }
    }
}

#[test]
fn maps_choice_and_preserves_probabilities() {
    let response = map_response(
        &request(BTreeMap::new()),
        &json!({
            "model": "gpt-6-luna",
            "answers": {
                "decision": {
                    "type": "choice",
                    "choice": "candidate_1",
                    "probabilities": {"candidate_0": 0.2, "candidate_1": 0.8},
                    "confidence": 0.8
                }
            }
        }),
        Duration::from_millis(4),
    )
    .unwrap();
    assert!(matches!(
        &response.outcome,
        DecisionOutcome::Select { value } if value == &json!({"id": "b"})
    ));
    assert_eq!(response.confidence, Some(0.8));
    assert_eq!(
        response.evidence[0].metadata["probabilities"],
        r#"{"candidate_0":0.2,"candidate_1":0.8}"#
    );
}

#[test]
fn rejects_unknown_choice_candidate() {
    let error = map_response(
        &request(BTreeMap::new()),
        &json!({"answers": {"decision": {
            "type": "choice", "choice": "candidate_2"
        }}}),
        Duration::ZERO,
    )
    .unwrap_err();
    assert!(matches!(
        error,
        DecisionError::InvalidResponse(message) if message.contains("candidate_2")
    ));
}

#[test]
fn maps_predicate_and_score() {
    let predicate = map_response(
        &request(BTreeMap::new()),
        &json!({"answers": {"decision": {
            "type": "predicate", "predicate": true, "confidence": 0.9
        }}}),
        Duration::ZERO,
    )
    .unwrap();
    assert!(matches!(
        &predicate.outcome,
        DecisionOutcome::Select { value } if value == &json!(true)
    ));

    let score = map_response(
        &request(BTreeMap::new()),
        &json!({"answers": {"decision": {
            "type": "score", "score": 0.75, "confidence": 0.7
        }}}),
        Duration::ZERO,
    )
    .unwrap();
    assert!(matches!(
        &score.outcome,
        DecisionOutcome::Select { value } if value == &json!(0.75)
    ));
}

#[test]
fn rejects_unknown_answer_type() {
    let error = map_response(
        &request(BTreeMap::new()),
        &json!({"answers": {"decision": {"type": "other"}}}),
        Duration::ZERO,
    )
    .unwrap_err();
    assert!(matches!(error, DecisionError::InvalidResponse(_)));
}

#[tokio::test]
async fn sends_bearer_auth_and_maps_successful_response() {
    let provider = OpenAiDecisionsProvider::new(
        OpenAiDecisionsConfig::new(auth_test_server(), "gpt-6-luna").with_api_key("secret"),
    )
    .expect("provider");
    let response = provider
        .decide(request(BTreeMap::new()), DecisionContext::new())
        .await
        .expect("decision");
    assert!(matches!(
        response.outcome,
        DecisionOutcome::Select { value } if value == json!({"id": "b"})
    ));
}

#[tokio::test]
async fn contract_classifies_http_and_decode_errors() {
    for (case, raw, expect_decode) in [
        (
            "case=http-status",
            b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 7\r\nConnection: close\r\n\r\ninvalid"
                .as_slice(),
            false,
        ),
        (
            "case=decode",
            b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nnot json".as_slice(),
            true,
        ),
    ] {
        let endpoint = test_server(Some(raw), Duration::ZERO);
        let provider = OpenAiDecisionsProvider::new(OpenAiDecisionsConfig::new(endpoint, "test"))
            .expect("provider");
        let result = provider
            .decide(
                request(BTreeMap::new()),
                DecisionContext::with_timeout(Duration::from_secs(1)),
            )
            .await;
        if expect_decode {
            assert!(
                matches!(result, Err(DecisionError::Serialization(_))),
                "{case}"
            );
        } else {
            assert!(
                matches!(result, Err(DecisionError::Provider(message)) if message.contains("401")),
                "{case}"
            );
        }
    }
}

#[tokio::test]
async fn rejects_oversized_request_before_http_call() {
    let provider = OpenAiDecisionsProvider::new(
        OpenAiDecisionsConfig::new("http://127.0.0.1:1", "test").with_max_request_bytes(1),
    )
    .expect("provider");
    let result = provider
        .decide(request(BTreeMap::new()), DecisionContext::new())
        .await;
    assert!(matches!(result, Err(DecisionError::ResourceExhausted(_))));
}

#[tokio::test]
async fn rejects_response_exceeding_content_length_limit() {
    let endpoint = test_server(
        Some(b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\n123456"),
        Duration::ZERO,
    );
    let provider = OpenAiDecisionsProvider::new(
        OpenAiDecisionsConfig::new(endpoint, "test").with_max_response_bytes(5),
    )
    .expect("provider");
    let result = provider
        .decide(request(BTreeMap::new()), DecisionContext::new())
        .await;
    assert!(matches!(result, Err(DecisionError::ResourceExhausted(_))));
}

#[tokio::test]
async fn rejects_response_exceeding_incremental_limit_without_content_length() {
    let endpoint = test_server(
        Some(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n123456"),
        Duration::ZERO,
    );
    let provider = OpenAiDecisionsProvider::new(
        OpenAiDecisionsConfig::new(endpoint, "test").with_max_response_bytes(5),
    )
    .expect("provider");
    let result = provider
        .decide(request(BTreeMap::new()), DecisionContext::new())
        .await;
    assert!(matches!(result, Err(DecisionError::ResourceExhausted(_))));
}

#[tokio::test]
async fn propagates_cancellation_and_configured_timeout_to_http_request() {
    let provider = OpenAiDecisionsProvider::new(
        OpenAiDecisionsConfig::new(test_server(None, Duration::from_millis(250)), "test")
            .with_timeout(Duration::from_secs(2)),
    )
    .expect("provider");
    let context = DecisionContext::new();
    let cancellation = context.cancellation_token();
    let task = tokio::spawn({
        let provider = provider.clone();
        let context = context.clone();
        async move { provider.decide(request(BTreeMap::new()), context).await }
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    cancellation.cancel();
    assert!(matches!(
        task.await.expect("cancel task"),
        Err(DecisionError::Cancelled)
    ));

    let provider = OpenAiDecisionsProvider::new(
        OpenAiDecisionsConfig::new(test_server(None, Duration::from_millis(250)), "test")
            .with_timeout(Duration::from_millis(30)),
    )
    .expect("provider");
    let result = provider
        .decide(request(BTreeMap::new()), DecisionContext::new())
        .await;
    assert!(matches!(result, Err(DecisionError::DeadlineExceeded)));
}

#[tokio::test]
async fn classifies_body_read_timeout_as_deadline_exceeded() {
    let endpoint = drip_test_server(
        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n",
        &[b"{}"],
        Duration::from_millis(400),
    );
    let provider = OpenAiDecisionsProvider::new(
        OpenAiDecisionsConfig::new(endpoint, "test").with_timeout(Duration::from_millis(100)),
    )
    .expect("provider");
    let result = provider
        .decide(request(BTreeMap::new()), DecisionContext::new())
        .await;
    assert!(matches!(result, Err(DecisionError::DeadlineExceeded)));
}

#[tokio::test]
async fn deadline_expiring_during_bounded_body_read_is_not_reported_as_success() {
    let endpoint = drip_test_server(
        b"HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\n",
        &[b"{}", b"{}", b"{}", b"{}"],
        Duration::from_millis(8),
    );
    let provider = OpenAiDecisionsProvider::new(
        OpenAiDecisionsConfig::new(endpoint, "test").with_timeout(Duration::from_secs(5)),
    )
    .expect("provider");
    let result = provider
        .decide(
            request(BTreeMap::new()),
            DecisionContext::with_timeout(Duration::from_millis(20)),
        )
        .await;
    assert!(matches!(result, Err(DecisionError::DeadlineExceeded)));
}
