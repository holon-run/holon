use std::time::Duration;

use axum::{
    http::{
        header::{CACHE_CONTROL, ETAG, IF_NONE_MATCH},
        HeaderMap, HeaderValue, StatusCode,
    },
    response::{IntoResponse, Response as AxumResponse},
};

pub(crate) const HTTP_SLOW_RESPONSE_WARN_AFTER: Duration = Duration::from_secs(2);
pub(crate) const HTTP_LARGE_RESPONSE_WARN_BYTES: usize = 128 * 1024;
/// Aggregate roster/catalog endpoints routinely serialize to ~200–300 KiB on
/// ~85-agent installations. Warn at 2 MiB (half of the 4 MiB roster snapshot
/// hard cap) so normal polling stays quiet while anomalous multi-MiB payloads
/// still surface.
pub(crate) const HTTP_AGGREGATE_LARGE_RESPONSE_WARN_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResponseWarnReason {
    Slow,
    Large,
    SlowAndLarge,
}

impl ResponseWarnReason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Slow => "slow",
            Self::Large => "large",
            Self::SlowAndLarge => "slow_and_large",
        }
    }
}

fn normalized_api_route(route: &str) -> &str {
    if route.starts_with("/api/") {
        &route[4..]
    } else {
        route
    }
}

pub(crate) fn large_response_warn_bytes(route: &str) -> usize {
    match normalized_api_route(route) {
        "/agents/snapshot" | "/agents/list" | "/models" => HTTP_AGGREGATE_LARGE_RESPONSE_WARN_BYTES,
        _ => HTTP_LARGE_RESPONSE_WARN_BYTES,
    }
}

pub(crate) fn classify_slow_or_large_response(
    route: &str,
    elapsed: Duration,
    bytes: Option<usize>,
) -> Option<ResponseWarnReason> {
    let is_slow = elapsed >= HTTP_SLOW_RESPONSE_WARN_AFTER;
    let is_large = bytes.is_some_and(|size| size >= large_response_warn_bytes(route));
    match (is_slow, is_large) {
        (false, false) => None,
        (true, false) => Some(ResponseWarnReason::Slow),
        (false, true) => Some(ResponseWarnReason::Large),
        (true, true) => Some(ResponseWarnReason::SlowAndLarge),
    }
}

pub fn warn_if_slow_json_response(route: &'static str, build_elapsed: Duration, bytes: usize) {
    if let Some(reason) = classify_slow_or_large_response(route, build_elapsed, Some(bytes)) {
        tracing::warn!(
            target: "holon::http",
            route,
            reason = reason.as_str(),
            handler_build_ms = build_elapsed.as_millis() as u64,
            response_bytes = bytes,
            large_threshold_bytes = large_response_warn_bytes(route),
            "large or slow HTTP JSON payload built"
        );
    }
}

pub async fn prevent_agent_read_caching(mut response: AxumResponse) -> AxumResponse {
    // URLs outlive agent incarnations; even a tombstone must not be cached.
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub async fn add_retry_after_to_service_unavailable(mut response: AxumResponse) -> AxumResponse {
    if response.status() == StatusCode::SERVICE_UNAVAILABLE
        && !response
            .headers()
            .contains_key(axum::http::header::RETRY_AFTER)
    {
        response.headers_mut().insert(
            axum::http::header::RETRY_AFTER,
            HeaderValue::from_static("1"),
        );
    }
    response
}

/// Strong ETag derived from the serialized response body. Content-addressed
/// so any change to the payload (epoch, seq, rendering) yields a new tag.
pub fn etag_for_bytes(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut etag = String::with_capacity(26);
    etag.push('"');
    for byte in digest.iter().take(12) {
        etag.push_str(&format!("{byte:02x}"));
    }
    etag.push('"');
    etag
}

/// RFC 9110 If-None-Match evaluation: satisfied when any listed entity tag
/// weakly matches the current one, or when the client sent `*`. If-None-Match
/// always uses weak comparison, so `W/"x"` matches `"x"`.
pub fn if_none_match_satisfied(headers: &HeaderMap, etag: &str) -> bool {
    let Some(raw) = headers
        .get(IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
    else {
        return false;
    };
    fn opaque_tag(tag: &str) -> &str {
        tag.strip_prefix("W/").unwrap_or(tag)
    }
    let current = opaque_tag(etag);
    raw.split(',').any(|candidate| {
        let candidate = candidate.trim();
        candidate == "*" || opaque_tag(candidate) == current
    })
}

pub fn not_modified_response(etag: String) -> AxumResponse {
    (StatusCode::NOT_MODIFIED, [(ETAG, etag.as_str())]).into_response()
}

#[cfg(test)]
mod tests;
