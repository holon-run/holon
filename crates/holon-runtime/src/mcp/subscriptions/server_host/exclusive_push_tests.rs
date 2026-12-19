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
    EventTransportError, GapPersistHook, ServerHostTuning, StreamReadError,
    StructuredStreamErrorCode, StructuredStreamErrorScope,
};
use crate::mcp::{
    subscriptions::exclusive_lease::ExclusivePushAdmissionPolicy, PersistedMcpSubscriptionConfig,
};
use async_trait::async_trait;
use holon_inbox::{BindingStatus, McpSubscriptionFailureKind};
use serde_json::{json, Map, Value};
use std::{
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use uxc_mcp::EventStreamMessage;

#[test]
fn structured_termination_parses_closed_fields_and_ignores_untrusted_message_text() {
    let term = parse_structured_termination(
        Some(-32602),
        Some(&json!({
            "schemaVersion": 1,
            "code": "INVALID_CURSOR",
            "scope": "subscription",
            "retryable": false
        })),
    )
    .expect("structured termination");
    assert_eq!(term.code, StructuredStreamErrorCode::InvalidCursor);
    assert_eq!(term.scope, Some(StructuredStreamErrorScope::Subscription));
    assert!(!term.retryable);
    assert_eq!(term.retry_after_ms, None);

    // Mid-stream GET_UPDATES_CONFLICT preserves host scope, retryable, and retryAfterMs.
    let conflict = map_stream_rejected(
        -32000,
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
            assert_eq!(kind, Some(McpSubscriptionFailureKind::InvalidConfiguration));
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
        sub_cfg.clone(),
        cancel.clone(),
    ));
    handle.await.unwrap();

    assert_eq!(gap_hook.attempts.load(Ordering::SeqCst), 1);
    let after_fail = get_binding(&host, "default", &binding.spec.binding_id).await;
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

    // 2. Allow gap persistence to succeed on next CURSOR_EXPIRED -> gap persisted
    //    while preserving old cursor, zero retries with expired cursor.
    gap_hook.should_fail.store(false, Ordering::SeqCst);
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
            ),
        });
    let handle2 = tokio::spawn(super::run_hosted_stream_worker(
        host.clone(),
        "default".to_owned(),
        binding.spec.binding_id.clone(),
        binding.generation,
        sub_cfg,
        CancellationToken::new(),
    ));
    handle2.await.unwrap();

    let after_gap = get_binding(&host, "default", &binding.spec.binding_id).await;
    assert!(after_gap.gap_detected);
    assert_eq!(after_gap.spec.status, BindingStatus::Degraded);
    assert_eq!(
        after_gap.remote_checkpoint.as_deref(),
        Some("expired-cursor-v1"),
        "persisting gap must preserve old checkpoint until explicit baseline"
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

    host.shutdown_mcp_host().await;
    drop(tmp);
}

#[test]
fn default_admission_policy_refuses_known_exclusive_sources_and_unknown_exclusive_push() {
    assert_eq!(
        ServerHostTuning::default().exclusive_push_admission,
        ExclusivePushAdmissionPolicy::deny_all()
    );
}
