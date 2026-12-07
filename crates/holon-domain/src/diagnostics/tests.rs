use super::*;

#[test]
fn performance_snapshot_without_reader_pools_deserializes() {
    let legacy = r#"{
        "captured_at": "2026-01-01T00:00:00+00:00",
        "process_uptime_ms": 1,
        "http": [],
        "projections": [],
        "projection_gate": {
            "leaders": 0, "joined_waiters": 0, "cache_hits": 0,
            "cache_misses": 0, "rejected": 0, "failed": 0, "cancelled": 0,
            "stale_served": 0, "stale_expired": 0, "active_permits": 0,
            "max_active_permits": 0
        },
        "db": [],
        "scheduler": [],
        "turn": [],
        "provider": []
    }"#;
    let snapshot: PerformanceDiagnosticsSnapshot =
        serde_json::from_str(legacy).expect("legacy snapshot without reader_pools");
    assert!(snapshot.reader_pools.is_empty());
}

#[test]
fn reader_pool_roles_serialize_as_fixed_names() {
    assert_eq!(
        serde_json::to_string(&ReaderPoolRole::Ordinary).unwrap(),
        "\"ordinary\""
    );
    assert_eq!(
        serde_json::to_string(&ReaderPoolRole::Preparation).unwrap(),
        "\"preparation\""
    );
    assert_eq!(ReaderPoolRole::default(), ReaderPoolRole::Ordinary);
}

#[test]
fn legacy_trace_attributes_deserialize_with_optional_fields_defaulted() {
    // Historical trace rows written before `attempt_token_usage.v1` or attempt
    // attribution must keep deserializing with newly added optional fields as `None`.
    let without_usage: TraceAttributes = serde_json::from_str(
        r#"{
            "agent_id": "a1",
            "provider": "gemini",
            "input_tokens": 5000,
            "output_tokens": 500,
            "cache_read_input_tokens": 0,
            "cache_creation_input_tokens": 0
        }"#,
    )
    .expect("legacy TraceAttributes without usage");
    assert!(without_usage.usage.is_none());
    assert_eq!(without_usage.input_tokens, Some(5000));

    let without_attribution: TraceAttributes = serde_json::from_str(
        r#"{
            "agent_id": "a1",
            "provider": "opencode-go",
            "round": 1,
            "attempt": 1,
            "outcome": "succeeded"
        }"#,
    )
    .expect("legacy TraceAttributes without attribution");
    assert!(without_attribution.model_ref.is_none());
    assert!(without_attribution.provider_endpoint.is_none());
    assert!(without_attribution.transport.is_none());
    assert!(without_attribution.served_service_tier.is_none());
}
