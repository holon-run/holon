use super::{
    ATOMIC_BRIEF_CREATED_EVENT_CAPABILITY, PROJECTION_EFFECT_CAPABILITY,
    PROJECTION_SNAPSHOT_CAPABILITY, ROSTER_SNAPSHOT_CAPABILITY,
};
use crate::{
    config::AppConfig,
    host::RuntimeHost,
    provider::StubProvider,
    types::{brief_created_event_for, AuditEvent, BriefKind, BriefRecord},
};
use anyhow::Result;
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
};
use chrono::{Duration, Utc};
use holon_runtime::runtime_db::RuntimeDbRetentionPolicy;
use std::sync::Arc;
use tower::ServiceExt;

const BRIEF_ATOMIC_LINKAGE_VERIFIED: &str = "brief_atomic_linkage_verified";

fn load_test_config(home: &std::path::Path) -> Result<AppConfig> {
    let mut config = AppConfig::load_with_home(Some(home.to_path_buf()))?;
    config.control_token = Some("secret".into());
    Ok(config)
}

async fn handshake_capabilities(host: RuntimeHost) -> Result<Vec<String>> {
    let response = crate::http::router(crate::http::AppState::for_tcp(host))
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

async fn seed_pruned_brief_history_with_legacy_persisted_failure(
) -> Result<(tempfile::TempDir, u64)> {
    let home = tempfile::tempdir()?;
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let config = load_test_config(home.path())?;
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))?;
    host.create_named_agent("web", None).await?;

    let db = host.runtime_db();
    let now = Utc::now();
    let old = now - Duration::days(60);
    // Backdate initial agent creation events so retention's contiguous-prefix
    // age boundary advances past the old `brief_created` events below.
    {
        let old_str =
            (old - Duration::seconds(10)).to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        db.connection()?.execute(
            "UPDATE audit_events SET created_at = ?1 WHERE agent_id = 'web'",
            [old_str],
        )?;
    }
    let mut pruned_count = 0_u64;
    for idx in 0..3_usize {
        let mut brief = BriefRecord::new(
            "web",
            BriefKind::Result,
            format!("retained then pruned brief {idx}"),
            None,
            None,
        );
        brief.created_at = old + Duration::seconds(idx as i64);
        let event = brief_created_event_for(&brief)?;
        db.evidence()
            .append_brief_with_created_event(Some("web"), &brief, &event, &[])?;
        pruned_count += 1;
    }
    let floor = holon_domain::MAX_EVENT_STREAM_WINDOW;
    for idx in 0..floor {
        let mut event = AuditEvent::legacy("agent_heartbeat", serde_json::json!({ "idx": idx }));
        event.created_at = now - Duration::minutes(5) + Duration::milliseconds(idx as i64);
        db.audit_events().append(Some("web"), &event)?;
    }
    let policy = RuntimeDbRetentionPolicy {
        enabled: true,
        audit_events_days: 30,
        audit_events_min_rows_per_scope: floor,
        ..RuntimeDbRetentionPolicy::default()
    };
    let report = db.run_retention_pass(policy, now)?;
    assert!(report.audit_events.deleted_rows >= pruned_count);

    // Simulate the pre-fix persisted failure: identity foundations pass, while
    // `brief_atomic_linkage_verified` was persisted as `0` by the old verifier.
    {
        let connection = db.connection()?;
        connection.execute(
            "UPDATE observer_sync_capability_verifications
             SET verified = 0,
                 detail = '{\"shared_sequences\":0,\"unmatched_linkages\":3,\"verified\":false}'
             WHERE capability = ?1",
            [BRIEF_ATOMIC_LINKAGE_VERIFIED],
        )?;
    }

    // Confirm the pre-upgrade symptom: request-time self-heal keeps the persisted
    // verdict while identity foundations are healthy, so handshake omits the capability.
    let before = db.observer_sync_foundations_with_self_heal()?;
    assert!(before.runtime_identity_stable);
    assert!(before.agent_identity_reserved);
    assert!(!before.brief_atomic_linkage_verified);
    let pre_upgrade_caps = handshake_capabilities(host).await?;
    assert!(
        !pre_upgrade_caps
            .iter()
            .any(|cap| cap == ATOMIC_BRIEF_CREATED_EVENT_CAPABILITY),
        "pre-upgrade persisted failure should disable {ATOMIC_BRIEF_CREATED_EVENT_CAPABILITY}"
    );
    Ok((home, pruned_count))
}

#[tokio::test]
async fn startup_reverification_recovers_persisted_linkage_failure_and_restores_handshake_capability(
) -> Result<()> {
    let (home, pruned_count) = seed_pruned_brief_history_with_legacy_persisted_failure().await?;

    // First normal startup after upgrade re-verifies foundations and overwrites the
    // stale persisted verdict without requiring background retries or per-request scans.
    for restart in 1..=2 {
        let config = load_test_config(home.path())?;
        let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))?;
        let foundations = host.runtime_db().observer_sync_foundations()?;
        assert!(
            foundations.brief_atomic_linkage_verified,
            "restart {restart} must persist verified=true"
        );
        {
            let connection = host.runtime_db().connection()?;
            let (verified, detail): (bool, String) = connection.query_row(
                "SELECT verified, detail FROM observer_sync_capability_verifications
                 WHERE capability = ?1",
                [BRIEF_ATOMIC_LINKAGE_VERIFIED],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert!(verified, "restart {restart}");
            let detail: serde_json::Value = serde_json::from_str(&detail)?;
            assert_eq!(detail["verified"], true);
            assert_eq!(detail["pruned_exempt_linkages"], pruned_count);
            assert_eq!(detail["missing_linkages"], 0);
            assert_eq!(detail["mismatched_linkages"], 0);
            assert_eq!(detail["unmatched_linkages"], 0);
            assert_eq!(detail["shared_sequences"], 0);
        }

        let capabilities = handshake_capabilities(host).await?;
        for required in [
            ROSTER_SNAPSHOT_CAPABILITY,
            PROJECTION_SNAPSHOT_CAPABILITY,
            PROJECTION_EFFECT_CAPABILITY,
            ATOMIC_BRIEF_CREATED_EVENT_CAPABILITY,
        ] {
            assert!(
                capabilities.iter().any(|cap| cap == required),
                "restart {restart} missing required Web GUI capability {required}: {capabilities:?}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn startup_reverification_keeps_capability_disabled_when_pruned_history_contains_real_anomaly(
) -> Result<()> {
    let (home, pruned_count) = seed_pruned_brief_history_with_legacy_persisted_failure().await?;

    // Mix one genuinely missing unexempt linkage (at the retained watermark boundary)
    // into the otherwise legally pruned history.
    {
        let config = load_test_config(home.path())?;
        let db = holon_runtime::runtime_db::RuntimeDb::open_for_cli(
            config.runtime_db_path(),
            config.runtime_db_lock_path(),
        )?;
        let window = db.agent_event_recovery_window(Some("web"))?;
        let unexempt_seq = i64::try_from(window.event_head_seq + 10)?;
        let connection = db.connection()?;
        connection.execute(
            "INSERT INTO briefs (
               evidence_id, agent_id, created_at, kind, preview, payload_json, created_event_seq
             ) VALUES (
               'brief-real-anomaly', 'web', '2026-01-01T00:00:00.000Z',
               'result', 'dangling above watermark', '{}', ?1
             )",
            [unexempt_seq],
        )?;
    }

    let config = load_test_config(home.path())?;
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))?;
    let foundations = host.runtime_db().observer_sync_foundations()?;
    assert!(!foundations.brief_atomic_linkage_verified);
    {
        let connection = host.runtime_db().connection()?;
        let (verified, detail): (bool, String) = connection.query_row(
            "SELECT verified, detail FROM observer_sync_capability_verifications
             WHERE capability = ?1",
            [BRIEF_ATOMIC_LINKAGE_VERIFIED],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert!(!verified);
        let detail: serde_json::Value = serde_json::from_str(&detail)?;
        assert_eq!(detail["verified"], false);
        assert_eq!(detail["pruned_exempt_linkages"], pruned_count);
        assert_eq!(detail["missing_linkages"], 1);
        assert_eq!(detail["mismatched_linkages"], 0);
        assert_eq!(detail["unmatched_linkages"], 1);
        assert_eq!(detail["shared_sequences"], 0);
    }

    let capabilities = handshake_capabilities(host).await?;
    assert!(
        !capabilities
            .iter()
            .any(|cap| cap == ATOMIC_BRIEF_CREATED_EVENT_CAPABILITY),
        "real anomaly must keep {ATOMIC_BRIEF_CREATED_EVENT_CAPABILITY} disabled: {capabilities:?}"
    );
    Ok(())
}
