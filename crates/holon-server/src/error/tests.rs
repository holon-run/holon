use super::*;

use axum::{
    body::{Body, Bytes},
    extract::Request,
    http::header,
};
use serde_json::Value;

#[test]
fn http_error_envelope_always_serializes_machine_code() {
    let value = serde_json::to_value(HttpErrorEnvelope::new(
        "invalid_request",
        "request is invalid",
    ))
    .expect("serialize HTTP error envelope");
    assert_eq!(value["ok"], false);
    assert_eq!(value["error"], "request is invalid");
    assert_eq!(value["code"], "invalid_request");
}

#[derive(Debug, serde::Deserialize, PartialEq)]
struct Probe {
    count: u32,
}

/// Marker placed in the synthetic body error. It must never reach the
/// envelope: body-read failures only expose the static classification.
const SECRET_BODY_ERROR: &str = "SECRET_BODY_ERROR_DETAIL";

fn json_request(body: Body) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/probe")
        .header(header::CONTENT_TYPE, "application/json")
        .body(body)
        .expect("build request")
}

/// Body whose stream fails on first poll, standing in for the hyper body
/// error a client timeout or connection reset produces.
fn failing_body(kind: std::io::ErrorKind) -> Body {
    Body::from_stream(futures_util::stream::once(async move {
        Err::<Bytes, std::io::Error>(std::io::Error::new(kind, SECRET_BODY_ERROR))
    }))
}

async fn extract_probe(request: Request<Body>) -> Result<Probe, HttpJsonRejection> {
    extract_json(request, &()).await
}

async fn reject(request: Request<Body>) -> (StatusCode, Value) {
    let rejection = extract_probe(request)
        .await
        .expect_err("request must be rejected");
    assert_eq!(rejection.body()["ok"], false);
    (rejection.status(), rejection.body().clone())
}

#[test]
fn request_body_rejection_reason_codes_are_distinct_static_values() {
    let codes = [
        HttpRequestBodyRejection::INVALID_JSON.reason_code,
        HttpRequestBodyRejection::MISSING_JSON_CONTENT_TYPE.reason_code,
        HttpRequestBodyRejection::REQUEST_BODY_TOO_LARGE.reason_code,
        HttpRequestBodyRejection::REQUEST_BODY_READ_FAILED.reason_code,
        HttpRequestBodyRejection::REQUEST_BODY_REJECTED.reason_code,
    ];
    for (index, code) in codes.iter().enumerate() {
        assert!(
            !codes[..index].contains(code),
            "reason codes must be distinct: {codes:?}"
        );
    }
    assert_eq!(HttpRequestBodyRejection::STAGE, "request_body");
}

#[tokio::test]
async fn body_read_timeout_is_request_body_read_failed_with_unknown_retryable() {
    let (status, body) = reject(json_request(failing_body(std::io::ErrorKind::TimedOut))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "request_body_read_failed");
    // Omitted means unknown; it is not permission to resend.
    assert!(body.get("retryable").is_none(), "{body}");
    // The underlying I/O error never reaches the envelope.
    assert!(!body.to_string().contains(SECRET_BODY_ERROR), "{body}");
    assert!(body.get("context").is_none(), "{body}");
}

#[tokio::test]
async fn body_read_connection_reset_is_request_body_read_failed() {
    let (status, body) = reject(json_request(failing_body(
        std::io::ErrorKind::ConnectionReset,
    )))
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "request_body_read_failed");
    assert!(body.get("retryable").is_none(), "{body}");
    assert!(!body.to_string().contains(SECRET_BODY_ERROR), "{body}");
}

#[tokio::test]
async fn oversized_body_is_request_body_too_large_and_not_retryable() {
    // `Bytes` applies axum's default 2 MiB limit; one extra byte trips it
    // before any JSON parsing happens.
    let oversized = vec![b' '; 2 * 1024 * 1024 + 1];
    let (status, body) = reject(json_request(Body::from(oversized))).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(body["code"], "request_body_too_large");
    assert_eq!(body.get("retryable"), Some(&Value::Bool(false)));
    assert!(body.get("context").is_none(), "{body}");
}

#[tokio::test]
async fn malformed_json_is_invalid_json_and_not_retryable() {
    let (status, body) = reject(json_request(Body::from("{"))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "invalid_json");
    assert_eq!(body.get("retryable"), Some(&Value::Bool(false)));
    // Syntax detail is static parser output and stays available.
    assert!(body["context"]["detail"].is_string(), "{body}");
}

#[tokio::test]
async fn wrong_field_type_is_invalid_json_and_not_retryable() {
    let (status, body) = reject(json_request(Body::from(r#"{"count":"many"}"#))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(body["code"], "invalid_json");
    assert_eq!(body.get("retryable"), Some(&Value::Bool(false)));
}

#[tokio::test]
async fn missing_json_content_type_keeps_axum_status_and_is_not_retryable() {
    let request = Request::builder()
        .method("POST")
        .uri("/probe")
        .body(Body::from("{}"))
        .expect("build request");
    let (status, body) = reject(request).await;
    assert_eq!(status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(body["code"], "missing_json_content_type");
    assert_eq!(body.get("retryable"), Some(&Value::Bool(false)));
}

#[tokio::test]
async fn valid_json_still_extracts() {
    let probe = extract_probe(json_request(Body::from(r#"{"count":2}"#)))
        .await
        .expect("valid JSON extracts");
    assert_eq!(probe, Probe { count: 2 });
}

#[tokio::test]
async fn json_rejection_response_carries_its_label_as_an_extension() {
    let rejection = extract_probe(json_request(Body::from("{")))
        .await
        .expect_err("request must be rejected");
    assert_eq!(rejection.status(), StatusCode::BAD_REQUEST);
    let response = rejection.into_response();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        response.extensions().get::<HttpRequestBodyRejection>(),
        Some(&HttpRequestBodyRejection::INVALID_JSON)
    );
}
