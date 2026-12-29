use std::sync::{Arc, Mutex};

use super::*;
use axum::http::header;

#[derive(Debug, Clone)]
struct CapturedWarn {
    target: String,
    fields: std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Default)]
struct WarnCapture(Arc<Mutex<Vec<CapturedWarn>>>);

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
}

impl tracing::Subscriber for WarnCapture {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        *metadata.level() <= tracing::Level::WARN
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        if *event.metadata().level() != tracing::Level::WARN {
            return;
        }
        let mut recorder = FieldRecorder(std::collections::BTreeMap::new());
        event.record(&mut recorder);
        self.0.lock().unwrap().push(CapturedWarn {
            target: event.metadata().target().to_owned(),
            fields: recorder.0,
        });
    }
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

#[test]
fn if_none_match_satisfied_uses_weak_comparison() {
    let headers = |value: &str| {
        let mut map = HeaderMap::new();
        map.insert(header::IF_NONE_MATCH, HeaderValue::from_str(value).unwrap());
        map
    };
    // Strong echo and `*` both satisfy.
    assert!(if_none_match_satisfied(&headers("\"abc\""), "\"abc\""));
    assert!(if_none_match_satisfied(&headers("*"), "\"abc\""));
    // RFC 9110: If-None-Match compares weakly, so W/"abc" matches "abc".
    assert!(if_none_match_satisfied(&headers("W/\"abc\""), "\"abc\""));
    assert!(if_none_match_satisfied(
        &headers("\"x\", W/\"abc\""),
        "\"abc\""
    ));
    // Different opaque tags never satisfy, and neither does a missing header.
    assert!(!if_none_match_satisfied(&headers("\"stale\""), "\"abc\""));
    assert!(!if_none_match_satisfied(&headers("W/\"stale\""), "\"abc\""));
    assert!(!if_none_match_satisfied(&HeaderMap::new(), "\"abc\""));
}

#[test]
fn aggregate_routes_skip_warn_for_normal_multi_agent_payloads() {
    assert!(
        HTTP_AGGREGATE_LARGE_RESPONSE_WARN_BYTES > 500 * 1024,
        "aggregate warning cap must comfortably exceed ~300 KiB multi-agent rosters"
    );
    let capture = WarnCapture::default();
    let _guard = tracing::subscriber::set_default(capture.clone());

    for route in ["/agents/snapshot", "/agents/list", "/models"] {
        for bytes in [250 * 1024, 300 * 1024, 500 * 1024] {
            assert_eq!(
                classify_slow_or_large_response(route, Duration::from_millis(130), Some(bytes)),
                None
            );
            warn_if_slow_json_response(route, Duration::from_millis(130), bytes);
        }
        assert_eq!(
            classify_slow_or_large_response(
                &format!("/api{route}"),
                Duration::from_millis(130),
                Some(300 * 1024)
            ),
            None
        );
    }

    assert!(
        capture.0.lock().unwrap().is_empty(),
        "normal fast aggregate payloads must not emit WARN"
    );
}

#[test]
fn slow_and_oversized_responses_warn_with_explicit_reason() {
    let capture = WarnCapture::default();
    let _guard = tracing::subscriber::set_default(capture.clone());

    // Any route at or above 2s warns as slow even when the payload is tiny.
    assert_eq!(
        classify_slow_or_large_response(
            "/agents/snapshot",
            HTTP_SLOW_RESPONSE_WARN_AFTER - Duration::from_millis(1),
            Some(128)
        ),
        None
    );
    warn_if_slow_json_response("/agents/snapshot", HTTP_SLOW_RESPONSE_WARN_AFTER, 128);
    warn_if_slow_json_response(
        "/agents/{agent_id}/state",
        HTTP_SLOW_RESPONSE_WARN_AFTER,
        128,
    );

    // Oversized aggregate payload above the 2 MiB cap still warns.
    warn_if_slow_json_response(
        "/agents/snapshot",
        Duration::from_millis(150),
        HTTP_AGGREGATE_LARGE_RESPONSE_WARN_BYTES,
    );
    // Single-entity route keeps the 128 KiB threshold.
    warn_if_slow_json_response(
        "/agents/{agent_id}/state",
        Duration::from_millis(10),
        HTTP_LARGE_RESPONSE_WARN_BYTES,
    );
    // Both slow and oversized surfaces `slow_and_large`.
    warn_if_slow_json_response(
        "/models",
        HTTP_SLOW_RESPONSE_WARN_AFTER,
        HTTP_AGGREGATE_LARGE_RESPONSE_WARN_BYTES,
    );

    // Non-API prefix collisions must not inherit the aggregate threshold.
    assert_eq!(
        classify_slow_or_large_response(
            "/apiary/agents/snapshot",
            Duration::from_millis(10),
            Some(HTTP_LARGE_RESPONSE_WARN_BYTES)
        ),
        Some(ResponseWarnReason::Large)
    );

    let warns = capture.0.lock().unwrap().clone();
    assert_eq!(warns.len(), 5, "expected 5 WARN events, got: {warns:#?}");
    for warn in &warns {
        assert_eq!(warn.target, "holon::http");
    }
    assert_eq!(warns[0].fields["route"], "/agents/snapshot");
    assert_eq!(warns[0].fields["reason"], "slow");
    assert_eq!(warns[1].fields["route"], "/agents/{agent_id}/state");
    assert_eq!(warns[1].fields["reason"], "slow");
    assert_eq!(warns[2].fields["route"], "/agents/snapshot");
    assert_eq!(warns[2].fields["reason"], "large");
    assert_eq!(
        warns[2].fields["large_threshold_bytes"],
        HTTP_AGGREGATE_LARGE_RESPONSE_WARN_BYTES.to_string()
    );
    assert_eq!(warns[3].fields["route"], "/agents/{agent_id}/state");
    assert_eq!(warns[3].fields["reason"], "large");
    assert_eq!(
        warns[3].fields["large_threshold_bytes"],
        HTTP_LARGE_RESPONSE_WARN_BYTES.to_string()
    );
    assert_eq!(warns[4].fields["route"], "/models");
    assert_eq!(warns[4].fields["reason"], "slow_and_large");
}
