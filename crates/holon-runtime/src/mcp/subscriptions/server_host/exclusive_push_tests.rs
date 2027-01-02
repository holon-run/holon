//! Unit and runtime contract tests for structured stream terminal errors,
//! fallible gap-persistence-before-baseline recovery, and exclusive Push
//! admission/stop-unconfirmed guardrails (`#5619`).

use super::{
    tests::{
        build_host, descriptor, fast_tuning, get_binding, insert_persisted_binding, make_event,
        send_frame, wait_until_async, write_config, FakeMultiplexedFactory, FakeServerState,
        FakeStreamFrame,
    },
    uxc_adapter::{map_stream_rejected, parse_structured_termination},
    EventServerDiscovery, EventServerFactory, EventStreamReader, EventTransportError,
    GapPersistHook, McpServerHost, MultiplexedEventConnection, PollTransportError,
    ServerHostTuning, ServerInstanceKey, ServerInstanceSpec, StreamReadError,
    StructuredStreamErrorCode, StructuredStreamErrorScope,
};

use crate::mcp::{
    subscriptions::{
        exclusive_lease::ExclusiveCollectorCoordinator, source_host::ExclusiveHostKey,
    },
    ExclusiveCollectionPath, PersistedExclusiveSubscriptionMetadata,
    PersistedMcpSubscriptionConfig,
};
use async_trait::async_trait;
use holon_inbox::{BindingStatus, McpSubscriptionFailureKind};
use serde_json::{json, Map, Value};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use tempfile::TempDir;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use uxc_mcp::{
    EventStreamMessage, ListEventsParams, ListEventsResult, PollEventsParams, PollEventsResult,
    StreamEventsParams,
};

#[tokio::test]
async fn live_only_expiry_resumes_then_rebases_and_stops_on_cursorless_rejection() {
    exercise_expiry(ExpiryCase::LiveOnly).await;
}

#[tokio::test]
async fn telegram_resumes_rebases_and_notifies_via_local_wake_after_terminal_exit() {
    exercise_expiry(ExpiryCase::Telegram).await;
}

#[tokio::test]
async fn telegram_brief_active_then_eof_marks_recovery_degraded_and_notifies() {
    exercise_expiry(ExpiryCase::TelegramEof).await;
}

#[tokio::test]
async fn telegram_pause_while_pump_exits_survives_recovery_disconnect() {
    exercise_expiry(ExpiryCase::TelegramPause).await;
}

#[tokio::test]
async fn telegram_shutdown_drains_pending_recovery_notice() {
    exercise_expiry(ExpiryCase::TelegramShutdown).await;
}

enum ExpiryCase {
    LiveOnly,
    Telegram,
    TelegramEof,
    TelegramPause,
    TelegramShutdown,
}

async fn exercise_expiry(case: ExpiryCase) {
    use super::tests::{entry_count, persist_fixture};
    use crate::mcp::{McpSubscriptionReasonCode as Reason, McpSubscriptionRecovery as Recovery};
    use axum::{
        routing::{get, post},
        Json, Router,
    };

    let telegram = !matches!(case, ExpiryCase::LiveOnly);
    let event = if telegram {
        "telegram.bot.updates"
    } else {
        "feishu.mentions"
    };
    const WAIT: Duration = Duration::from_secs(8);
    let app = Router::new()
        .route(
            "/bot42:test/getMe",
            post(|| async { Json(json!({"ok":true,"result":{"id":42,"is_bot":true}})) }),
        )
        .route(
            "/open-apis/auth/v3/tenant_access_token/internal",
            post(|| async {
                Json(json!({"code":0,"tenant_access_token":"test-token","expire":7200}))
            }),
        )
        .route(
            "/open-apis/bot/v3/info",
            get(|| async { Json(json!({"code":0,"bot":{"open_id":"ou_verified_bot_001"}})) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let tmp = TempDir::new().unwrap();
    let mut connectors = push_test_connectors("fs", event);
    connectors["instances"]["fs"]["program"] = json!("agentinbox-feishu-mcp");
    connectors["instances"]["fs"]["env"] = json!({
        "FEISHU_APP_ID":"cli_test", "FEISHU_APP_SECRET":"test-secret",
        "FEISHU_API_BASE":format!("http://{addr}/open-apis")
    });
    if telegram {
        connectors["instances"]["fs"]["program"] = json!("agentinbox-telegram-mcp");
        connectors["instances"]["fs"]["env"] = json!({
            "TELEGRAM_BOT_TOKEN":"42:test", "TELEGRAM_API_BASE":format!("http://{addr}")
        });
    }
    write_config(tmp.path(), connectors);
    let host = build_host(tmp.path());
    let state = FakeServerState::new(vec![descriptor(event, &["push"], None)]);
    let hook = Arc::new(FailingGapHook {
        should_fail: AtomicBool::new(true),
        attempts: AtomicUsize::new(0),
    });
    let mut tuning = fast_tuning(8);
    tuning.initial_restart_backoff = Duration::from_millis(100);
    // The outage starts at rejection. The two forced persistence retries
    // and the first reopen alone take 100 + 200 + 100 ms.
    const WINDOW: Duration = Duration::from_secs(2);
    tuning.max_restart_backoff = WINDOW;
    tuning.gap_persist_hook = Some(hook.clone());
    host.inner
        .mcp_host
        .server_host
        .configure_for_test(FakeMultiplexedFactory::new(state.clone()), tuning);
    let mut config = PersistedMcpSubscriptionConfig {
        connector_id: "fs".into(),
        event_name: event.into(),
        arguments: Map::new(),
        delivery_mode: "push".into(),
        retire_on_terminal: false,
        expires_at: None,
        filters: None,
        exclusive: Some(PersistedExclusiveSubscriptionMetadata {
            exclusive_host_key: format!(
                "host:v1:feishu-mcp:127.0.0.1%3A{}:feishu_app:cli_test",
                addr.port()
            ),
            stream_key: "push:v1:feishu-mcp:test".into(),
            trusted_provider_id: "feishu-mcp".into(),
            recovery_mode: "live_only".into(),
            intake_scope_digest: "sha256:test".into(),
            collection_path: Some(ExclusiveCollectionPath::StandardPush),
            pre_migration_poll_interval_secs: None,
            pre_migration_stream_key: None,
        }),
    };
    if telegram {
        let ex = config.exclusive.as_mut().unwrap();
        ex.exclusive_host_key = format!(
            "host:v1:telegram-mcp:127.0.0.1%3A{}:telegram_bot:42",
            addr.port()
        );
        ex.trusted_provider_id = "telegram-mcp".into();
        ex.stream_key = "push:v1:telegram-mcp:test".into();
        ex.recovery_mode = "offset".into();
    }
    let id = holon_inbox::mcp_subscription_binding_id("default", "fs", event, "{}");
    let binding = persist_fixture(&host, "default", id.clone(), &config, Some("old-secret")).await;
    let spawn = |cancel| {
        tokio::spawn(super::run_hosted_stream_worker(
            host.clone(),
            "default".into(),
            id.clone(),
            binding.generation,
            config.clone(),
            cancel,
        ))
    };
    let data =
        json!({"code":"CURSOR_EXPIRED","scope":"stream","retryable":false,"raw":"test-secret"});
    let reject = || EventTransportError::CursorExpired {
        summary: "test-secret".into(),
        termination: parse_structured_termination(Some(-32000), Some(&data), None),
    };
    let doctor = || async {
        let rows = host
            .mcp_subscription_diagnostics("default", Some(&id))
            .await
            .unwrap();
        assert!(!serde_json::to_string(&rows).unwrap().contains("secret"));
        rows.into_iter().next().unwrap().diagnosis
    };
    let active = |sid, cursor: &str| {
        send_frame(
            &state,
            sid,
            FakeStreamFrame::Msg(EventStreamMessage::Active {
                cursor: Some(cursor.into()),
                truncated: false,
                heartbeat_ms: Some(1000),
            }),
        )
    };
    let opened = |n: usize| {
        let state = state.clone();
        async move {
            wait_until_async(WAIT, || async {
                state.lock().unwrap().opened_streams.len() == n
            })
            .await;
            let sid = state.lock().unwrap().opened_streams[n - 1].stream_id;
            sid
        }
    };
    state.lock().unwrap().next_open_errors.push_back(reject());
    let cancel = CancellationToken::new();
    let worker = spawn(cancel.clone());
    wait_until_async(WAIT, || async {
        hook.attempts.load(Ordering::SeqCst) >= 2 || worker.is_finished()
    })
    .await;
    let before = get_binding(&host, "default", &id).await;
    assert_eq!(before.remote_checkpoint.as_deref(), Some("old-secret"));
    assert!(!before.gap_detected);
    assert_eq!(
        state.lock().unwrap().attempted_cursors,
        [Some("old-secret".into())],
        "{:?}",
        before.last_error
    );
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    if matches!(case, ExpiryCase::TelegramPause) {
        state.lock().unwrap().next_cancel_barrier = Some((entered.clone(), release.clone()));
    }
    hook.should_fail.store(false, Ordering::SeqCst);
    let sid = opened(1usize).await;
    let after = get_binding(&host, "default", &id).await;
    assert!(after.gap_detected && after.remote_checkpoint.is_none());
    assert_eq!(after.spec.status, BindingStatus::Degraded);
    let diagnosis = doctor().await;
    assert_eq!(diagnosis.reason_code, Reason::CursorExpired);
    assert_eq!(diagnosis.automatic_recovery, Recovery::Possible);
    assert!(!after.last_error.unwrap().contains("secret"));
    let health = "local:mcp-health:default";
    if matches!(case, ExpiryCase::TelegramShutdown) {
        cancel.cancel();
        worker.await.unwrap();
        host.shutdown_mcp_host().await;
        tokio::time::sleep(WINDOW).await;
        assert_eq!(entry_count(&host, "default", health).await, 0);
        server.abort();
        return;
    }
    active(sid, "new");
    if matches!(case, ExpiryCase::TelegramPause) {
        wait_until_async(WAIT, || async {
            get_binding(&host, "default", &id).await.spec.status == BindingStatus::Active
        })
        .await;
        send_frame(
            &state,
            sid,
            FakeStreamFrame::Msg(EventStreamMessage::Terminated),
        );
        tokio::time::timeout(WAIT, entered.notified())
            .await
            .unwrap();
        let bid = id.clone();
        host.with_inbox(move |store| {
            store.retire_mcp_subscription_binding(
                holon_inbox::BindingScope {
                    owner_agent_id: "default",
                    binding_id: &bid,
                    generation: binding.generation,
                },
                Some(holon_inbox::BindingStopReason::Expired),
                None,
                chrono::Utc::now(),
            )
        })
        .await
        .unwrap();
        release.notify_one();
        tokio::time::timeout(WAIT, worker).await.unwrap().unwrap();
        let paused = get_binding(&host, "default", &id).await;
        assert_eq!(paused.spec.status, BindingStatus::Paused);
        assert_eq!(
            paused.stop_reason,
            Some(holon_inbox::BindingStopReason::Expired)
        );
        assert_eq!(paused.remote_checkpoint.as_deref(), Some("new"));
        assert_eq!(entry_count(&host, "default", health).await, 0);
        server.abort();
        return;
    }
    if matches!(case, ExpiryCase::TelegramEof) {
        // Leave the replacement stream waiting for /active: a brief handshake
        // without business progress must not clear the outage.
        send_frame(&state, sid, FakeStreamFrame::Eof);
        opened(2).await;
        let offline = get_binding(&host, "default", &id).await;
        assert_eq!(offline.remote_checkpoint.as_deref(), Some("new"));
        assert_eq!(offline.spec.status, BindingStatus::Degraded);
        assert!(offline.gap_detected);
        wait_until_async(WAIT, || async {
            entry_count(&host, "default", health).await == 1
        })
        .await;
        cancel.cancel();
        worker.await.unwrap();
        server.abort();
        return;
    }
    send_frame(
        &state,
        sid,
        FakeStreamFrame::Msg(EventStreamMessage::Event(make_event(
            "e1",
            event,
            Some("next"),
        ))),
    );
    wait_until_async(WAIT, || async {
        entry_count(&host, "default", &id).await == 1
    })
    .await;
    let recovered = get_binding(&host, "default", &id).await;
    assert!(recovered.gap_detected && recovered.last_error.is_none());
    assert_eq!(recovered.generation, binding.generation);
    assert_eq!(doctor().await.reason_code, Reason::Healthy);
    assert!(doctor().await.next_step.contains("gap"));
    assert_eq!(entry_count(&host, "default", health).await, 0);
    cancel.cancel();
    worker.await.unwrap();

    // A historical gap never suppresses a valid resume. Expire the new
    // cursor online, then lose the worker before /active on its replacement.
    let cancel = CancellationToken::new();
    let worker = spawn(cancel.clone());
    let mut sid = opened(2).await;
    let online_error = if telegram {
        json!({"code":"CURSOR_EXPIRED","scope":"subscription","retryable":false})
    } else {
        data.clone()
    };
    // A flapping stream that reaches /active but commits no events must
    // not reset the expiry backoff on every successful handshake.
    for (n, delay_ms) in [(3, 100), (4, 200), (5, 400)] {
        let started = Instant::now();
        active(sid, "online");
        if telegram {
            // Re-delivery at the /active cursor neither inserts a row nor
            // advances progress. It must not reset the 100/200/400ms backoff.
            send_frame(
                &state,
                sid,
                FakeStreamFrame::Msg(EventStreamMessage::Event(make_event(
                    "e1",
                    event,
                    Some("online"),
                ))),
            );
        }
        send_frame(
            &state,
            sid,
            FakeStreamFrame::Err(map_stream_rejected(-32000, None, Some(&online_error))),
        );
        sid = opened(n).await;
        assert!(started.elapsed() >= Duration::from_millis(delay_ms));
    }
    cancel.cancel();
    worker.await.unwrap();
    if telegram {
        // Simulate losing all in-process incident state between the durable
        // gap commit and a terminal rejection on the next cursorless open.
        host.inner
            .mcp_host
            .server_host
            .inner
            .recovery_notices
            .progress(&super::recovery_notice::Key::new(
                "default",
                &id,
                binding.generation,
            ));
    }
    state.lock().unwrap().next_open_errors.push_back(reject());
    tokio::time::timeout(WAIT, spawn(CancellationToken::new()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        state.lock().unwrap().attempted_cursors,
        [
            Some("old-secret".into()),
            None,
            Some("next".into()),
            None,
            None,
            None,
            None
        ]
    );
    let stopped = doctor().await;
    assert_eq!(stopped.reason_code, Reason::CursorExpired);
    assert_eq!(stopped.automatic_recovery, Recovery::NotPossible);
    assert!(stopped.next_step.contains("idempotent"));
    assert_eq!(entry_count(&host, "default", &id).await, 1);
    if telegram {
        wait_until_async(WAIT, || async {
            entry_count(&host, "default", health).await == 1
        })
        .await;
        let page = host
            .with_inbox(|store| {
                store.read_entries(
                    "default",
                    holon_inbox::ReadQuery::default(),
                    chrono::Utc::now(),
                )
            })
            .await
            .unwrap();
        assert_eq!(page.entries.len(), 2);
        let alert = &page.entries[1].latest;
        assert_eq!(alert.source, "holon.inbox");
        assert!(alert.summary.contains(&id) && alert.summary.contains("holon inbox sub doctor"));
        assert!(!format!("{alert:?}").contains("secret"));
        let _owner = host.default_runtime().await.unwrap();
        host.spawn_inbox_wake_bridge();
        host.notify_inbox_wake();
        wait_until_async(WAIT, || async {
            host.with_inbox(|store| Ok(store.agent_status("default")?.discharged_position == 2))
                .await
                .unwrap()
        })
        .await;
        host.shutdown_inbox_wake_bridge().await;
    } else {
        assert_eq!(entry_count(&host, "default", health).await, 0);
    }
    server.abort();
}

#[test]
fn structured_termination_parses_closed_fields_and_ignores_untrusted_data_keys() {
    let term = parse_structured_termination(
        Some(-32602),
        Some(&json!({
            "schemaVersion": 1,
            "code": "INVALID_CURSOR",
            "scope": "subscription",
            "retryable": false
        })),
        None,
    )
    .expect("structured termination");
    assert_eq!(term.code, StructuredStreamErrorCode::InvalidCursor);
    assert_eq!(term.scope, Some(StructuredStreamErrorScope::Subscription));
    assert!(!term.retryable);
    assert_eq!(term.retry_after_ms, None);

    // Mid-stream GET_UPDATES_CONFLICT preserves host scope, retryable, and retryAfterMs.
    let conflict = map_stream_rejected(
        -32000,
        None,
        Some(&json!({
            "schemaVersion": 1,
            "code": "GET_UPDATES_CONFLICT",
            "scope": "host",
            "retryable": true,
            "retryAfterMs": 2000
        })),
    );
    match conflict {
        StreamReadError::StreamFailed {
            summary,
            kind,
            retryable,
            cursor_expired,
            termination: Some(term),
        } => {
            assert_eq!(kind, Some(McpSubscriptionFailureKind::UpstreamConflict));
            assert!(retryable);
            assert!(!cursor_expired);
            assert_eq!(term.code, StructuredStreamErrorCode::GetUpdatesConflict);
            assert_eq!(term.scope, Some(StructuredStreamErrorScope::Host));
            assert_eq!(term.retry_after_ms, Some(2000));
            assert!(summary.contains("GET_UPDATES_CONFLICT"));
            assert!(summary.contains("scope=host"));
        }
        other => panic!("unexpected conflict mapping: {other:?}"),
    }

    // Mid-stream CURSOR_EXPIRED (single-stream overflow) preserves subscription scope.
    let expired = map_stream_rejected(
        -32000,
        None,
        Some(&json!({
            "schemaVersion": 1,
            "code": "CURSOR_EXPIRED",
            "scope": "subscription",
            "retryable": false,
            "secret": "RAW_SECRET_MUST_NOT_APPEAR"
        })),
    );
    match expired {
        StreamReadError::StreamFailed {
            summary,
            kind,
            retryable,
            cursor_expired,
            termination: Some(term),
        } => {
            assert_eq!(kind, Some(McpSubscriptionFailureKind::CursorExpired));
            assert!(!retryable);
            assert!(cursor_expired);
            assert_eq!(term.code, StructuredStreamErrorCode::CursorExpired);
            assert_eq!(term.scope, Some(StructuredStreamErrorScope::Subscription));
            assert!(!summary.contains("RAW_SECRET_MUST_NOT_APPEAR"));
        }
        other => panic!("unexpected cursor_expired mapping: {other:?}"),
    }
}

struct FailingGapHook {
    should_fail: AtomicBool,
    attempts: AtomicUsize,
}

#[async_trait]
impl GapPersistHook for FailingGapHook {
    async fn before_persist_gap(
        &self,
        _binding_id: &str,
        _reason: &str,
    ) -> Result<(), &'static str> {
        self.attempts.fetch_add(1, Ordering::SeqCst);
        if self.should_fail.load(Ordering::SeqCst) {
            Err("injected gap db write failure")
        } else {
            Ok(())
        }
    }
}

fn push_test_connectors(connector_id: &str, event_name: &str) -> Value {
    json!({
        "instances": {
            connector_id: {
                "enabled": true,
                "transport": "stdio",
                "program": "fake-push-mcp",
                "args": []
            }
        },
        "bindings": [{
            "agent_id": "default",
            "connector_id": connector_id,
            "events": [{
                "event_name": event_name,
                "allowed_delivery": ["push"]
            }],
            "tools": []
        }]
    })
}

#[tokio::test]
async fn invalid_cursor_preserves_scene_without_gap_or_retry_and_refuses_baseline_reset() {
    let tmp = TempDir::new().unwrap();
    write_config(tmp.path(), push_test_connectors("srv", "demo.events"));
    let host = build_host(tmp.path());

    let fake_state = FakeServerState::new(vec![descriptor("demo.events", &["push"], None)]);
    host.inner.mcp_host.server_host.configure_for_test(
        FakeMultiplexedFactory::new(fake_state.clone()),
        fast_tuning(8),
    );

    // Inject structured INVALID_CURSOR (ignoring untrusted message text).
    fake_state
        .lock()
        .unwrap()
        .next_open_errors
        .push_back(EventTransportError::StreamRejected {
        summary:
            "MCP events/stream rejected (JSON-RPC -32602): code=INVALID_CURSOR, scope=subscription"
                .to_owned(),
        kind: Some(McpSubscriptionFailureKind::InvalidConfiguration),
        retryable: false,
        termination: parse_structured_termination(
            Some(-32602),
            Some(&json!({
                "schemaVersion": 1,
                "code": "INVALID_CURSOR",
                "scope": "subscription",
                "retryable": false
            })),
            None,
        ),
    });

    let binding = insert_persisted_binding(
        &host,
        "default",
        "srv",
        "demo.events",
        "push",
        Map::new(),
        Some("bad-cursor-123"),
    )
    .await;
    let sub_cfg: PersistedMcpSubscriptionConfig =
        serde_json::from_value(binding.spec.config.clone()).unwrap();
    let cancel = CancellationToken::new();
    let handle = tokio::spawn(super::run_hosted_stream_worker(
        host.clone(),
        "default".to_owned(),
        binding.spec.binding_id.clone(),
        binding.generation,
        sub_cfg,
        cancel.clone(),
    ));
    handle.await.unwrap();

    let after = get_binding(&host, "default", &binding.spec.binding_id).await;
    assert_eq!(after.spec.status, BindingStatus::Degraded);
    assert!(
        !after.gap_detected,
        "INVALID_CURSOR must preserve scene without marking gap_detected"
    );
    assert_eq!(
        after.remote_checkpoint.as_deref(),
        Some("bad-cursor-123"),
        "INVALID_CURSOR must preserve the existing remote_checkpoint"
    );
    assert_eq!(
        fake_state.lock().unwrap().opened_streams.len(),
        0,
        "INVALID_CURSOR must not retry or open a fresh stream"
    );

    // Explicit baseline re-establishment MUST REFUSE because gap_detected is false.
    let err = host
        .mcp_reestablish_subscription_baseline("default", &binding.spec.binding_id)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("no persisted gap"));

    host.shutdown_mcp_host().await;
    drop(tmp);
}

#[tokio::test]
async fn gap_persistence_failure_blocks_baseline_reset_until_gap_durably_persisted() {
    let tmp = TempDir::new().unwrap();
    write_config(tmp.path(), push_test_connectors("srv", "demo.events"));
    let host = build_host(tmp.path());

    let fake_state = FakeServerState::new(vec![descriptor("demo.events", &["push"], None)]);
    let gap_hook = Arc::new(FailingGapHook {
        should_fail: AtomicBool::new(true),
        attempts: AtomicUsize::new(0),
    });
    let mut tuning: ServerHostTuning = fast_tuning(8);
    tuning.gap_persist_hook = Some(gap_hook.clone());
    host.inner
        .mcp_host
        .server_host
        .configure_for_test(FakeMultiplexedFactory::new(fake_state.clone()), tuning);

    // 1. CURSOR_EXPIRED with failing gap persistence -> MUST NOT skip gap,
    //    MUST preserve old cursor, MUST NOT open fresh baseline stream.
    fake_state
        .lock()
        .unwrap()
        .next_open_errors
        .push_back(EventTransportError::CursorExpired {
            summary:
                "MCP events/stream rejected (JSON-RPC -32000): code=CURSOR_EXPIRED, scope=stream"
                    .to_owned(),
            termination: parse_structured_termination(
                Some(-32000),
                Some(&json!({
                    "schemaVersion": 1,
                    "code": "CURSOR_EXPIRED",
                    "scope": "stream",
                    "retryable": false
                })),
                None,
            ),
        });

    let binding = insert_persisted_binding(
        &host,
        "default",
        "srv",
        "demo.events",
        "push",
        Map::new(),
        Some("expired-cursor-v1"),
    )
    .await;
    let sub_cfg: PersistedMcpSubscriptionConfig =
        serde_json::from_value(binding.spec.config.clone()).unwrap();
    let cancel = CancellationToken::new();
    let handle = tokio::spawn(super::run_hosted_stream_worker(
        host.clone(),
        "default".to_owned(),
        binding.spec.binding_id.clone(),
        binding.generation,
        sub_cfg,
        cancel.clone(),
    ));

    // While gap persistence is failing, the worker MUST record Degraded +
    // last_error (never leaving the binding Active with no error), preserve
    // old cursor, NOT open a fresh baseline, and retry persisting the gap!
    wait_until_async(Duration::from_secs(5), || {
        let host = host.clone();
        let bid = binding.spec.binding_id.clone();
        let hook = gap_hook.clone();
        async move {
            let b = get_binding(&host, "default", &bid).await;
            hook.attempts.load(Ordering::SeqCst) >= 2
                && b.spec.status == BindingStatus::Degraded
                && b.last_error.is_some()
        }
    })
    .await;

    let after_fail = get_binding(&host, "default", &binding.spec.binding_id).await;
    assert_eq!(after_fail.spec.status, BindingStatus::Degraded);
    assert!(after_fail.last_error.is_some());
    assert!(
        !after_fail.gap_detected,
        "failed gap DB write must not pretend gap was persisted"
    );
    assert_eq!(
        after_fail.remote_checkpoint.as_deref(),
        Some("expired-cursor-v1"),
        "failed gap DB write must preserve old cursor"
    );
    assert_eq!(
        fake_state.lock().unwrap().opened_streams.len(),
        0,
        "must never open fresh baseline stream after failed gap persistence"
    );
    // Explicit baseline reset MUST REFUSE when gap was not persisted.
    assert!(host
        .mcp_reestablish_subscription_baseline("default", &binding.spec.binding_id)
        .await
        .is_err());

    // 2. Allow gap persistence to succeed -> the same worker retries and
    //    durably persists the gap without ever retrying the expired cursor,
    //    then exits cleanly!
    gap_hook.should_fail.store(false, Ordering::SeqCst);
    handle.await.unwrap();

    let after_gap = get_binding(&host, "default", &binding.spec.binding_id).await;
    assert!(after_gap.gap_detected);
    assert_eq!(after_gap.spec.status, BindingStatus::Degraded);
    assert_eq!(
        after_gap.remote_checkpoint.as_deref(),
        Some("expired-cursor-v1"),
        "persisting gap must preserve old checkpoint until explicit baseline"
    );
    assert_eq!(
        fake_state.lock().unwrap().opened_streams.len(),
        0,
        "must never retry the expired cursor"
    );

    // 3. Explicit baseline re-establishment now succeeds, opens with cursor=None,
    //    commits fresh baseline cursor & new event while retaining gap_detected=true!
    host.mcp_reestablish_subscription_baseline("default", &binding.spec.binding_id)
        .await
        .expect("explicit baseline re-establishment succeeds after durable gap");

    wait_until_async(Duration::from_secs(5), || {
        let st = fake_state.clone();
        async move { st.lock().unwrap().opened_streams.len() == 1 }
    })
    .await;

    let stream_rec = fake_state.lock().unwrap().opened_streams[0].clone();
    assert_eq!(
        stream_rec.cursor, None,
        "explicit baseline re-establishment must open with cursor=None"
    );

    send_frame(
        &fake_state,
        stream_rec.stream_id,
        FakeStreamFrame::Msg(EventStreamMessage::Active {
            cursor: Some("fresh-baseline-cur-1".to_owned()),
            truncated: false,
            heartbeat_ms: Some(30_000),
        }),
    );
    send_frame(
        &fake_state,
        stream_rec.stream_id,
        FakeStreamFrame::Msg(EventStreamMessage::Event(make_event(
            "post-gap-ev-1",
            "demo.events",
            Some("fresh-baseline-cur-2"),
        ))),
    );

    wait_until_async(Duration::from_secs(5), || {
        let host = host.clone();
        let bid = binding.spec.binding_id.clone();
        async move {
            let b = get_binding(&host, "default", &bid).await;
            b.spec.status == BindingStatus::Active
                && b.remote_checkpoint.as_deref() == Some("fresh-baseline-cur-2")
        }
    })
    .await;

    let final_binding = get_binding(&host, "default", &binding.spec.binding_id).await;
    assert!(
        final_binding.gap_detected,
        "historical gap flag must remain visible after fresh baseline"
    );

    // S1: Once the binding is healthy Active again, reestablish_subscription_baseline
    // MUST REFUSE even though `gap_detected` remains sticky!
    let err = host
        .mcp_reestablish_subscription_baseline("default", &binding.spec.binding_id)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("must be degraded"),
        "healthy Active binding must refuse baseline reset, got: {err}"
    );

    host.shutdown_mcp_host().await;
    drop(tmp);
}

#[test]
fn map_stream_rejected_without_code_respects_data_retryable_false() {
    match map_stream_rejected(-32001, None, Some(&json!({"retryable": false}))) {
        StreamReadError::StreamFailed {
            retryable,
            termination,
            ..
        } => {
            assert!(!retryable, "data.retryable=false must be respected");
            assert!(termination.as_ref().is_some_and(|t| !t.retryable));
        }
        other => panic!("unexpected mapping: {other:?}"),
    }
    match map_stream_rejected(-32001, None, Some(&json!({"retryable": true}))) {
        StreamReadError::StreamFailed { retryable, .. } => {
            assert!(retryable);
        }
        other => panic!("unexpected mapping: {other:?}"),
    }
}

struct BlockingCloseConnection {
    allow_close: Arc<AtomicBool>,
    release_close: Arc<Notify>,
    close_started: Arc<Notify>,
}

#[async_trait]
impl MultiplexedEventConnection for BlockingCloseConnection {
    async fn discover(&self) -> Result<EventServerDiscovery, EventTransportError> {
        Ok(EventServerDiscovery {
            events_capable: true,
            server_name: None,
            server_version: None,
        })
    }

    async fn list_events_page(
        &self,
        _params: ListEventsParams,
    ) -> Result<ListEventsResult, EventTransportError> {
        Ok(serde_json::from_value(json!({"events": []})).unwrap())
    }

    async fn open_stream(
        &self,
        _params: StreamEventsParams,
    ) -> Result<Box<dyn EventStreamReader>, EventTransportError> {
        Err(EventTransportError::ConnectionLost {
            summary: "unused".into(),
            kind: None,
        })
    }

    async fn poll_events(
        &self,
        _params: PollEventsParams,
    ) -> Result<PollEventsResult, PollTransportError> {
        Err(PollTransportError::ConnectionLost {
            summary: "unused".into(),
            kind: None,
        })
    }

    async fn close(&self) -> Result<(), EventTransportError> {
        self.close_started.notify_waiters();
        while !self.allow_close.load(Ordering::SeqCst) {
            let notified = self.release_close.notified();
            if self.allow_close.load(Ordering::SeqCst) {
                break;
            }
            notified.await;
        }
        Ok(())
    }
}

struct BlockingCloseFactory {
    allow_close: Arc<AtomicBool>,
    release_close: Arc<Notify>,
    close_started: Arc<Notify>,
}

#[async_trait]
impl EventServerFactory for BlockingCloseFactory {
    async fn connect(
        &self,
        _spec: &ServerInstanceSpec,
    ) -> Result<Box<dyn MultiplexedEventConnection>, EventTransportError> {
        Ok(Box::new(BlockingCloseConnection {
            allow_close: self.allow_close.clone(),
            release_close: self.release_close.clone(),
            close_started: self.close_started.clone(),
        }))
    }
}

fn test_spec(connector_id: &str, tag: u8) -> ServerInstanceSpec {
    let key = ServerInstanceKey {
        connector_id: connector_id.to_owned(),
        resolved_version_digest: [tag; 32],
        transport_config_digest: [tag; 32],
        credential_identity_digest: [tag; 32],
        effective_auth_digest: [tag; 32],
        execution_env_digest: [tag; 32],
    };
    ServerInstanceSpec {
        key,
        home_dir: PathBuf::from("/tmp"),
        connector_id: connector_id.to_owned(),
        transport_kind: "stdio",
        installation: serde_json::from_value(json!({
            "enabled": true,
            "transport": "stdio",
            "program": "fake",
            "args": []
        }))
        .unwrap(),
        credential_lock: Arc::new(tokio::sync::Mutex::new(Default::default())),
        credential_profile: None,
        credential_revision: None,
        isolation_context: "test".into(),
    }
}

#[tokio::test]
async fn evict_confirmed_retains_tombstone_shares_signal_and_auto_recovers_stop_unconfirmed() {
    let allow_close = Arc::new(AtomicBool::new(false));
    let release_close = Arc::new(Notify::new());
    let close_started = Arc::new(Notify::new());
    let coord = ExclusiveCollectorCoordinator::new();
    let server_host = McpServerHost::with_exclusive_coordinator(
        Arc::new(BlockingCloseFactory {
            allow_close: allow_close.clone(),
            release_close: release_close.clone(),
            close_started: close_started.clone(),
        }),
        fast_tuning(8),
        coord.clone(),
    );

    let host_key =
        ExclusiveHostKey::from_verified_parts("telegram-mcp", "127.0.0.1:1", "telegram_bot", "42")
            .unwrap();
    let spec1 = test_spec("tg-slow", 1);
    let spec2 = test_spec("tg-slow", 2);
    let key1 = spec1.key.clone();

    // Acquire exclusive Push lease + two shared InstanceLease holders on key1,
    // plus a second instance key2 on the same connector to verify single-deadline eviction.
    let ex1 = coord.acquire_standard_push(&host_key, &key1).unwrap();
    let ex2 = coord.acquire_standard_push(&host_key, &key1).unwrap();
    let lease1 = server_host.acquire(spec1);
    let lease2 = server_host.acquire(test_spec("tg-slow", 1));
    let lease_other = server_host.acquire(spec2);

    // Wait until supervisor connects (epoch >= 1).
    wait_until_async(Duration::from_secs(2), || {
        let host = server_host.clone();
        async move { host.snapshot().total_connects >= 2 }
    })
    .await;

    // Concurrent evict_instance_confirmed from two callers while close() is hung:
    // NEITHER caller may get a false `true`, and tombstone MUST remain registered!
    let ev1 = tokio::spawn({
        let h = server_host.clone();
        let k = key1.clone();
        async move {
            h.evict_instance_confirmed(&k, Duration::from_millis(80))
                .await
        }
    });
    let ev2 = tokio::spawn({
        let h = server_host.clone();
        let k = key1.clone();
        async move {
            h.evict_instance_confirmed(&k, Duration::from_millis(80))
                .await
        }
    });
    assert!(
        !ev1.await.unwrap(),
        "caller 1 must observe unconfirmed stop"
    );
    assert!(
        !ev2.await.unwrap(),
        "concurrent caller 2 must NOT get a false true while supervisor is still stopping"
    );
    assert!(server_host.has_stopping_instance(&key1));

    // Both holders releasing their InstanceLease while retired must ALSO observe false.
    assert!(!lease1.release_confirmed(Duration::from_millis(40)).await);
    assert!(!lease2.release_confirmed(Duration::from_millis(40)).await);

    // Mark exclusive push lease unconfirmed (both holders exit).
    ex1.mark_stop_unconfirmed();
    ex2.mark_stop_unconfirmed();
    assert!(coord.is_stop_unconfirmed(&host_key));

    // evict_connector_confirmed across 2 stuck instances must respect ONE
    // shared timeout deadline (not 2 * timeout).
    let start = Instant::now();
    let conn_ok = server_host
        .evict_connector_confirmed("tg-slow", Duration::from_millis(200))
        .await;
    assert!(!conn_ok);
    assert!(
        start.elapsed() < Duration::from_millis(360),
        "evict_connector_confirmed must use a single shared deadline, took {:?}",
        start.elapsed()
    );
    drop(lease_other);

    // R2-B7: While stopping tombstone is still active for key1, try_acquire MUST
    // fail closed with Err(()) instead of opening a parallel replacement!
    assert!(
        server_host.try_acquire(test_spec("tg-slow", 1)).is_err(),
        "try_acquire must refuse while stopping tombstone is live"
    );

    // Now unblock close() -> SupervisorExitGuard finishes, removes tombstone,
    // AND automatically recovers `StopUnconfirmed` back to `Vacant`!
    allow_close.store(true, Ordering::SeqCst);
    release_close.notify_waiters();
    assert!(
        server_host
            .wait_stopping_confirmed(&key1, Duration::from_secs(2))
            .await
    );
    wait_until_async(Duration::from_secs(2), || {
        let c = coord.clone();
        let hk = host_key.clone();
        async move { !c.is_stop_unconfirmed(&hk) }
    })
    .await;
    assert!(!coord.is_stop_unconfirmed(&host_key));
    assert!(!server_host.has_stopping_instance(&key1));

    // Once stopping completes and tombstone is cleared, try_acquire succeeds again.
    let reacquired = server_host
        .try_acquire(test_spec("tg-slow", 1))
        .expect("try_acquire succeeds after stopping completes");
    drop(reacquired);
    release_close.notify_waiters();
    server_host.shutdown().await;
}

#[tokio::test]
async fn structured_host_scope_error_triggers_shared_connection_recovery() {
    let tmp = TempDir::new().unwrap();
    write_config(tmp.path(), push_test_connectors("srv", "demo.events"));
    let host = build_host(tmp.path());

    let fake_state = FakeServerState::new(vec![descriptor("demo.events", &["push"], None)]);
    host.inner.mcp_host.server_host.configure_for_test(
        FakeMultiplexedFactory::new(fake_state.clone()),
        fast_tuning(8),
    );

    // Inject a retryable scope=host error on first open_stream -> MUST trigger
    // shared connection close + reconnect (total_connects >= 2).
    fake_state
        .lock()
        .unwrap()
        .next_open_errors
        .push_back(EventTransportError::StreamRejected {
        summary:
            "MCP events/stream rejected (JSON-RPC -32000): code=UPSTREAM_UNAVAILABLE, scope=host"
                .to_owned(),
        kind: Some(McpSubscriptionFailureKind::TemporaryNetworkFailure),
        retryable: true,
        termination: parse_structured_termination(
            Some(-32000),
            Some(&json!({
                "schemaVersion": 1,
                "code": "UPSTREAM_UNAVAILABLE",
                "scope": "host",
                "retryable": true
            })),
            None,
        ),
    });

    let binding = insert_persisted_binding(
        &host,
        "default",
        "srv",
        "demo.events",
        "push",
        Map::new(),
        None,
    )
    .await;
    let sub_cfg: PersistedMcpSubscriptionConfig =
        serde_json::from_value(binding.spec.config.clone()).unwrap();
    let cancel = CancellationToken::new();
    let handle = tokio::spawn(super::run_hosted_stream_worker(
        host.clone(),
        "default".to_owned(),
        binding.spec.binding_id.clone(),
        binding.generation,
        sub_cfg,
        cancel.clone(),
    ));

    wait_until_async(Duration::from_secs(5), || {
        let host = host.clone();
        let st = fake_state.clone();
        async move {
            host.mcp_server_host().snapshot().total_connects >= 2
                && st.lock().unwrap().opened_streams.len() == 1
        }
    })
    .await;

    cancel.cancel();
    handle.await.unwrap();
    host.shutdown_mcp_host().await;
    drop(tmp);
}

#[tokio::test]
async fn exclusive_metadata_on_unknown_source_fails_closed() {
    let tmp = TempDir::new().unwrap();
    write_config(
        tmp.path(),
        push_test_connectors("custom-srv", "demo.events"),
    );
    let host = build_host(tmp.path());

    let fake_state = FakeServerState::new(vec![descriptor("demo.events", &["push"], None)]);
    host.inner.mcp_host.server_host.configure_for_test(
        FakeMultiplexedFactory::new(fake_state.clone()),
        fast_tuning(8),
    );

    let binding = insert_persisted_binding(
        &host,
        "default",
        "custom-srv",
        "demo.events",
        "push",
        Map::new(),
        None,
    )
    .await;
    let mut sub_cfg: PersistedMcpSubscriptionConfig =
        serde_json::from_value(binding.spec.config.clone()).unwrap();
    // S7: Persisted exclusive ResolveCollect metadata on an unknown source MUST
    // fail closed (never match `(None, _)` and open a hosted stream).
    sub_cfg.exclusive = Some(PersistedExclusiveSubscriptionMetadata {
        exclusive_host_key: "host:v1:unknown:env:kind:id".into(),
        stream_key: "stream:v1:unknown".into(),
        trusted_provider_id: "unknown".into(),
        recovery_mode: "offset".into(),
        intake_scope_digest: "d".into(),
        collection_path: Some(ExclusiveCollectionPath::ResolveCollect),
        pre_migration_poll_interval_secs: None,
        pre_migration_stream_key: None,
    });

    let handle = tokio::spawn(super::run_hosted_stream_worker(
        host.clone(),
        "default".to_owned(),
        binding.spec.binding_id.clone(),
        binding.generation,
        sub_cfg,
        CancellationToken::new(),
    ));
    handle.await.unwrap();

    let after = get_binding(&host, "default", &binding.spec.binding_id).await;
    assert_eq!(after.spec.status, BindingStatus::Degraded);
    assert_eq!(fake_state.lock().unwrap().opened_streams.len(), 0);

    host.shutdown_mcp_host().await;
    drop(tmp);
}

#[tokio::test]
async fn gap_persistence_retry_loop_retires_when_binding_ttl_expires() {
    let tmp = TempDir::new().unwrap();
    write_config(tmp.path(), push_test_connectors("srv", "demo.events"));
    let host = build_host(tmp.path());

    let fake_state = FakeServerState::new(vec![descriptor("demo.events", &["push"], None)]);
    let gap_hook = Arc::new(FailingGapHook {
        should_fail: AtomicBool::new(true),
        attempts: AtomicUsize::new(0),
    });
    let mut tuning: ServerHostTuning = fast_tuning(8);
    tuning.gap_persist_hook = Some(gap_hook.clone());
    host.inner
        .mcp_host
        .server_host
        .configure_for_test(FakeMultiplexedFactory::new(fake_state.clone()), tuning);

    fake_state
        .lock()
        .unwrap()
        .next_open_errors
        .push_back(EventTransportError::CursorExpired {
            summary:
                "MCP events/stream rejected (JSON-RPC -32000): code=CURSOR_EXPIRED, scope=stream"
                    .to_owned(),
            termination: parse_structured_termination(
                Some(-32000),
                Some(&json!({
                    "schemaVersion": 1,
                    "code": "CURSOR_EXPIRED",
                    "scope": "stream",
                    "retryable": false
                })),
                None,
            ),
        });

    let binding = insert_persisted_binding(
        &host,
        "default",
        "srv",
        "demo.events",
        "push",
        Map::new(),
        Some("expired-cursor-ttl"),
    )
    .await;
    let mut sub_cfg: PersistedMcpSubscriptionConfig =
        serde_json::from_value(binding.spec.config.clone()).unwrap();
    sub_cfg.expires_at = Some(chrono::Utc::now() + chrono::Duration::milliseconds(120));

    let handle = tokio::spawn(super::run_hosted_stream_worker(
        host.clone(),
        "default".to_owned(),
        binding.spec.binding_id.clone(),
        binding.generation,
        sub_cfg,
        CancellationToken::new(),
    ));
    tokio::time::timeout(Duration::from_secs(3), handle)
        .await
        .expect("worker must exit once binding TTL expires during gap persistence retries")
        .unwrap();

    let after = get_binding(&host, "default", &binding.spec.binding_id).await;
    assert_eq!(after.spec.status, BindingStatus::Paused);
    assert_eq!(
        after.stop_reason,
        Some(holon_inbox::BindingStopReason::Expired)
    );
    assert!(gap_hook.attempts.load(Ordering::SeqCst) >= 1);

    host.shutdown_mcp_host().await;
    drop(tmp);
}

#[tokio::test]
async fn mid_stream_host_scope_error_honors_retry_after_and_preserves_supervisor_backoff() {
    let tmp = TempDir::new().unwrap();
    write_config(tmp.path(), push_test_connectors("srv", "demo.events"));
    let host = build_host(tmp.path());

    let fake_state = FakeServerState::new(vec![descriptor("demo.events", &["push"], None)]);
    let mut tuning = fast_tuning(8);
    tuning.initial_restart_backoff = Duration::from_millis(60);
    tuning.max_restart_backoff = Duration::from_millis(240);
    host.inner
        .mcp_host
        .server_host
        .configure_for_test(FakeMultiplexedFactory::new(fake_state.clone()), tuning);

    // Inject two consecutive open-stream scope=host errors with explicit
    // retryAfterMs=180 BEFORE any stream ever reaches Active:
    // 1. Supervisor MUST honor retryAfterMs (>= 180ms) on reconnect.
    // 2. Supervisor MUST NOT reset backoff to initial just because connect+discover succeeded.
    for _ in 0..2 {
        fake_state
            .lock()
            .unwrap()
            .next_open_errors
            .push_back(EventTransportError::StreamRejected {
                summary:
                    "MCP events/stream rejected (JSON-RPC -32000): code=GET_UPDATES_CONFLICT, scope=host"
                        .to_owned(),
                kind: Some(McpSubscriptionFailureKind::UpstreamConflict),
                retryable: true,
                termination: parse_structured_termination(
                    Some(-32000),
                    Some(&json!({
                        "schemaVersion": 1,
                        "code": "GET_UPDATES_CONFLICT",
                        "scope": "host",
                        "retryable": true,
                        "retryAfterMs": 180
                    })),
                    None,
                ),
            });
    }

    let binding = insert_persisted_binding(
        &host,
        "default",
        "srv",
        "demo.events",
        "push",
        Map::new(),
        None,
    )
    .await;
    let sub_cfg: PersistedMcpSubscriptionConfig =
        serde_json::from_value(binding.spec.config.clone()).unwrap();
    let cancel = CancellationToken::new();
    let started = Instant::now();
    let handle = tokio::spawn(super::run_hosted_stream_worker(
        host.clone(),
        "default".to_owned(),
        binding.spec.binding_id.clone(),
        binding.generation,
        sub_cfg,
        cancel.clone(),
    ));

    // Wait for epoch 3 stream open (after 2 retryAfterMs=180 host-scope failures).
    wait_until_async(Duration::from_secs(5), || {
        let host = host.clone();
        let st = fake_state.clone();
        async move {
            host.mcp_server_host().snapshot().total_connects >= 3
                && st.lock().unwrap().opened_streams.len() == 1
        }
    })
    .await;
    assert!(
        started.elapsed() >= Duration::from_millis(320),
        "two scope=host retryAfterMs=180 failures must delay reconnects, elapsed={:?}",
        started.elapsed()
    );

    // Activate stream 1, then deliver a mid-stream scope=host error with retryAfterMs=160!
    let sid1 = fake_state.lock().unwrap().opened_streams[0].stream_id;
    send_frame(
        &fake_state,
        sid1,
        FakeStreamFrame::Msg(EventStreamMessage::Active {
            cursor: Some("cur-host-1".to_owned()),
            truncated: false,
            heartbeat_ms: Some(30_000),
        }),
    );
    wait_until_async(Duration::from_secs(3), || {
        let host = host.clone();
        let bid = binding.spec.binding_id.clone();
        async move { get_binding(&host, "default", &bid).await.spec.status == BindingStatus::Active }
    })
    .await;

    let mid_started = Instant::now();
    send_frame(
        &fake_state,
        sid1,
        FakeStreamFrame::Err(map_stream_rejected(
            -32000,
            None,
            Some(&json!({
                "schemaVersion": 1,
                "code": "GET_UPDATES_CONFLICT",
                "scope": "host",
                "retryable": true,
                "retryAfterMs": 160
            })),
        )),
    );
    wait_until_async(Duration::from_secs(5), || {
        let host = host.clone();
        let st = fake_state.clone();
        async move {
            host.mcp_server_host().snapshot().total_connects >= 4
                && st.lock().unwrap().opened_streams.len() == 2
        }
    })
    .await;
    assert!(
        mid_started.elapsed() >= Duration::from_millis(140),
        "mid-stream scope=host retryAfterMs=160 must delay shared reconnect, elapsed={:?}",
        mid_started.elapsed()
    );

    cancel.cancel();
    handle.await.unwrap();
    host.shutdown_mcp_host().await;
    drop(tmp);
}

#[tokio::test]
async fn try_set_exclusive_push_admission_fails_closed_when_persistence_fails() {
    use crate::mcp::subscriptions::exclusive_lease::ExclusivePushAdmissionPolicy;

    let tmp = TempDir::new().unwrap();
    write_config(tmp.path(), push_test_connectors("srv", "demo.events"));
    let host = build_host(tmp.path());

    // First widen successfully so we can test tightening on persistence failure.
    host.mcp_try_set_exclusive_push_admission(ExclusivePushAdmissionPolicy {
        allow_telegram: true,
        allow_feishu: false,
    })
    .expect("initial writable persistence succeeds");
    assert!(crate::mcp::effective_exclusive_push_admission(&host).allows_telegram());
    assert!(!crate::mcp::effective_exclusive_push_admission(&host).allows_feishu());

    // Block persistence by replacing the state file path with a non-empty directory.
    let state_path = crate::mcp::exclusive_push_admission_path(&host.config().home_dir);
    let _ = std::fs::remove_file(&state_path);
    std::fs::create_dir_all(state_path.join("blocker")).unwrap();

    // Widening (enabling Feishu) MUST fail closed without widening in-memory policy!
    let widen_err = host
        .mcp_try_set_exclusive_push_admission(ExclusivePushAdmissionPolicy {
            allow_telegram: true,
            allow_feishu: true,
        })
        .unwrap_err();
    assert!(
        matches!(widen_err, crate::mcp::McpHostError::Storage(_)),
        "expected storage error, got: {widen_err:?}"
    );
    assert!(
        !crate::mcp::effective_exclusive_push_admission(&host).allows_feishu(),
        "failed widening must NOT enable Feishu in memory"
    );

    // Tightening / revocation (disabling Telegram) MUST take immediate in-memory
    // effect even if persistence fails, while still returning the write error!
    let revoke_err = host
        .mcp_try_set_exclusive_push_admission(ExclusivePushAdmissionPolicy::deny_all())
        .unwrap_err();
    assert!(
        matches!(revoke_err, crate::mcp::McpHostError::Storage(_)),
        "expected storage error, got: {revoke_err:?}"
    );
    assert_eq!(
        crate::mcp::effective_exclusive_push_admission(&host),
        ExclusivePushAdmissionPolicy::deny_all(),
        "revocation must take immediate fail-closed in-memory effect even when disk write fails"
    );

    host.shutdown_mcp_host().await;
    drop(tmp);
}

#[tokio::test]
async fn wait_stopping_keys_confirmed_preserves_healthy_replacement_on_same_connector() {
    let allow_close = Arc::new(AtomicBool::new(false));
    let release_close = Arc::new(Notify::new());
    let close_started = Arc::new(Notify::new());
    let coord = ExclusiveCollectorCoordinator::new();
    let server_host = McpServerHost::with_exclusive_coordinator(
        Arc::new(BlockingCloseFactory {
            allow_close: allow_close.clone(),
            release_close: release_close.clone(),
            close_started: close_started.clone(),
        }),
        fast_tuning(8),
        coord,
    );

    let spec_old = test_spec("tg-shared", 1);
    let key_old = spec_old.key.clone();
    let lease_old = server_host.acquire(spec_old);
    wait_until_async(Duration::from_secs(2), || {
        let h = server_host.clone();
        async move { h.snapshot().total_connects >= 1 }
    })
    .await;

    // Evict connector once while `key_old` is hung in `close()`: returns exact pending key.
    let (confirmed, pending_keys) = server_host
        .evict_connector_confirmed_with_pending("tg-shared", Duration::from_millis(80))
        .await;
    assert!(!confirmed);
    assert_eq!(pending_keys, vec![key_old.clone()]);
    drop(lease_old);

    // Start a brand-new healthy instance (`key_new`) on the SAME connector_id.
    let spec_new = test_spec("tg-shared", 2);
    let key_new = spec_new.key.clone();
    let lease_new = server_host
        .try_acquire(spec_new)
        .expect("distinct instance key on same connector acquires cleanly");
    wait_until_async(Duration::from_secs(2), || {
        let h = server_host.clone();
        async move { h.snapshot().total_connects >= 2 }
    })
    .await;

    // Waiting solely on `pending_keys` MUST NOT evict or retire healthy `key_new`!
    assert!(
        !server_host
            .wait_stopping_keys_confirmed(&pending_keys, Duration::from_millis(80))
            .await
    );
    let snap_mid = server_host.snapshot();
    assert_eq!(snap_mid.active_instances.len(), 1);
    assert_eq!(snap_mid.active_instances[0].short_id, key_new.short_id());
    assert!(!server_host.has_stopping_instance(&key_new));

    // Unblock `key_old`'s close -> pending wait confirms while `key_new` remains healthy!
    allow_close.store(true, Ordering::SeqCst);
    release_close.notify_waiters();
    assert!(
        server_host
            .wait_stopping_keys_confirmed(&pending_keys, Duration::from_secs(2))
            .await
    );
    let snap_after = server_host.snapshot();
    assert_eq!(snap_after.active_instances.len(), 1);
    assert_eq!(snap_after.active_instances[0].short_id, key_new.short_id());

    drop(lease_new);
    release_close.notify_waiters();
    server_host.shutdown().await;
}

#[tokio::test]
async fn persist_exclusive_push_admission_if_allowed_rejects_concurrent_revocation() {
    use crate::mcp::subscriptions::{
        exclusive_identity::ExclusivePushSourceKind, exclusive_lease::ExclusivePushAdmissionPolicy,
    };

    let tmp = TempDir::new().unwrap();
    write_config(tmp.path(), push_test_connectors("srv", "demo.events"));
    let host = build_host(tmp.path());

    host.mcp_try_set_exclusive_push_admission(ExclusivePushAdmissionPolicy {
        allow_telegram: true,
        allow_feishu: false,
    })
    .expect("initial enable succeeds");
    // Operator revokes concurrently before migration attempts to persist.
    host.mcp_try_set_exclusive_push_admission(ExclusivePushAdmissionPolicy::deny_all())
        .expect("revocation succeeds");

    let err = host
        .mcp_persist_exclusive_push_admission_if_allowed(ExclusivePushSourceKind::Telegram)
        .unwrap_err();
    assert!(
        matches!(err, crate::mcp::McpHostError::GrantDenied(_)),
        "concurrent revocation must fail closed, got: {err:?}"
    );
    assert_eq!(
        crate::mcp::load_persisted_exclusive_push_admission(&host.config().home_dir),
        Some(ExclusivePushAdmissionPolicy::deny_all()),
        "revoked on-disk admission must never be overwritten by a stale migration policy"
    );

    host.shutdown_mcp_host().await;
    drop(tmp);
}

#[tokio::test]
async fn restart_connector_refuses_when_exclusive_slot_is_stop_unconfirmed_without_pending_instances(
) {
    let tmp = TempDir::new().unwrap();
    write_config(
        tmp.path(),
        push_test_connectors("tg-r4", "telegram.bot.updates"),
    );
    let host = build_host(tmp.path());

    let host_key =
        ExclusiveHostKey::from_verified_parts("telegram-mcp", "127.0.0.1:9", "telegram_bot", "44")
            .unwrap();
    let binding = insert_persisted_binding(
        &host,
        "default",
        "tg-r4",
        "telegram.bot.updates",
        "push",
        Map::new(),
        None,
    )
    .await;
    // Also insert a Paused binding with an explicit `stop_reason` on the SAME
    // connector so R5-B1 proves restart refusal NEVER mutates Paused bindings
    // into Degraded or clears their `stop_reason`!
    let mut paused_args = Map::new();
    paused_args.insert("chatId".to_owned(), json!(-999));
    let paused_binding = insert_persisted_binding(
        &host,
        "default",
        "tg-r4",
        "telegram.bot.updates",
        "push",
        paused_args,
        None,
    )
    .await;
    // Update both persisted bindings with StandardPush exclusive metadata.
    let mut sub_cfg: PersistedMcpSubscriptionConfig =
        serde_json::from_value(binding.spec.config.clone()).unwrap();
    sub_cfg.exclusive = Some(PersistedExclusiveSubscriptionMetadata {
        exclusive_host_key: host_key.as_str().to_owned(),
        stream_key: "stream:v1:telegram-mcp:127.0.0.1%3A9:telegram_bot:44:updates".to_owned(),
        trusted_provider_id: "telegram-mcp".to_owned(),
        recovery_mode: "offset".to_owned(),
        intake_scope_digest: "d".to_owned(),
        collection_path: Some(ExclusiveCollectionPath::StandardPush),
        pre_migration_poll_interval_secs: None,
        pre_migration_stream_key: None,
    });
    let val = serde_json::to_value(&sub_cfg).unwrap();
    let mut paused_cfg: PersistedMcpSubscriptionConfig =
        serde_json::from_value(paused_binding.spec.config.clone()).unwrap();
    paused_cfg.exclusive = sub_cfg.exclusive.clone();
    let paused_val = serde_json::to_value(&paused_cfg).unwrap();
    let bid = binding.spec.binding_id.clone();
    let gen = binding.generation;
    let p_bid = paused_binding.spec.binding_id.clone();
    let p_gen = paused_binding.generation;
    host.with_inbox(move |store| {
        let scope = holon_inbox::BindingScope {
            owner_agent_id: "default",
            binding_id: &bid,
            generation: gen,
        };
        store.update_mcp_subscription_config_in_place(
            scope,
            &val,
            false,
            false,
            BindingStatus::Active,
            chrono::Utc::now(),
        )?;
        let p_scope = holon_inbox::BindingScope {
            owner_agent_id: "default",
            binding_id: &p_bid,
            generation: p_gen,
        };
        store.update_mcp_subscription_config_in_place(
            p_scope,
            &paused_val,
            false,
            false,
            BindingStatus::Active,
            chrono::Utc::now(),
        )?;
        store.retire_mcp_subscription_binding(
            p_scope,
            Some(holon_inbox::BindingStopReason::Expired),
            None,
            chrono::Utc::now(),
        )?;
        Ok(())
    })
    .await
    .unwrap();

    // Put coordinator into StopUnconfirmed with NO pending McpServerHost instances
    // (so `evict_connector_confirmed_with_pending` returns `(true, [])`).
    let coord = host.mcp_exclusive_coordinator();
    let unconfirmed_key = test_spec("tg-other-stopped", 99).key;
    let lease = coord
        .acquire_standard_push(&host_key, &unconfirmed_key)
        .unwrap();
    let lease_gen = lease.generation();
    lease.mark_stop_unconfirmed_unresolved();

    let err = host
        .mcp_restart_connector_sessions("tg-r4")
        .await
        .unwrap_err();
    assert!(
        matches!(err, crate::mcp::McpHostError::SourceConflict(_)),
        "restart must refuse with SourceConflict when StopUnconfirmed persists: {err:?}"
    );
    let after = get_binding(&host, "default", &binding.spec.binding_id).await;
    assert_eq!(after.spec.status, BindingStatus::Degraded);
    // R5-B1: Paused/Stopped binding MUST remain Paused with its original stop_reason!
    let paused_after = get_binding(&host, "default", &paused_binding.spec.binding_id).await;
    assert_eq!(paused_after.spec.status, BindingStatus::Paused);
    assert_eq!(
        paused_after.stop_reason,
        Some(holon_inbox::BindingStopReason::Expired),
        "restart refusal must never resurrect or strip stop_reason from Paused/Expired bindings"
    );
    assert!(
        host.inner.mcp_host.workers.lock().unwrap().is_empty(),
        "restart must NOT spawn replacement workers while StopUnconfirmed"
    );

    // R5-S1: When connector is disabled, restart only stops workers and returns Ok
    // even while StopUnconfirmed is present (never degrades or errors).
    write_config(
        tmp.path(),
        json!({
            "instances": {
                "tg-r4": {
                    "enabled": false,
                    "transport": "stdio",
                    "program": "fake-push-mcp",
                    "args": []
                }
            },
            "bindings": [{
                "agent_id": "default",
                "connector_id": "tg-r4",
                "events": [{
                    "event_name": "telegram.bot.updates",
                    "allowed_delivery": ["push"]
                }],
                "tools": []
            }]
        }),
    );
    let disabled_res = host
        .mcp_restart_connector_sessions("tg-r4")
        .await
        .expect("disabled connector restart must succeed without spawning workers");
    assert_eq!(disabled_res.restarted_subscription_workers, 0);
    let paused_still = get_binding(&host, "default", &paused_binding.spec.binding_id).await;
    assert_eq!(paused_still.spec.status, BindingStatus::Paused);
    assert_eq!(
        paused_still.stop_reason,
        Some(holon_inbox::BindingStopReason::Expired)
    );

    assert!(coord.confirm_unconfirmed_stop(&host_key, lease_gen));
    host.shutdown_mcp_host().await;
    drop(tmp);
}

#[tokio::test]
async fn duplicate_add_preserves_migrated_metadata_for_same_source_and_isolates_source_change() {
    use crate::mcp::{
        subscriptions::preserve_migrated_exclusive_push_metadata, ExclusiveCollectionPath,
        PersistedExclusiveSubscriptionMetadata, PersistedMcpSubscriptionConfig,
    };
    use chrono::Utc;
    use holon_inbox::{
        BindingFilters, BindingScope, BusinessKeys, CursorUpdate, EventFilter, EventMatch,
        IncomingPayload, McpSubscriptionOptions, NotifyPolicy, SourceBatchCommit, SourceBatchEvent,
        SourcePendingTarget, SourceRecoveryMode, SourceStreamSpec, WakeClass,
    };

    let tmp = tempfile::tempdir().unwrap();
    write_config(tmp.path(), json!({}));
    let host = build_host(tmp.path());
    let now = Utc::now();

    let args: serde_json::Map<String, Value> =
        serde_json::from_value(json!({ "chatId": "oc_mig" })).unwrap();
    let canonical_args = serde_json::to_string(&args).unwrap();
    let binding_id = holon_inbox::mcp_subscription_binding_id(
        "default",
        "fs-mig",
        "feishu.chat.messages",
        &canonical_args,
    );
    let legacy_stream_key =
        "stream:v1:feishu-mcp:127.0.0.1%3A9999:feishu_app:cli_bot_a:live_events";
    let host_key_a = "host:v1:feishu-mcp:127.0.0.1%3A9999:feishu_app:cli_bot_a";
    let host_key_b = "host:v1:feishu-mcp:127.0.0.1%3A9999:feishu_app:cli_bot_b";

    let migrated_cfg = PersistedMcpSubscriptionConfig {
        connector_id: "fs-mig".to_owned(),
        event_name: "feishu.chat.messages".to_owned(),
        arguments: args.clone(),
        delivery_mode: "push".to_owned(),
        retire_on_terminal: false,
        expires_at: None,
        filters: None,
        exclusive: Some(PersistedExclusiveSubscriptionMetadata {
            exclusive_host_key: host_key_a.to_owned(),
            stream_key: "push:v1:feishu-mcp:127.0.0.1:9999:cli_bot_a".to_owned(),
            trusted_provider_id: "feishu-mcp".to_owned(),
            recovery_mode: "live_only".to_owned(),
            intake_scope_digest: "sha256:legacy-fs-scope".to_owned(),
            collection_path: Some(ExclusiveCollectionPath::StandardPush),
            pre_migration_poll_interval_secs: None,
            pre_migration_stream_key: Some(legacy_stream_key.to_owned()),
        }),
    };

    let (initial_gen, initial_cp) = {
        let bid = binding_id.clone();
        let cfg_val = serde_json::to_value(&migrated_cfg).unwrap();
        host.with_inbox(move |store| {
            let ensured = store.ensure_mcp_subscription_binding(
                "default",
                &bid,
                McpSubscriptionOptions {
                    notify_policy: NotifyPolicy::Coalesced,
                    quiet_window_ms: 0,
                    max_hold_ms: 0,
                    config: cfg_val,
                },
                now,
            )?;
            let scope = BindingScope {
                owner_agent_id: "default",
                binding_id: &bid,
                generation: ensured.binding.generation,
            };
            store.set_binding_status(scope, BindingStatus::Active, now)?;
            store.ingest_poll_page(scope, &[], Some("cp-live-1"), true, now)?;

            let stream = store.acquire_source_stream_generation(
                &SourceStreamSpec {
                    stream_key: legacy_stream_key,
                    exclusive_host_key: host_key_a,
                    trusted_provider_id: "feishu-mcp",
                    recovery_mode: SourceRecoveryMode::LiveOnly,
                    intake_scope_digest: "sha256:legacy-fs-scope",
                },
                now,
            )?;
            let prov = json!({"authority_class":"integration_signal","kind":"mcp_event","connector_id":"fs-mig"});
            let target = SourcePendingTarget {
                binding: scope,
                source: "mcp:fs-mig",
                event_name: "feishu.chat.messages",
                subject: None,
                group_key: None,
                wake_class: WakeClass::Windowed,
                summary: "unsettled pre-migration event",
                provenance: &prov,
                projected_hints: None,
            };
            let ev = SourceBatchEvent {
                source_event_id: "fs:pending-unit-1",
                event_type: "feishu.chat.messages",
                occurred_at: now,
                business_keys: BusinessKeys::default(),
                payload: IncomingPayload {
                    content_type: "application/json",
                    bytes: br#"{"event_id":"ev_unit_1"}"#,
                },
                targets: &[target],
            };
            store.commit_source_batch(
                &SourceBatchCommit {
                    stream_key: legacy_stream_key,
                    stream_generation: stream.stream_generation,
                    lease_token: &stream.lease_token,
                    expected_committed_cursor: None,
                    expected_last_committed_seq: 0,
                    participants: &[scope],
                    events: &[ev],
                    cursor: CursorUpdate::Clear,
                    gap: None,
                },
                now,
            )?;
            Ok((ensured.binding.generation, "cp-live-1".to_owned()))
        })
        .await
        .unwrap()
    };

    // 1. Re-add for the EXACT same verified source and filters MUST preserve
    //    migration metadata, generation, checkpoint, gap, and pending rows.
    let mut same_source_readd = PersistedMcpSubscriptionConfig {
        connector_id: "fs-mig".to_owned(),
        event_name: "feishu.chat.messages".to_owned(),
        arguments: args.clone(),
        delivery_mode: "push".to_owned(),
        retire_on_terminal: true,
        expires_at: None,
        filters: Some(BindingFilters::default()),
        exclusive: Some(PersistedExclusiveSubscriptionMetadata {
            exclusive_host_key: host_key_a.to_owned(),
            stream_key: "push:v1:feishu-mcp:127.0.0.1:9999:cli_bot_a".to_owned(),
            trusted_provider_id: "feishu-mcp".to_owned(),
            recovery_mode: "live_only".to_owned(),
            intake_scope_digest: "push".to_owned(),
            collection_path: Some(ExclusiveCollectionPath::StandardPush),
            pre_migration_poll_interval_secs: None,
            pre_migration_stream_key: None,
        }),
    };
    {
        let bid = binding_id.clone();
        let outcome = host
            .with_inbox(move |store| {
                let existing = store.get_binding("default", &bid)?.unwrap();
                let existing_cfg: PersistedMcpSubscriptionConfig =
                    serde_json::from_value(existing.spec.config).unwrap();
                preserve_migrated_exclusive_push_metadata(
                    existing.spec.status,
                    &existing_cfg,
                    &mut same_source_readd,
                );
                let opts = McpSubscriptionOptions {
                    notify_policy: NotifyPolicy::Coalesced,
                    quiet_window_ms: 0,
                    max_hold_ms: 0,
                    config: serde_json::to_value(&same_source_readd).unwrap(),
                };
                let ensured = store.ensure_mcp_subscription_binding("default", &bid, opts, now)?;
                let pending: u64 = store
                    .summarize_pending_source_deliveries(None, None)?
                    .into_iter()
                    .filter(|s| s.binding_id == bid && s.binding_generation == initial_gen)
                    .map(|s| s.pending_count)
                    .sum();
                Ok((ensured, pending))
            })
            .await
            .unwrap();
        assert!(!outcome.0.created);
        assert_eq!(outcome.0.binding.generation, initial_gen);
        assert_eq!(
            outcome.0.binding.remote_checkpoint.as_deref(),
            Some(initial_cp.as_str())
        );
        assert!(outcome.0.binding.gap_detected);
        assert_eq!(
            outcome.1, 1,
            "same-source duplicate add must keep historical pending row active"
        );
        let stored_cfg: PersistedMcpSubscriptionConfig =
            serde_json::from_value(outcome.0.binding.spec.config).unwrap();
        assert_eq!(
            stored_cfg
                .exclusive
                .as_ref()
                .and_then(|m| m.pre_migration_stream_key.as_deref()),
            Some(legacy_stream_key)
        );
        assert_eq!(
            stored_cfg
                .exclusive
                .as_ref()
                .map(|m| m.intake_scope_digest.as_str()),
            Some("sha256:legacy-fs-scope")
        );
    }

    // 2. Changing filters on the same source must NOT carry over migration metadata.
    let mut filter_changed_cfg = migrated_cfg.clone();
    filter_changed_cfg.filters = Some(BindingFilters {
        receive: Some(EventFilter {
            include: Some(EventMatch {
                event_name: Some(vec!["feishu.chat.messages".to_owned()]),
                ..Default::default()
            }),
            exclude: None,
        }),
        wake: None,
    });
    filter_changed_cfg
        .exclusive
        .as_mut()
        .unwrap()
        .pre_migration_stream_key = None;
    filter_changed_cfg
        .exclusive
        .as_mut()
        .unwrap()
        .intake_scope_digest = "push".to_owned();
    preserve_migrated_exclusive_push_metadata(
        BindingStatus::Active,
        &migrated_cfg,
        &mut filter_changed_cfg,
    );
    assert!(
        filter_changed_cfg
            .exclusive
            .as_ref()
            .unwrap()
            .pre_migration_stream_key
            .is_none(),
        "filter change must not carry over pre_migration_stream_key"
    );

    // 3. Re-add after Paused must NOT carry over migration metadata.
    let mut paused_readd_cfg = migrated_cfg.clone();
    paused_readd_cfg
        .exclusive
        .as_mut()
        .unwrap()
        .pre_migration_stream_key = None;
    paused_readd_cfg
        .exclusive
        .as_mut()
        .unwrap()
        .intake_scope_digest = "push".to_owned();
    preserve_migrated_exclusive_push_metadata(
        BindingStatus::Paused,
        &migrated_cfg,
        &mut paused_readd_cfg,
    );
    assert!(
        paused_readd_cfg
            .exclusive
            .as_ref()
            .unwrap()
            .pre_migration_stream_key
            .is_none(),
        "Paused binding recreation must not carry over pre_migration_stream_key"
    );

    // 4. Real source identity change (Bot A -> Bot B) MUST bump generation,
    //    clear checkpoint & gap, drop old migration metadata, and invalidate
    //    old-generation pending deliveries.
    let mut changed_source_readd = PersistedMcpSubscriptionConfig {
        connector_id: "fs-mig".to_owned(),
        event_name: "feishu.chat.messages".to_owned(),
        arguments: args,
        delivery_mode: "push".to_owned(),
        retire_on_terminal: true,
        expires_at: None,
        filters: None,
        exclusive: Some(PersistedExclusiveSubscriptionMetadata {
            exclusive_host_key: host_key_b.to_owned(),
            stream_key: "push:v1:feishu-mcp:127.0.0.1:9999:cli_bot_b".to_owned(),
            trusted_provider_id: "feishu-mcp".to_owned(),
            recovery_mode: "live_only".to_owned(),
            intake_scope_digest: "push".to_owned(),
            collection_path: Some(ExclusiveCollectionPath::StandardPush),
            pre_migration_poll_interval_secs: None,
            pre_migration_stream_key: None,
        }),
    };
    {
        let bid = binding_id.clone();
        let outcome = host
            .with_inbox(move |store| {
                let existing = store.get_binding("default", &bid)?.unwrap();
                let existing_cfg: PersistedMcpSubscriptionConfig =
                    serde_json::from_value(existing.spec.config).unwrap();
                preserve_migrated_exclusive_push_metadata(
                    existing.spec.status,
                    &existing_cfg,
                    &mut changed_source_readd,
                );
                let opts = McpSubscriptionOptions {
                    notify_policy: NotifyPolicy::Coalesced,
                    quiet_window_ms: 0,
                    max_hold_ms: 0,
                    config: serde_json::to_value(&changed_source_readd).unwrap(),
                };
                let ensured = store.ensure_mcp_subscription_binding("default", &bid, opts, now)?;
                let pending: u64 = store
                    .summarize_pending_source_deliveries(None, None)?
                    .into_iter()
                    .filter(|s| s.binding_id == bid)
                    .map(|s| s.pending_count)
                    .sum();
                Ok((ensured, pending))
            })
            .await
            .unwrap();
        assert!(outcome.0.created);
        assert_eq!(outcome.0.binding.generation, initial_gen + 1);
        assert!(outcome.0.binding.remote_checkpoint.is_none());
        assert!(!outcome.0.binding.gap_detected);
        assert_eq!(
            outcome.1, 0,
            "real source change must invalidate old-generation pending deliveries"
        );
        let stored_cfg: PersistedMcpSubscriptionConfig =
            serde_json::from_value(outcome.0.binding.spec.config).unwrap();
        assert!(stored_cfg
            .exclusive
            .as_ref()
            .unwrap()
            .pre_migration_stream_key
            .is_none());
    }

    host.shutdown_mcp_host().await;
    drop(tmp);
}
