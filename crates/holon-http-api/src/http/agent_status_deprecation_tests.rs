//! `detail=full` deprecation regressions (#5336).
//!
//! Covers the deprecation contract for the agent summary routes: default and
//! explicit compact reads never build the full summary (cold and loaded), the
//! deprecation window keeps the full response structure parseable, permission
//! semantics stay unchanged, compact and full agree on the scheduling
//! judgment fields, and issue-scale terminal history does not slow or widen
//! the compact read.
use super::*;
use crate::types::{AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset};
use axum::{
    body::{to_bytes, Body},
    http::{header::AUTHORIZATION, Request, StatusCode},
};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};
use tower::ServiceExt;
use tracing_subscriber::prelude::*;

const ID: &str = "status-deprecation-fixture";
const NORMAL: &str = "status-deprecation-normal";

/// Drop ambient `HOLON_*` variables inherited from the surrounding runtime.
///
/// These tests assume a clean operator environment; a Holon agent process
/// running the test binary otherwise leaks its own agent id and socket paths
/// into `AppConfig::load_with_home`. In CI the removals are no-ops.
fn isolate_operator_environment() {
    static ONCE: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    ONCE.get_or_init(|| {
        for key in [
            "HOLON_AGENT_HOME",
            "HOLON_AGENT_ID",
            "HOLON_HOME",
            "HOLON_HTTP_ADDR",
            "HOLON_RUNTIME",
            "HOLON_SOCKET_PATH",
            "HOLON_CALLER_AGENT_ID",
            "HOLON_CALLER_AUTHORITY_CLASS",
            "HOLON_CALLER_SOURCE_TASK_ID",
            "HOLON_CALLER_SOURCE_TURN_ID",
            "HOLON_CALLER_SOURCE_WORK_ITEM_ID",
            "HOLON_CALLER_SOURCE_ACTIVATION_ID",
            "HOLON_CONTROL_TOKEN",
            "HOLON_CONTROL_AUTH_MODE",
        ] {
            std::env::remove_var(key);
        }
    });
}

fn named_identity(agent_id: &str) -> AgentIdentityRecord {
    AgentIdentityRecord::new(
        agent_id,
        AgentKind::Named,
        crate::types::AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    )
}

/// Counts `holon::agent_summary` events. The deprecated full branch logs
/// them (handler entry/completion), and the loaded summary build emits its
/// own; a cold `local_agent_summary` read has no direct event. Zero events
/// during a default or compact read therefore proves the full branch was
/// never entered, rather than directly tracing every builder invocation.
#[derive(Clone, Default)]
struct SummaryEvents(Arc<AtomicU64>);

impl<S: tracing::Subscriber> tracing_subscriber::layer::Layer<S> for SummaryEvents {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if event.metadata().target() == "holon::agent_summary" {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
}

async fn get(app: Router, uri: &str, token: bool) -> (StatusCode, Vec<u8>) {
    let mut builder = Request::builder().method("GET").uri(uri);
    if token {
        builder = builder.header(AUTHORIZATION, "Bearer secret");
    }
    let response = app
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec();
    (status, body)
}

/// Terminal queue history at the scale observed in the #5336 report:
/// dropped=86803, processed=16804, aborted=2459, quarantined=9.
fn insert_terminal_queue_history(
    host: &RuntimeHost,
    agent_id: &str,
    dropped: usize,
    processed: usize,
    aborted: usize,
    quarantined: usize,
) -> Result<()> {
    let timestamp = "2026-12-14T00:00:00.000Z";
    host.runtime_db().transaction(|tx| {
        let mut statement = tx.prepare(
            "INSERT INTO queue_entries (
                message_id, agent_id, priority, status, created_at, updated_at, payload_json
            ) VALUES (?1, ?2, 'normal', ?3, ?4, ?4, ?5)",
        )?;
        let mut insert = |prefix: &str, status: &str, count: usize| -> Result<()> {
            for index in 0..count {
                let message_id = format!("deprecation-{agent_id}-{prefix}-{index:06}");
                statement.execute(rusqlite::params![
                    message_id,
                    agent_id,
                    status,
                    timestamp,
                    format!(
                        "{{\"message_id\":\"{message_id}\",\"agent_id\":\"{agent_id}\",\
                         \"priority\":\"normal\",\"status\":\"{status}\",\
                         \"created_at\":\"{timestamp}\",\"updated_at\":\"{timestamp}\"}}"
                    ),
                ])?;
            }
            Ok(())
        };
        insert("dropped", "dropped", dropped)?;
        insert("processed", "processed", processed)?;
        insert("aborted", "aborted", aborted)?;
        insert("quarantined", "quarantined", quarantined)?;
        Ok(())
    })
}

fn scheduling_judgment(value: &Value) -> (Value, Value, Value) {
    (
        value["agent"]["status"].clone(),
        value["agent"]["pending"].clone(),
        value["agent"]["current_run_id"].clone(),
    )
}

fn compact_read(uri: &str, body: &[u8]) -> Value {
    let compact: Value = serde_json::from_slice(body)
        .unwrap_or_else(|error| panic!("{uri} should be JSON: {error}"));
    assert!(
        compact["identity"]["agent_id"].is_string(),
        "{uri} should carry identity.agent_id: {compact}"
    );
    assert!(
        compact["agent"]["status"].is_string(),
        "{uri} should carry agent.status: {compact}"
    );
    assert!(compact.get("skills").is_none(), "{uri} must stay compact");
    assert!(
        compact.get("execution").is_none(),
        "{uri} must omit full execution details"
    );
    compact
}

#[tokio::test]
async fn cold_default_and_compact_reads_never_build_full_summary() -> Result<()> {
    isolate_operator_environment();
    let (_home, host) = super::tests::control_token_test_host();
    host.append_agent_identity(&named_identity(ID))?;
    let mut state = crate::types::AgentState::new(ID.to_string());
    state.status = crate::types::AgentStatus::Stopped;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&state)?;
    host.ensure_default_agent_identity()?;
    let app = router(AppState::for_tcp(host.clone()));
    let events = SummaryEvents::default();
    let _subscriber =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    for uri in [
        format!("/api/agents/{ID}/status"),
        format!("/api/agents/{ID}/status?detail=compact"),
        format!("/api/agents/{ID}"),
        format!("/api/agents/{ID}?detail=compact"),
        "/api/status".to_string(),
    ] {
        let (code, body) = get(app.clone(), &uri, true).await;
        assert_eq!(
            code,
            StatusCode::OK,
            "{uri}: {}",
            String::from_utf8_lossy(&body)
        );
        compact_read(&uri, &body);
    }
    assert_eq!(
        events.0.load(Ordering::Relaxed),
        0,
        "default and compact reads must not build the full summary"
    );

    // Positive control: the deprecated full read still serves the complete
    // AgentSummary structure and emits summary events.
    let (code, body) = get(
        app.clone(),
        &format!("/api/agents/{ID}/status?detail=full"),
        true,
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let full: Value = serde_json::from_slice(&body)?;
    assert!(full["identity"]["agent_id"].is_string());
    assert!(
        full["skills"].is_object(),
        "full read must keep its structure"
    );
    assert!(
        full["execution"].is_object(),
        "full read must keep its structure"
    );
    assert!(
        events.0.load(Ordering::Relaxed) > 0,
        "full read should emit summary events"
    );
    host.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn loaded_default_and_compact_reads_never_build_full_summary() -> Result<()> {
    isolate_operator_environment();
    let (_home, host) = super::tests::control_token_test_host();
    let agent_id = host.config().default_agent_id.clone();
    let runtime = host.default_runtime().await?;
    runtime.wait_for_bootstrap().await?;
    assert!(host.try_get_loaded_runtime(&agent_id).await.is_some());
    let app = router(AppState::for_tcp(host.clone()));
    let events = SummaryEvents::default();
    let _subscriber =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    for uri in [
        format!("/api/agents/{agent_id}/status"),
        format!("/api/agents/{agent_id}/status?detail=compact"),
        format!("/api/agents/{agent_id}"),
    ] {
        let (code, body) = get(app.clone(), &uri, true).await;
        assert_eq!(
            code,
            StatusCode::OK,
            "{uri}: {}",
            String::from_utf8_lossy(&body)
        );
        compact_read(&uri, &body);
    }
    assert_eq!(
        events.0.load(Ordering::Relaxed),
        0,
        "loaded default and compact reads must not build the full summary"
    );
    assert!(host.try_get_loaded_runtime(&agent_id).await.is_some());

    events.0.store(0, Ordering::Relaxed);
    let (code, body) = get(
        app.clone(),
        &format!("/api/agents/{agent_id}/status?detail=full"),
        true,
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let full: Value = serde_json::from_slice(&body)?;
    assert!(
        full["skills"].is_object(),
        "full read must keep its structure"
    );
    assert!(
        full["execution"].is_object(),
        "full read must keep its structure"
    );
    assert!(events.0.load(Ordering::Relaxed) > 0);
    drop(runtime);
    host.shutdown().await?;
    Ok(())
}

/// #5336 migration baseline: the scheduling judgment fields used by consumers
/// (`status`, `pending`, `current_run_id`) must agree between compact and full
/// while the agent is idle, has pending input, or reports a running turn.
#[tokio::test]
async fn compact_and_full_agree_on_scheduling_judgment_fields() -> Result<()> {
    isolate_operator_environment();
    let (_home, host) = super::tests::control_token_test_host();
    let app = router(AppState::for_tcp(host.clone()));

    struct Case {
        id: &'static str,
        status: crate::types::AgentStatus,
        pending: usize,
        current_run_id: Option<String>,
    }
    let running_run = Some("run-deprecation-fixture".to_string());
    let cases = [
        Case {
            id: "judgment-idle",
            status: crate::types::AgentStatus::AwakeIdle,
            pending: 0,
            current_run_id: None,
        },
        Case {
            id: "judgment-pending",
            status: crate::types::AgentStatus::AwakeIdle,
            pending: 3,
            current_run_id: None,
        },
        Case {
            id: "judgment-running",
            status: crate::types::AgentStatus::AwakeRunning,
            pending: 0,
            current_run_id: running_run,
        },
    ];
    for case in &cases {
        host.append_agent_identity(&named_identity(case.id))?;
        let mut state = crate::types::AgentState::new(case.id.to_string());
        state.status = case.status.clone();
        state.pending = case.pending;
        state.current_run_id = case.current_run_id.clone();
        host.runtime_db()
            .agent_states()
            .upsert_for_fixture(&state)?;
    }

    for case in &cases {
        let (_, compact_body) = get(
            app.clone(),
            &format!("/api/agents/{0}/status?detail=compact", case.id),
            true,
        )
        .await;
        let (_, full_body) = get(
            app.clone(),
            &format!("/api/agents/{0}/status?detail=full", case.id),
            true,
        )
        .await;
        let compact: Value = serde_json::from_slice(&compact_body)?;
        let full: Value = serde_json::from_slice(&full_body)?;
        assert_eq!(
            scheduling_judgment(&compact),
            scheduling_judgment(&full),
            "compact and full must agree on scheduling judgment fields for {}",
            case.id
        );
    }

    // Loaded idle runtime: the two detail levels agree through the live path.
    let agent_id = host.config().default_agent_id.clone();
    let runtime = host.default_runtime().await?;
    runtime.wait_for_bootstrap().await?;
    let (_, compact_body) = get(
        app.clone(),
        &format!("/api/agents/{agent_id}/status?detail=compact"),
        true,
    )
    .await;
    let (_, full_body) = get(
        app.clone(),
        &format!("/api/agents/{agent_id}/status?detail=full"),
        true,
    )
    .await;
    let compact: Value = serde_json::from_slice(&compact_body)?;
    let full: Value = serde_json::from_slice(&full_body)?;
    assert_eq!(
        scheduling_judgment(&compact),
        scheduling_judgment(&full),
        "loaded compact and full must agree on scheduling judgment fields"
    );
    drop(runtime);
    host.shutdown().await?;
    Ok(())
}

/// Compare against the parent revision with this test alone applied. Force
/// a first read on every sample, including the old publishing implementation.
#[tokio::test]
#[ignore = "manual cold full status latency comparison"]
async fn cold_summary_status_history() -> Result<()> {
    isolate_operator_environment();
    for history in [1, 100_000] {
        let (_home, host) = super::tests::control_token_test_host();
        host.append_agent_identity(&named_identity(ID))?;
        let mut state = crate::types::AgentState::new(ID.to_owned());
        state.status = crate::types::AgentStatus::Stopped;
        state.turn_index = 42;
        host.runtime_db()
            .agent_states()
            .upsert_for_fixture(&state)?;
        insert_terminal_queue_history(&host, ID, history, 0, 0, 0)?;
        let app = router(AppState::for_tcp(host.clone()));
        let uri = format!("/api/agents/{ID}/status?detail=full");
        let mut samples = Vec::new();
        let mut publications = 0;
        for _ in 0..100 {
            host.runtime_db().transaction(|tx| {
                for table in [
                    "scheduling_domain_current",
                    "task_domain_current",
                    "work_domain_current",
                ] {
                    tx.execute(&format!("DELETE FROM {table} WHERE agent_id=?1"), [ID])?;
                }
                Ok(())
            })?;
            let started = std::time::Instant::now();
            let (code, body) = get(app.clone(), &uri, true).await;
            samples.push(started.elapsed().as_micros());
            assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
            let full: Value = serde_json::from_slice(&body)?;
            assert_eq!(full["agent"]["turn_index"], 42);
            assert!(host.try_get_loaded_runtime(ID).await.is_none());
            publications += host.runtime_db().transaction(|conn| {
                Ok(conn.query_row(
                    "SELECT count(*) FROM scheduling_domain_current WHERE agent_id=?1",
                    [ID],
                    |r| r.get::<_, usize>(0),
                )?)
            })?;
        }
        samples.sort_unstable();
        eprintln!(
            "history={history} n=100 publications={publications} us p50={} p99={} max={}",
            samples[49], samples[98], samples[99]
        );
    }
    Ok(())
}

/// Issue-scale terminal history must not slow or widen the compact read, for
/// both the unloaded and the loaded projection path.
#[tokio::test]
async fn compact_read_ignores_issue_scale_terminal_history() -> Result<()> {
    isolate_operator_environment();
    let (_home, host) = super::tests::control_token_test_host();
    let default_agent = host.ensure_default_agent_identity()?.agent_id;
    host.append_agent_identity(&named_identity(NORMAL))?;
    let mut normal = crate::types::AgentState::new(NORMAL.to_string());
    normal.status = crate::types::AgentStatus::Stopped;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&normal)?;

    // The issue body observed dropped=86803, processed=16804, aborted=2459,
    // quarantined=9 on the affected agent.
    insert_terminal_queue_history(&host, &default_agent, 86_803, 16_804, 2_459, 9)?;
    insert_terminal_queue_history(&host, NORMAL, 20, 10, 2, 0)?;

    let app = router(AppState::for_tcp(host.clone()));
    let events = SummaryEvents::default();
    let _subscriber =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(events.clone()));

    // Unloaded (cold) reads: same current state, normal vs issue-scale history.
    let mut cold_results = std::collections::BTreeMap::new();
    for agent_id in [default_agent.as_str(), NORMAL] {
        let started = std::time::Instant::now();
        let (code, body) = get(app.clone(), &format!("/api/agents/{agent_id}/status"), true).await;
        let elapsed = started.elapsed();
        assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
        let compact = compact_read(&format!("/api/agents/{agent_id}/status"), &body);
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "cold compact read for {agent_id} took {elapsed:?}"
        );
        cold_results.insert(agent_id.to_string(), compact);
    }
    assert_eq!(
        events.0.load(Ordering::Relaxed),
        0,
        "cold compact reads must not build the full summary"
    );
    let normal_compact = cold_results.get(NORMAL).expect("normal read recorded");
    let large_compact = cold_results
        .get(default_agent.as_str())
        .expect("large read recorded");
    assert_eq!(
        scheduling_judgment(normal_compact),
        scheduling_judgment(large_compact),
        "same current state must produce the same compact judgment fields"
    );
    let normal_keys: Vec<&str> = normal_compact
        .as_object()
        .map(|fields| fields.keys().map(String::as_str).collect())
        .unwrap_or_default();
    let large_keys: Vec<&str> = large_compact
        .as_object()
        .map(|fields| fields.keys().map(String::as_str).collect())
        .unwrap_or_default();
    assert_eq!(
        normal_keys, large_keys,
        "issue-scale history must not change the compact shape"
    );

    // Loaded read: the runtime stays loaded and the compact read still skips
    // both the full summary build and any full history scan.
    events.0.store(0, Ordering::Relaxed);
    let runtime = host.default_runtime().await?;
    runtime.wait_for_bootstrap().await?;
    let started = std::time::Instant::now();
    let (code, body) = get(
        app.clone(),
        &format!("/api/agents/{default_agent}/status?detail=compact"),
        true,
    )
    .await;
    let elapsed = started.elapsed();
    assert_eq!(code, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    compact_read(
        &format!("/api/agents/{default_agent}/status?detail=compact"),
        &body,
    );
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "loaded compact read took {elapsed:?}"
    );
    assert_eq!(
        events.0.load(Ordering::Relaxed),
        0,
        "loaded compact reads must not build the full summary"
    );
    drop(runtime);
    host.shutdown().await?;
    Ok(())
}

/// Deprecation must not change authorization: every detail level rejects
/// unauthenticated reads the same way.
#[tokio::test]
async fn unauthorized_status_reads_keep_the_error_contract() -> Result<()> {
    isolate_operator_environment();
    let (_home, host) = super::tests::control_token_test_host();
    host.append_agent_identity(&named_identity(ID))?;
    let mut state = crate::types::AgentState::new(ID.to_string());
    state.status = crate::types::AgentStatus::Stopped;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&state)?;
    let app = router(AppState::for_tcp(host.clone()));

    for uri in [
        format!("/api/agents/{ID}/status"),
        format!("/api/agents/{ID}/status?detail=compact"),
        format!("/api/agents/{ID}/status?detail=full"),
    ] {
        let (code, body) = get(app.clone(), &uri, false).await;
        assert_eq!(
            code,
            StatusCode::UNAUTHORIZED,
            "{uri} should reject unauthenticated reads: {}",
            String::from_utf8_lossy(&body)
        );
    }
    host.shutdown().await?;
    Ok(())
}
