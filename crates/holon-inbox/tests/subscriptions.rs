use chrono::{TimeDelta, Utc};
use holon_inbox::*;
use serde_json::json;

#[test]
fn mcp_subscription_ensure_activate_retire_and_reactivate_lifecycle() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).expect("open");
    let t0 = Utc::now();

    let bid = mcp_subscription_binding_id(
        "agent-1",
        "github-work",
        "github.repo.events",
        r#"{"repo":"holon-run/holon"}"#,
    );
    let opts = McpSubscriptionOptions {
        notify_policy: NotifyPolicy::Coalesced,
        quiet_window_ms: 0,
        max_hold_ms: 0,
        config: json!({
            "installation_id": "github-work",
            "event_name": "github.repo.events",
            "arguments": { "repo": "holon-run/holon" },
            "delivery_mode": "poll",
            "retire_on_terminal": true
        }),
    };

    let ensured = store
        .ensure_mcp_subscription_binding("agent-1", &bid, opts.clone(), t0)
        .expect("ensure");
    assert!(ensured.created);
    assert_eq!(ensured.start_position, 0);
    assert_eq!(ensured.binding.spec.status, BindingStatus::Opening);
    assert_eq!(ensured.binding.generation, 1);

    // Repeating while opening is idempotent.
    let repeat = store
        .ensure_mcp_subscription_binding("agent-1", &bid, opts.clone(), t0 + TimeDelta::seconds(1))
        .expect("idempotent ensure");
    assert!(!repeat.created);
    assert_eq!(repeat.binding.generation, 1);

    // Atomic activation + first event + checkpoint commit.
    let scope = BindingScope {
        owner_agent_id: "agent-1",
        binding_id: &bid,
        generation: 1,
    };
    let provenance =
        json!({"authority_class": "integration_signal", "installation_id": "github-work"});
    let receipts = store
        .activate_and_ingest_batch(
            scope,
            &[IncomingEvent {
                external_event_id: Some("ev-1"),
                source: "mcp:github-work",
                event_name: "github.repo.events",
                subject: Some("pr:1"),
                group_key: Some("pr:1:ci"),
                wake_class: WakeClass::Immediate,
                summary: "PR #1 opened",
                provenance: &provenance,
                occurred_at: t0 + TimeDelta::seconds(2),
                payload: Some(IncomingPayload {
                    content_type: "application/json",
                    bytes: br#"{"pr":1}"#,
                }),
            }],
            BatchProgress {
                remote_checkpoint: Some("cursor-1"),
                gap_detected: Some(true),
            },
            t0 + TimeDelta::seconds(2),
        )
        .expect("activate and ingest");
    assert_eq!(receipts.len(), 1);

    let active = store.get_binding("agent-1", &bid).unwrap().unwrap();
    assert_eq!(active.spec.status, BindingStatus::Active);
    assert_eq!(active.remote_checkpoint.as_deref(), Some("cursor-1"));
    assert!(active.gap_detected);

    // Terminal retirement transitions out of active without discarding unread entries or wakes.
    let retired = store
        .retire_mcp_subscription_binding(
            scope,
            "retired: terminal lifecycle event",
            t0 + TimeDelta::seconds(3),
        )
        .expect("retire");
    assert_eq!(retired.spec.status, BindingStatus::Paused);
    assert_eq!(
        retired.last_error.as_deref(),
        Some("retired: terminal lifecycle event")
    );
    let due = store
        .list_due_agent_wakes(t0 + TimeDelta::seconds(3))
        .expect("due wakes preserved");
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].through_position, 1);

    // Further intake on the retired binding is rejected.
    let err = store
        .ingest_batch(
            scope,
            &[],
            BatchProgress::default(),
            t0 + TimeDelta::seconds(4),
        )
        .unwrap_err();
    assert!(matches!(
        err,
        InboxError::BindingInactive(BindingStatus::Paused)
    ));

    // Re-ensuring a retired binding bumps generation and resets checkpoint cleanly.
    let reactivated = store
        .ensure_mcp_subscription_binding("agent-1", &bid, opts, t0 + TimeDelta::seconds(5))
        .expect("reactivate");
    assert!(reactivated.created);
    assert_eq!(reactivated.start_position, 1);
    assert_eq!(reactivated.binding.generation, 2);
    assert_eq!(reactivated.binding.spec.status, BindingStatus::Opening);
    assert_eq!(reactivated.binding.remote_checkpoint, None);

    // Global lookup by kind finds it for restart recovery.
    let all = store
        .list_all_bindings_by_kind(BindingKind::McpSubscription)
        .expect("list all");
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].spec.binding_id, bid);
}
