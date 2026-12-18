use super::PROJECTION_EFFECT_CAPABILITY;
use crate::{
    config::AppConfig,
    host::RuntimeHost,
    provider::StubProvider,
    types::{AuditEvent, TurnRecord, TurnTerminalKind, TurnTerminalSummary},
};
use anyhow::{ensure, Result};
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
const EVENT_PROJECTION_EFFECT_COMPLETE: &str = "event_projection_effect_complete";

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

fn run_tracing_test_in_child() -> Result<bool> {
    const CHILD_TEST: &str = "HOLON_TRACING_CHILD_TEST";
    let thread = std::thread::current();
    let test_name = thread.name().expect("named libtest thread");
    if std::env::var(CHILD_TEST).as_deref() == Ok(test_name) {
        return Ok(false);
    }

    let output = std::process::Command::new(std::env::current_exe()?)
        .args([test_name, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD_TEST, test_name)
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let passed_one = stdout
        .lines()
        .rev()
        .find(|line| line.starts_with("test result: "))
        .is_some_and(|line| line.starts_with("test result: ok. 1 passed; 0 failed; 0 ignored;"));
    ensure!(
        output.status.success() && passed_one,
        "isolated {test_name}: expected exactly one passing test ({}):\n{stdout}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr),
    );
    Ok(true)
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
async fn handshake_drift_persists_until_reopen_and_recovers_only_when_all_events_classify(
) -> Result<()> {
    let home = tempfile::tempdir()?;
    let host = create_host(home.path())?;
    host.create_named_agent("web", None).await?;
    let ids =
        seed_settled_turn_with_scrubbable_events(&host, "web", "turn-1", "sensitive-turn-body")?;

    // Out-of-band update causes generation drift.
    host.runtime_db().connection()?.execute(
        "UPDATE audit_events
         SET data_json = json_remove(data_json, '$.data.text_preview')
         WHERE audit_event_id = ?1",
        [&ids[0]],
    )?;

    // Option A: repeated handshake retries do NOT recover pre-existing drift.
    for _ in 0..3 {
        let caps = handshake_capabilities(&host).await?;
        assert!(
            !caps.iter().any(|cap| cap == PROJECTION_EFFECT_CAPABILITY),
            "drifted DB must omit {PROJECTION_EFFECT_CAPABILITY} across handshake retries"
        );
    }
    drop(host);

    // Reopening a classifiable drifted DB runs full inventory and restores advertisement.
    let reopened = create_host(home.path())?;
    let recovered_caps = handshake_capabilities(&reopened).await?;
    assert!(
        recovered_caps
            .iter()
            .any(|cap| cap == PROJECTION_EFFECT_CAPABILITY),
        "reopen of classifiable drifted DB must restore {PROJECTION_EFFECT_CAPABILITY}: {recovered_caps:?}"
    );

    // Insert an unsupported typed event directly and reopen: must stay unadvertised.
    let unsupported = json!({
        "id": "evt-unsupported-http",
        "event_seq": 999,
        "event_log_epoch": "epoch",
        "created_at": TIME,
        "kind": "future_unknown_typed_event",
        "contract_version": 2,
        "payload_schema": "holon.future.v99",
        "payload_schema_version": 99,
        "data": {}
    })
    .to_string();
    reopened.runtime_db().connection()?.execute(
        "INSERT INTO audit_events (audit_event_id, event_seq, agent_id, kind, created_at, data_json)
         VALUES ('evt-unsupported-http', 999, 'web', 'future_unknown_typed_event', ?1, ?2)",
        params![TIME, unsupported],
    )?;
    drop(reopened);

    let reopened_unsupported = create_host(home.path())?;
    let unsupported_caps = handshake_capabilities(&reopened_unsupported).await?;
    assert!(
        !unsupported_caps
            .iter()
            .any(|cap| cap == PROJECTION_EFFECT_CAPABILITY),
        "reopen with unsupported event must keep {PROJECTION_EFFECT_CAPABILITY} disabled"
    );
    Ok(())
}

#[tokio::test]
async fn handshake_capability_logging_deduplicates_warns_recovers_with_info_and_warns_again_without_leaking_body(
) -> Result<()> {
    if run_tracing_test_in_child()? {
        return Ok(());
    }

    let log_file = tempfile::NamedTempFile::new()?;
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .with_writer(log_file.reopen()?)
        .finish();
    tracing::subscriber::set_global_default(subscriber)?;

    let secret_body = "SENSITIVE_TURN_BODY_DO_NOT_LOG_987654";
    let home_a = tempfile::tempdir()?;
    let host_a = create_host(home_a.path())?;
    host_a.create_named_agent("web", None).await?;
    let ids = seed_settled_turn_with_scrubbable_events(&host_a, "web", "turn-1", secret_body)?;

    // Healthy handshake logs neither WARN nor INFO for capability state.
    assert!(handshake_capabilities(&host_a)
        .await?
        .iter()
        .any(|cap| cap == PROJECTION_EFFECT_CAPABILITY));

    // Induce drift and call handshake 3 times: must emit exactly 1 WARN.
    host_a.runtime_db().connection()?.execute(
        "UPDATE audit_events
         SET data_json = json_remove(data_json, '$.data.text_preview')
         WHERE audit_event_id = ?1",
        [&ids[0]],
    )?;
    for _ in 0..3 {
        assert!(!handshake_capabilities(&host_a)
            .await?
            .iter()
            .any(|cap| cap == PROJECTION_EFFECT_CAPABILITY));
    }

    let logs_after_first_drift = std::fs::read_to_string(log_file.path())?;
    let warn_lines: Vec<_> = logs_after_first_drift
        .lines()
        .filter(|line| line.contains("observer-sync capability unavailable"))
        .collect();
    assert_eq!(
        warn_lines.len(),
        1,
        "repeated missing handshakes must deduplicate WARN: {logs_after_first_drift}"
    );
    let warn_line = warn_lines[0];
    for expected in [
        "WARN",
        "capability=\"events.projection-effect.v1\"",
        "reason_code=\"event_generation_drift\"",
        "event_generation=",
        "verified_event_generation=",
        "verification_version=",
        "event_log_epoch_matches=true",
        "recovery_hint=",
    ] {
        assert!(
            warn_line.contains(expected),
            "WARN line missing {expected}: {warn_line}"
        );
    }

    // Recover on the same DB and call handshake twice: must emit exactly 1 INFO and reset.
    host_a
        .runtime_db()
        .verify_observer_sync_foundations_for_http_test()?;
    for _ in 0..2 {
        assert!(handshake_capabilities(&host_a)
            .await?
            .iter()
            .any(|cap| cap == PROJECTION_EFFECT_CAPABILITY));
    }
    let logs_after_recovery = std::fs::read_to_string(log_file.path())?;
    let info_lines: Vec<_> = logs_after_recovery
        .lines()
        .filter(|line| line.contains("observer-sync capability recovered"))
        .collect();
    assert_eq!(
        info_lines.len(),
        1,
        "recovery must emit exactly one INFO: {logs_after_recovery}"
    );
    let info_line = info_lines[0];
    for expected in [
        "INFO",
        "capability=\"events.projection-effect.v1\"",
        "reason_code=\"verified\"",
        "event_generation=",
        "verified_event_generation=",
        "verification_version=",
        "event_log_epoch_matches=true",
    ] {
        assert!(
            info_line.contains(expected),
            "INFO line missing {expected}: {info_line}"
        );
    }

    // Fail again after recovery: must WARN once more, then deduplicate again.
    host_a.runtime_db().connection()?.execute(
        "UPDATE observer_sync_capability_verifications
         SET event_generation = event_generation + 1
         WHERE capability = ?1",
        [EVENT_PROJECTION_EFFECT_COMPLETE],
    )?;
    for _ in 0..2 {
        assert!(!handshake_capabilities(&host_a)
            .await?
            .iter()
            .any(|cap| cap == PROJECTION_EFFECT_CAPABILITY));
    }

    // Independent second DB tracks state separately and emits its own first WARN.
    let home_b = tempfile::tempdir()?;
    let host_b = create_host(home_b.path())?;
    host_b.runtime_db().connection()?.execute(
        "UPDATE observer_sync_capability_verifications
         SET event_generation = event_generation + 1
         WHERE capability = ?1",
        [EVENT_PROJECTION_EFFECT_COMPLETE],
    )?;
    for _ in 0..2 {
        assert!(!handshake_capabilities(&host_b)
            .await?
            .iter()
            .any(|cap| cap == PROJECTION_EFFECT_CAPABILITY));
    }

    let final_logs = std::fs::read_to_string(log_file.path())?;
    let final_warns: Vec<_> = final_logs
        .lines()
        .filter(|line| line.contains("observer-sync capability unavailable"))
        .collect();
    assert_eq!(
        final_warns.len(),
        3,
        "expected 2 WARNs for host_a (initial + re-fail) and 1 WARN for host_b: {final_logs}"
    );
    assert!(
        !final_logs.contains(secret_body),
        "capability transition logs must never leak turn/event body: {final_logs}"
    );
    Ok(())
}
