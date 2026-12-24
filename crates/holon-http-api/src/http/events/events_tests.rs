//! Per-Agent delivery isolation for projection-effect classification
//! (#5808): a page or stream that would contain an event that cannot be
//! safely interpreted fails for that Agent only, without a global
//! Disconnected state and without skipping the gap.
use crate::config::AppConfig;
use crate::host::RuntimeHost;
use crate::provider::StubProvider;
use crate::types::AuditEvent;
use anyhow::Result;
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use serde_json::json;
use std::sync::Arc;
use tower::ServiceExt;

const TIME: &str = "2026-12-24T00:00:00.000Z";

fn create_test_host(home: &std::path::Path) -> Result<RuntimeHost> {
    std::fs::write(
        home.join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let mut config = AppConfig::load_with_home(Some(home.to_path_buf()))?;
    config.control_token = Some("secret".into());
    RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))
}

async fn get(host: &RuntimeHost, uri: &str) -> Result<(StatusCode, Vec<u8>)> {
    let response = crate::http::router(crate::http::AppState::for_tcp(host.clone()))
        .oneshot(
            Request::builder()
                .uri(uri)
                .header(axum::http::header::AUTHORIZATION, "Bearer secret")
                .body(Body::empty())?,
        )
        .await?;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await?;
    Ok((status, bytes.to_vec()))
}

fn append_legacy_event(host: &RuntimeHost, agent_id: &str, marker: &str) -> Result<()> {
    host.runtime_db().audit_events().append(
        Some(agent_id),
        &AuditEvent::legacy("agent_heartbeat", json!({ "marker": marker })),
    )?;
    Ok(())
}

/// Out-of-band unsupported typed event: unknown kind, future schema version.
/// The insert carries the Agent's current incarnation and advances the
/// per-Agent sequence so the committed event window actually exposes it.
fn insert_unsupported_event(host: &RuntimeHost, agent_id: &str, id: &str) -> Result<i64> {
    let connection = host.runtime_db().connection()?;
    let (next_seq, incarnation): (i64, i64) = connection.query_row(
        "SELECT s.last_value + 1, e.identity_incarnation
         FROM runtime_sequences s
         JOIN audit_events e ON e.agent_id = ?1
         WHERE s.domain = 'audit_event' AND s.scope_key = 'agent:' || ?1
         ORDER BY e.event_seq DESC LIMIT 1",
        [agent_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    connection.execute(
        "INSERT INTO audit_events (
             audit_event_id, event_seq, agent_id, identity_incarnation, kind, created_at, data_json
         ) VALUES (?1, ?2, ?3, ?4, 'future_unknown_typed_event', ?5, ?6)",
        rusqlite::params![
            id,
            next_seq,
            agent_id,
            incarnation,
            TIME,
            json!({
                "id": id,
                "event_seq": next_seq,
                "event_log_epoch": "epoch",
                "created_at": TIME,
                "kind": "future_unknown_typed_event",
                "contract_version": 2,
                "payload_schema": "holon.future.v99",
                "payload_schema_version": 99,
                "data": {}
            })
            .to_string()
        ],
    )?;
    connection.execute(
        "UPDATE runtime_sequences SET last_value = ?1
         WHERE domain = 'audit_event' AND scope_key = 'agent:' || ?2",
        rusqlite::params![next_seq, agent_id],
    )?;
    Ok(next_seq)
}

#[tokio::test]
async fn event_page_blocks_only_the_agent_owning_an_unsafe_event() -> Result<()> {
    let home = tempfile::tempdir()?;
    let host = create_test_host(home.path())?;
    host.create_named_agent("agent-a", None).await?;
    host.create_named_agent("agent-b", None).await?;
    append_legacy_event(&host, "agent-a", "a-safe-1")?;
    append_legacy_event(&host, "agent-a", "a-safe-2")?;
    append_legacy_event(&host, "agent-b", "b-safe-1")?;
    let unsafe_seq = insert_unsupported_event(&host, "agent-a", "evt-unsafe-a")?;

    // The affected Agent's page fails with an identifiable non-success error
    // that is distinct from ordinary cursor expiry.
    let (status, body) = get(&host, "/api/agents/agent-a/events?order=asc").await?;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "body: {}",
        String::from_utf8_lossy(&body)
    );
    let body: serde_json::Value = serde_json::from_slice(&body)?;
    assert_eq!(body["code"], "unsafe_event_gap");
    assert_eq!(body["agent_id"], "agent-a");
    assert_eq!(body["event_seq"], json!(unsafe_seq));
    assert_eq!(body["kind"], "future_unknown_typed_event");
    assert!(body["reason"]
        .as_str()
        .is_some_and(|reason| reason.contains("UnknownTypedKind")));

    // Other Agents keep syncing; delivered legacy events carry a reliable
    // projection_effect instead of a handshake-gated one.
    let (status, body) = get(&host, "/api/agents/agent-b/events?order=asc").await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "body: {}",
        String::from_utf8_lossy(&body)
    );
    let body: serde_json::Value = serde_json::from_slice(&body)?;
    let events = body["events"].as_array().expect("events array");
    let heartbeat = events
        .iter()
        .find(|event| event["payload"]["marker"] == json!("b-safe-1"))
        .unwrap_or_else(|| panic!("agent-b page must include the appended event: {body}"));
    assert_eq!(heartbeat["projection_effect"], "display_invalidation");
    Ok(())
}

#[tokio::test]
async fn event_stream_stops_before_the_unsafe_event_and_reconnect_stays_blocked() -> Result<()> {
    let home = tempfile::tempdir()?;
    let host = create_test_host(home.path())?;
    host.create_named_agent("agent-a", None).await?;
    append_legacy_event(&host, "agent-a", "a-safe-1")?;
    append_legacy_event(&host, "agent-a", "a-safe-2")?;
    let gap_seq = insert_unsupported_event(&host, "agent-a", "evt-unsafe-a")?;
    append_legacy_event(&host, "agent-a", "a-after-gap")?;

    // History replay delivers events before the unsafe event, stops there,
    // and closes the stream; it must not send the unsafe event nor skip over
    // it to the newer event.
    let (status, body) = get(
        &host,
        "/api/agents/agent-a/events/stream?after_seq=0&limit=10",
    )
    .await?;
    assert_eq!(status, StatusCode::OK);
    let stream = String::from_utf8_lossy(&body);
    assert!(stream.contains("a-safe-1"), "stream: {stream}");
    assert!(stream.contains("a-safe-2"), "stream: {stream}");
    assert!(!stream.contains("evt-unsafe-a"), "stream: {stream}");
    assert!(!stream.contains("a-after-gap"), "stream: {stream}");

    // Resume exactly where the client stopped, not at a fixture-specific offset.
    let last_id = stream
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("id: "))
        .expect("last safe SSE id")
        .parse::<i64>()?;
    assert_eq!(last_id + 1, gap_seq);
    let (status, body) = get(
        &host,
        &format!("/api/agents/agent-a/events/stream?after_seq={last_id}&limit=10"),
    )
    .await?;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let gap: serde_json::Value = serde_json::from_slice(&body)?;
    assert_eq!(gap["code"], "unsafe_event_gap");
    assert_eq!(gap["agent_id"], "agent-a");
    assert_eq!(gap["event_seq"], gap_seq);

    // A page resume that would cross the gap is rejected the same way.
    let (status, body) = get(
        &host,
        &format!("/api/agents/agent-a/events?order=asc&after_seq={last_id}"),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "body: {}",
        String::from_utf8_lossy(&body)
    );
    let body: serde_json::Value = serde_json::from_slice(&body)?;
    assert_eq!(body, gap);
    Ok(())
}
