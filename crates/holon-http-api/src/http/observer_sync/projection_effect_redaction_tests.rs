use super::PROJECTION_EFFECT_CAPABILITY;
use crate::{
    config::AppConfig,
    host::RuntimeHost,
    provider::StubProvider,
    types::{AuditEvent, TurnRecord, TurnTerminalKind, TurnTerminalSummary},
};
use anyhow::Result;
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use chrono::{DateTime, Utc};
use holon_runtime::runtime_db::turn_content_deletion::delete_turn_content;
use rusqlite::params;
use serde_json::json;
use std::sync::Arc;
use tower::ServiceExt;

const TIME: &str = "2026-12-18T16:00:00.000Z";

fn fixture_time() -> DateTime<Utc> {
    TIME.parse().expect("fixture timestamp parses")
}

fn load_test_config(home: &std::path::Path) -> Result<AppConfig> {
    let mut config = AppConfig::load_with_home(Some(home.to_path_buf()))?;
    config.control_token = Some("secret".into());
    Ok(config)
}

fn create_host(home: &std::path::Path) -> Result<RuntimeHost> {
    std::fs::write(
        home.join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let config = load_test_config(home)?;
    RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))
}

async fn handshake_capabilities(host: &RuntimeHost) -> Result<Vec<String>> {
    let response = crate::http::router(crate::http::AppState::for_tcp(host.clone()))
        .oneshot(
            Request::builder()
                .uri("/api/handshake")
                .header(axum::http::header::AUTHORIZATION, "Bearer secret")
                .body(Body::empty())?,
        )
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), usize::MAX).await?;
    let body: serde_json::Value = serde_json::from_slice(&bytes)?;
    assert_eq!(body["ok"], true);
    let capabilities = body["capabilities"]
        .as_array()
        .expect("handshake capabilities array")
        .iter()
        .map(|value| value.as_str().expect("capability string").to_string())
        .collect();
    Ok(capabilities)
}

fn seed_settled_turn_with_scrubbable_events(
    host: &RuntimeHost,
    agent_id: &str,
    turn_id: &str,
    secret_body: &str,
) -> Result<Vec<String>> {
    let db = host.runtime_db();
    let record = TurnRecord {
        terminal: Some(TurnTerminalSummary {
            kind: TurnTerminalKind::Completed,
            reason: Some("completed".to_owned()),
            no_brief_reason: None,
            completed_at: fixture_time(),
            duration_ms: 10,
        }),
        ..TurnRecord::new(agent_id, turn_id, 1)
    };
    let payload_json = serde_json::to_string(&record)?;
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO turn_records
               (turn_id, turn_index, agent_id, terminal_kind, created_at, completed_at, payload_json)
             VALUES (?1, 1, ?2, 'completed', ?3, ?3, ?4)",
            params![turn_id, agent_id, TIME, payload_json],
        )?;
        tx.execute(
            "INSERT INTO conversation_turn_revisions
               (agent_id, turn_id, summary_revision, detail_revision, result_settled, updated_at)
             VALUES (?1, ?2, 1, 1, 1, ?3)",
            params![agent_id, turn_id, TIME],
        )?;
        Ok(())
    })?;

    let mut ids = Vec::new();
    for event in [
        AuditEvent::legacy(
            "tool_executed",
            json!({
                "turn_id": turn_id,
                "input": secret_body,
                "text_preview": secret_body,
                "summary": secret_body,
            }),
        ),
        AuditEvent::legacy(
            "operator_interjection_admitted",
            json!({
                "turn_id": turn_id,
                "operator_message": secret_body,
                "text_preview": secret_body,
            }),
        ),
    ] {
        ids.push(event.id.clone());
        db.audit_events().append(Some(agent_id), &event)?;
    }
    Ok(ids)
}

#[tokio::test]
async fn handshake_keeps_projection_effect_capability_across_turn_content_deletion_and_appends(
) -> Result<()> {
    let home = tempfile::tempdir()?;
    let host = create_host(home.path())?;
    host.create_named_agent("web", None).await?;
    seed_settled_turn_with_scrubbable_events(&host, "web", "turn-1", "sensitive-turn-body")?;

    let before_caps = handshake_capabilities(&host).await?;
    assert!(
        before_caps
            .iter()
            .any(|cap| cap == PROJECTION_EFFECT_CAPABILITY),
        "expected {PROJECTION_EFFECT_CAPABILITY} before deletion: {before_caps:?}"
    );

    let outcome =
        delete_turn_content(host.runtime_db(), "web", "turn-1", Some(1), fixture_time())??;
    assert!(!outcome.already_deleted);

    let after_delete_caps = handshake_capabilities(&host).await?;
    assert!(
        after_delete_caps
            .iter()
            .any(|cap| cap == PROJECTION_EFFECT_CAPABILITY),
        "expected {PROJECTION_EFFECT_CAPABILITY} after turn content deletion: {after_delete_caps:?}"
    );

    let followup = AuditEvent::legacy("agent_heartbeat", json!({ "ok": true }));
    host.runtime_db()
        .audit_events()
        .append(Some("web"), &followup)?;
    let after_append_caps = handshake_capabilities(&host).await?;
    assert!(
        after_append_caps
            .iter()
            .any(|cap| cap == PROJECTION_EFFECT_CAPABILITY),
        "expected {PROJECTION_EFFECT_CAPABILITY} after follow-up append: {after_append_caps:?}"
    );
    Ok(())
}

#[tokio::test]
async fn handshake_stays_available_while_delivery_blocks_only_the_agent_with_unsafe_events(
) -> Result<()> {
    let home = tempfile::tempdir()?;
    let host = create_host(home.path())?;
    host.create_named_agent("web", None).await?;
    seed_settled_turn_with_scrubbable_events(&host, "web", "turn-1", "sensitive-turn-body")?;

    // Out-of-band update causes legacy proof generation drift; the
    // projection-effect capability is now guaranteed per delivered event by
    // construction (#5808), so handshake retries must keep advertising it.
    host.runtime_db().connection()?.execute(
        "UPDATE audit_events
         SET data_json = json_remove(data_json, '$.data.text_preview')
         WHERE kind = 'tool_executed'",
        [],
    )?;
    for _ in 0..3 {
        let caps = handshake_capabilities(&host).await?;
        assert!(
            caps.iter().any(|cap| cap == PROJECTION_EFFECT_CAPABILITY),
            "drifted DB must still advertise {PROJECTION_EFFECT_CAPABILITY}: {caps:?}"
        );
    }

    // An unsupported typed event blocks only the owning agent's delivery
    // surface; the handshake and other capabilities stay available.
    let connection = host.runtime_db().connection()?;
    let (next_seq, incarnation): (i64, i64) = connection.query_row(
        "SELECT s.last_value + 1, e.identity_incarnation
         FROM runtime_sequences s
         JOIN audit_events e ON e.agent_id = 'web'
         WHERE s.domain = 'audit_event' AND s.scope_key = 'agent:web'
         ORDER BY e.event_seq DESC LIMIT 1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    // Out-of-band insert: the sequence row must advance and the current
    // incarnation must match, otherwise the committed event window hides
    // the row from per-Agent pages.
    connection.execute(
        "INSERT INTO audit_events (
             audit_event_id, event_seq, agent_id, identity_incarnation, kind, created_at, data_json
         ) VALUES ('evt-unsupported-http', ?1, 'web', ?2, 'future_unknown_typed_event', ?3, ?4)",
        params![
            next_seq,
            incarnation,
            TIME,
            json!({
                "id": "evt-unsupported-http",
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
         WHERE domain = 'audit_event' AND scope_key = 'agent:web'",
        params![next_seq],
    )?;
    let caps = handshake_capabilities(&host).await?;
    assert!(
        caps.iter().any(|cap| cap == PROJECTION_EFFECT_CAPABILITY),
        "agent-local unsafe event must not disable {PROJECTION_EFFECT_CAPABILITY}: {caps:?}"
    );

    let response = crate::http::router(crate::http::AppState::for_tcp(host.clone()))
        .oneshot(
            Request::builder()
                .uri("/api/agents/web/events?order=asc")
                .header(axum::http::header::AUTHORIZATION, "Bearer secret")
                .body(Body::empty())?,
        )
        .await?;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await?;
    let body: serde_json::Value = serde_json::from_slice(&bytes)?;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "page body: {body}"
    );
    assert_eq!(body["code"], "unsafe_event_gap");
    assert_eq!(body["agent_id"], "web");
    assert!(
        body["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("UnknownTypedKind")),
        "expected UnknownTypedKind reason: {body}"
    );
    Ok(())
}
