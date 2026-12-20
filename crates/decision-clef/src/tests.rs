use super::*;
use decision_core::DecisionProvider;
use std::{
    io::{Read, Write},
    net::TcpListener,
    thread,
};

fn request(question_type: Option<&str>) -> DecisionRequest<Value, Value> {
    let mut metadata = BTreeMap::new();
    if let Some(question_type) = question_type {
        metadata.insert(QUESTION_TYPE_METADATA.into(), question_type.into());
    }
    DecisionRequest {
        request_id: "req-1".into(),
        input: serde_json::json!({"text": "hello"}),
        candidates: vec![serde_json::json!("billing"), serde_json::json!("technical")],
        schema: "Which team?".into(),
        schema_version: "1".into(),
        metadata,
        deadline_ms: None,
    }
}

fn response(answer: Value) -> ClefResponse {
    ClefResponse {
        answers: BTreeMap::from([("decision".into(), answer)]),
        provider_metadata: None,
        result: None,
    }
}

fn test_server(response: &'static [u8], delay: Duration, require_auth: bool) -> String {
    raw_test_server("200 OK", response, delay, require_auth)
}

fn raw_test_server(
    status: &'static str,
    response: &'static [u8],
    delay: Duration,
    require_auth: bool,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
    let address = listener.local_addr().expect("address");
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("connection");
        let mut request = [0_u8; 4096];
        let length = stream.read(&mut request).expect("read request");
        let request = String::from_utf8_lossy(&request[..length]);
        if require_auth {
            assert!(request
                .to_ascii_lowercase()
                .contains("authorization: bearer test-token"));
        }
        assert!(request.contains("\"model\":\"clef\""));
        thread::sleep(delay);
        let header = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n",
                response.len()
            );
        stream.write_all(header.as_bytes()).expect("write header");
        stream.write_all(response).expect("write response");
    });
    format!("http://{address}")
}

#[test]
fn builds_choice_score_and_noul_questions() {
    let choice = build_request_body("clef", &request(None)).expect("choice body");
    assert_eq!(choice["questions"]["decision"]["type"], "choice");
    assert_eq!(
        choice["questions"]["decision"]["criteria"]["candidate_0"],
        "billing"
    );

    let score_request = request(Some("score"));
    let score = build_request_body("clef", &score_request).expect("score body");
    assert_eq!(score["questions"]["decision"]["type"], "score");
    assert_eq!(score["questions"]["decision"]["criteria"][1], "technical");

    let noul_request = request(Some("noul"));
    let noul = build_request_body("clef", &noul_request).expect("noul body");
    assert_eq!(noul["questions"]["decision"]["type"], "noul");
    assert!(noul["questions"]["decision"].get("criteria").is_none());
}

#[test]
fn maps_choice_and_result_envelope() {
    let mut wire = response(serde_json::json!({
        "choice": "candidate_1",
        "probabilities": {"candidate_1": 0.8},
        "confidence": 0.8
    }));
    let mapped = map_response(&wire, &request(None), "clef", Duration::from_millis(4))
        .expect("choice response");
    assert!(matches!(
        mapped.outcome,
        DecisionOutcome::Select { value } if value == serde_json::json!("technical")
    ));
    assert_eq!(mapped.provenance.provider, "cloudflare-clef");
    assert_eq!(mapped.provenance.model.as_deref(), Some("clef"));

    wire = ClefResponse {
        answers: BTreeMap::new(),
        provider_metadata: None,
        result: Some(Box::new(response(serde_json::json!({
            "choice": "billing"
        })))),
    };
    let mapped =
        map_response(&wire, &request(None), "clef", Duration::ZERO).expect("enveloped response");
    assert!(matches!(
        mapped.outcome,
        DecisionOutcome::Select { value } if value == serde_json::json!("billing")
    ));
}

#[test]
fn maps_noul_and_score_with_confidence_validation() {
    let mapped = map_response(
        &response(serde_json::json!({"noul": 0.9})),
        &request(Some("noul")),
        "clef-flash",
        Duration::ZERO,
    )
    .expect("noul response");
    assert!(matches!(
        mapped.outcome,
        DecisionOutcome::Select { value } if value == serde_json::json!(true)
    ));
    assert_eq!(mapped.confidence, Some(0.9));

    let mapped = map_response(
        &response(serde_json::json!({"score": 2.5, "confidence": 0.75})),
        &request(Some("score")),
        "clef",
        Duration::ZERO,
    )
    .expect("score response");
    assert!(matches!(
        mapped.outcome,
        DecisionOutcome::Select { value } if value == serde_json::json!(2.5)
    ));
    assert_eq!(mapped.confidence, Some(0.75));

    let error = map_response(
        &response(serde_json::json!({"noul": 1.5})),
        &request(Some("noul")),
        "clef",
        Duration::ZERO,
    )
    .expect_err("invalid probability");
    assert!(
        matches!(error, DecisionError::InvalidResponse(message) if message.contains("between 0 and 1"))
    );
}

#[test]
fn preserves_f64_score_and_noul_threshold_precision() {
    let score = 0.1_f64;
    let mapped = map_response(
        &response(serde_json::json!({"score": score})),
        &request(Some("score")),
        "clef",
        Duration::ZERO,
    )
    .expect("score response");
    assert!(matches!(
        mapped.outcome,
        DecisionOutcome::Select { value } if value.as_f64() == Some(score)
    ));
    assert!(mapped.evidence[0].summary.contains("0.1"));

    let mapped = map_response(
        &response(serde_json::json!({"noul": 0.49999999})),
        &request(Some("noul")),
        "clef-flash",
        Duration::ZERO,
    )
    .expect("noul response");
    assert!(matches!(
        mapped.outcome,
        DecisionOutcome::Select { value } if value == serde_json::json!(false)
    ));
}

#[tokio::test]
async fn sends_bearer_request_and_maps_response() {
    let endpoint = test_server(
        br#"{"answers":{"decision":{"choice":"candidate_0","confidence":0.9}}}"#,
        Duration::ZERO,
        true,
    );
    let provider = ClefProvider::new(
        ClefConfig::new(endpoint, DEFAULT_MODEL)
            .with_api_key("test-token")
            .with_timeout(Duration::from_secs(1)),
    )
    .expect("provider");
    let response = provider
        .decide(
            request(None),
            DecisionContext::with_timeout(Duration::from_secs(1)),
        )
        .await
        .expect("decision");
    assert!(matches!(
        response.outcome,
        DecisionOutcome::Select { value } if value == serde_json::json!("billing")
    ));
}

#[tokio::test]
async fn contract_classifies_http_and_decode_errors() {
    let endpoint = raw_test_server(
        "502 Bad Gateway",
        br#"upstream failure"#,
        Duration::ZERO,
        false,
    );
    let provider = ClefProvider::new(ClefConfig::new(endpoint, DEFAULT_MODEL)).expect("provider");
    let error = provider
        .decide(
            request(None),
            DecisionContext::with_timeout(Duration::from_secs(1)),
        )
        .await
        .expect_err("http error");
    assert!(matches!(error, DecisionError::Provider(message) if message.contains("502")));

    let endpoint = test_server(br#"not json"#, Duration::ZERO, false);
    let provider = ClefProvider::new(ClefConfig::new(endpoint, DEFAULT_MODEL)).expect("provider");
    let error = provider
        .decide(
            request(None),
            DecisionContext::with_timeout(Duration::from_secs(1)),
        )
        .await
        .expect_err("decode error");
    assert!(matches!(error, DecisionError::Serialization(_)));
}

#[tokio::test]
async fn contract_propagates_cancellation() {
    let endpoint = test_server(
        br#"{"answers":{"decision":{"choice":"candidate_0"}}}"#,
        Duration::from_millis(200),
        false,
    );
    let provider = ClefProvider::new(ClefConfig::new(endpoint, DEFAULT_MODEL)).expect("provider");
    let context = DecisionContext::new();
    let cancellation = context.cancellation_token();
    let task = tokio::spawn({
        let provider = provider;
        let context = context.clone();
        async move { provider.decide(request(None), context).await }
    });
    tokio::time::sleep(Duration::from_millis(30)).await;
    cancellation.cancel();
    assert!(matches!(
        task.await.expect("cancel task"),
        Err(DecisionError::Cancelled)
    ));
}

#[tokio::test]
async fn enforces_deadline_and_response_limit() {
    let endpoint = test_server(
        br#"{"answers":{"decision":{"choice":"candidate_0"}}}"#,
        Duration::from_millis(200),
        false,
    );
    let provider = ClefProvider::new(
        ClefConfig::new(endpoint, DEFAULT_MODEL).with_timeout(Duration::from_secs(1)),
    )
    .expect("provider");
    let error = provider
        .decide(
            request(None),
            DecisionContext::with_timeout(Duration::from_millis(20)),
        )
        .await
        .expect_err("deadline");
    assert!(matches!(error, DecisionError::DeadlineExceeded));

    let endpoint = test_server(
        br#"{"answers":{"decision":{"choice":"candidate_0"}}}"#,
        Duration::ZERO,
        false,
    );
    let provider =
        ClefProvider::new(ClefConfig::new(endpoint, DEFAULT_MODEL).with_max_response_bytes(8))
            .expect("provider");
    let error = provider
        .decide(
            request(None),
            DecisionContext::with_timeout(Duration::from_secs(1)),
        )
        .await
        .expect_err("response limit");
    assert!(matches!(error, DecisionError::ResourceExhausted(_)));
}
