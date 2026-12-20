use super::*;

#[test]
fn tarball_limit_keeps_typed_http_projection_and_other_failures_are_compatible() {
    let error = anyhow::Error::new(holon_github::client::RateLimit {
        upstream_status: 403,
        kind: holon_github::client::RateLimitKind::Secondary,
        retry_after_seconds: Some(60),
        reset_at: None,
        auth_source: holon_github::client::AuthSource::Anonymous,
    })
    .context("template tarball failed");
    let (status, Json(body)) = template_install_error_response(error);
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(body["code"], "github_rate_limited");
    assert_eq!(body["retry_after_seconds"], 60);
    assert_eq!(body["retryable"], true);
    let (status, Json(body)) = template_install_error_response(anyhow!("no valid ref found"));
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "template_install_failed");
    assert_eq!(body["error"], "no valid ref found");
}
