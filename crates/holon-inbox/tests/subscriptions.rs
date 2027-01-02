use chrono::{TimeDelta, Utc};
use holon_inbox::*;
use serde_json::json;

#[test]
fn local_outage_is_fenced_deduplicated_and_obeys_backpressure_and_quiet() {
    let mut store = InboxStore::open_in_memory(InboxConfig {
        max_unread_count: 1,
        ..InboxConfig::default()
    })
    .unwrap();
    let now = Utc::now();
    let cfg =
        json!({"connector_id":"tg","event_name":"telegram.bot.updates","delivery_mode":"push"});
    let key = BindingScope {
        owner_agent_id: "a",
        binding_id: "mcp:tg",
        generation: 1,
    };
    store
        .ensure_mcp_subscription_binding(
            "a",
            key.binding_id,
            McpSubscriptionOptions {
                config: cfg.clone(),
                notify_policy: NotifyPolicy::Quiet,
                quiet_window_ms: 0,
                max_hold_ms: 0,
            },
            now,
        )
        .unwrap();
    store
        .set_mcp_subscription_failure(key, "secret", None, now)
        .unwrap();
    let notify = |store: &mut InboxStore, scope, id: &str| {
        store.ingest_mcp_outage_if_current(scope, &cfg, id, now)
    };
    assert!(notify(
        &mut store,
        BindingScope {
            generation: 2,
            ..key
        },
        "stale"
    )
    .unwrap()
    .is_none());
    assert!(matches!(
        notify(&mut store, key, "one"),
        Ok(Some(Receipt::Inserted(_)))
    ));
    assert!(matches!(
        notify(&mut store, key, "two"),
        Err(InboxError::Backpressure(_))
    ));
    assert!(store.list_due_agent_wakes(now).unwrap().is_empty());
    assert_eq!(store.agent_status("a").unwrap().eligible_wake_position, 0);
    assert_eq!(store.ack_through("a", 1, now).unwrap(), 1);
    assert!(matches!(
        notify(&mut store, key, "one"),
        Ok(Some(Receipt::Duplicate(_)))
    ));
    assert!(matches!(
        notify(&mut store, key, "two"),
        Ok(Some(Receipt::Inserted(_)))
    ));
    store
        .activate_and_ingest_batch(key, &[], BatchProgress::default(), now)
        .unwrap();
    assert!(notify(&mut store, key, "late").unwrap().is_none());
    let page = store.read_entries("a", ReadQuery::default(), now).unwrap();
    assert_eq!(page.entries.len(), 1);
    let entry = &page.entries[0].latest;
    assert_ne!(entry.binding_id, key.binding_id);
    assert_eq!(entry.wake_class, WakeClass::RecordOnly);
    assert!(!entry.summary.contains("secret"));
    store.ack_through("a", 2, now).unwrap();
    let other = BindingScope {
        binding_id: "mcp:other",
        ..key
    };
    store
        .ensure_mcp_subscription_binding(
            "a",
            other.binding_id,
            McpSubscriptionOptions {
                config: cfg.clone(),
                notify_policy: NotifyPolicy::Coalesced,
                quiet_window_ms: 60_000,
                max_hold_ms: 90_000,
            },
            now,
        )
        .unwrap();
    store
        .set_mcp_subscription_failure(other, "secret", None, now)
        .unwrap();
    notify(&mut store, other, "three").unwrap().unwrap();
    assert!(store.list_due_agent_wakes(now).unwrap().is_empty());
    assert_eq!(
        store
            .list_due_agent_wakes(now + TimeDelta::seconds(61))
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn cursor_expiry_invalidates_only_the_current_live_checkpoint() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let now = Utc::now();
    let config = json!({"connector_id":"fs","event_name":"mentions","delivery_mode":"push"});
    let opts = McpSubscriptionOptions {
        notify_policy: NotifyPolicy::Coalesced,
        quiet_window_ms: 0,
        max_hold_ms: 0,
        config: config.clone(),
    };
    let scope = BindingScope {
        owner_agent_id: "a",
        binding_id: "mcp:one",
        generation: 1,
    };
    let peer = BindingScope {
        binding_id: "mcp:two",
        ..scope
    };
    for key in [scope, peer] {
        store
            .ensure_mcp_subscription_binding("a", key.binding_id, opts.clone(), now)
            .unwrap();
        store
            .activate_and_ingest_batch(
                key,
                &[],
                BatchProgress {
                    remote_checkpoint: Some("new"),
                    gap_detected: None,
                },
                now,
            )
            .unwrap();
    }
    let mut expire = |key, expected, live| {
        store.record_mcp_cursor_expiry_if_current(key, &config, Some(expected), true, true, || live)
    };
    assert!(!expire(scope, "stale", true).unwrap());
    assert!(!expire(scope, "new", false).unwrap());
    assert!(matches!(
        expire(
            BindingScope {
                generation: 2,
                ..scope
            },
            "new",
            true
        ),
        Err(InboxError::StaleGeneration { .. })
    ));
    assert!(matches!(
        expire(
            BindingScope {
                owner_agent_id: "b",
                ..scope
            },
            "new",
            true
        ),
        Err(InboxError::ScopeMismatch)
    ));
    assert!(expire(scope, "new", true).unwrap());
    let rows = store.mcp_subscription_diagnostic_rows("a", None).unwrap();
    assert_eq!(
        rows[0].failure_kind,
        Some(McpSubscriptionFailureKind::CursorExpired)
    );
    assert!(rows[0].gap_detected && !rows[0].has_checkpoint);
    assert_eq!(rows[1].status, BindingStatus::Active);
    assert!(!rows[1].gap_detected && rows[1].has_checkpoint);
    assert_eq!(rows[1].failure_kind, None);
    // No inference from legacy error text or a historical gap.
    for legacy in [None, Some(McpSubscriptionFailureKind::InvalidConfiguration)] {
        store
            .set_mcp_subscription_failure(scope, "CURSOR_EXPIRED", legacy, now)
            .unwrap();
        let rows = store
            .mcp_subscription_diagnostic_rows("a", Some(scope.binding_id))
            .unwrap();
        assert_eq!(rows[0].failure_kind, legacy);
        assert!(rows[0].gap_detected && !rows[0].has_checkpoint);
    }
    store
        .retire_mcp_subscription_binding(
            peer,
            Some(BindingStopReason::AuthorizationRevoked),
            None,
            now,
        )
        .unwrap();
    assert!(!store
        .record_mcp_cursor_expiry_if_current(peer, &config, Some("new"), true, true, || true)
        .unwrap());
    let retired = store.get_binding("a", peer.binding_id).unwrap().unwrap();
    assert_eq!(retired.remote_checkpoint.as_deref(), Some("new"));
    assert!(!retired.gap_detected);
}

#[test]
fn subscription_binding_id_preserves_identity_across_connector_field_rename() {
    assert_eq!(
        mcp_subscription_binding_id("agent-1", "github-work", "github.ci.settled", r#"{"pr":1}"#),
        "mcp:f948d66923863c921cfff0f739fe65e9"
    );
}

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
            "connector_id": "github-work",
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
        json!({"authority_class": "integration_signal", "connector_id": "github-work"});
    let receipts = store
        .activate_and_ingest_batch(
            scope,
            &[IncomingEvent {
                external_event_id: Some("ev-1"),
                business_keys: Default::default(),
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
            Some(BindingStopReason::RetiredOnTerminal),
            None,
            t0 + TimeDelta::seconds(3),
        )
        .expect("retire");
    assert_eq!(retired.spec.status, BindingStatus::Paused);
    assert_eq!(
        retired.stop_reason,
        Some(BindingStopReason::RetiredOnTerminal)
    );
    assert_eq!(retired.last_error, None);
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
    assert_eq!(reactivated.binding.stop_reason, None);
    assert_eq!(reactivated.binding.last_error, None);
    assert_eq!(reactivated.binding.remote_checkpoint, None);

    // Global lookup by kind finds it for restart recovery.
    let all = store
        .list_all_bindings_by_kind(BindingKind::McpSubscription)
        .expect("list all");
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].spec.binding_id, bid);
}

#[test]
fn wait_arm_matches_retained_entries_on_terminally_retired_binding_without_arming_empty() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).expect("open");
    let t0 = Utc::now();

    let bid =
        mcp_subscription_binding_id("agent-1", "github-work", "github.ci.settled", r#"{"pr":1}"#);
    let opts = McpSubscriptionOptions {
        notify_policy: NotifyPolicy::Coalesced,
        quiet_window_ms: 0,
        max_hold_ms: 0,
        config: json!({
            "connector_id": "github-work",
            "event_name": "github.ci.settled",
            "arguments": { "pr": 1 },
            "delivery_mode": "poll",
            "retire_on_terminal": true
        }),
    };

    let ensured = store
        .ensure_mcp_subscription_binding("agent-1", &bid, opts, t0)
        .expect("ensure");
    let scope = BindingScope {
        owner_agent_id: "agent-1",
        binding_id: &bid,
        generation: ensured.binding.generation,
    };

    let provenance =
        json!({"authority_class": "integration_signal", "connector_id": "github-work"});
    let _ = store
        .activate_and_ingest_batch(
            scope,
            &[IncomingEvent {
                external_event_id: Some("ci-1"),
                business_keys: Default::default(),
                source: "mcp:github-work",
                event_name: "github.ci.settled",
                subject: Some("ci-1"),
                group_key: Some("ci-1"),
                wake_class: WakeClass::Immediate,
                summary: "CI checks settled",
                provenance: &provenance,
                occurred_at: t0 + TimeDelta::seconds(1),
                payload: Some(IncomingPayload {
                    content_type: "application/json",
                    bytes: br#"{"conclusion":"success"}"#,
                }),
            }],
            BatchProgress {
                remote_checkpoint: Some("cursor-1"),
                gap_detected: None,
            },
            t0 + TimeDelta::seconds(1),
        )
        .expect("activate and ingest");

    store
        .retire_mcp_subscription_binding(
            scope,
            Some(BindingStopReason::RetiredOnTerminal),
            None,
            t0 + TimeDelta::seconds(2),
        )
        .expect("retire");

    // Retained unmatched entry still satisfies a wait after terminal retirement.
    let matched = store
        .arm_wait_claim(
            ArmWait {
                binding: scope,
                wait_id: "wait-retired-match",
                wait_generation: 1,
                work_item_id: None,
                after_position: 0,
                subject: Some("ci-1"),
            },
            t0 + TimeDelta::seconds(3),
        )
        .expect("arm wait matches retained entry on paused binding");
    assert_eq!(matched.admission_status, WaitStatus::MatchedPending);
    assert_eq!(matched.matched.as_ref().map(|e| e.position), Some(1));

    // When no retained entry matches, a paused binding cannot arm a new open wait.
    let err = store
        .arm_wait_claim(
            ArmWait {
                binding: scope,
                wait_id: "wait-retired-empty",
                wait_generation: 1,
                work_item_id: None,
                after_position: 1,
                subject: None,
            },
            t0 + TimeDelta::seconds(4),
        )
        .unwrap_err();
    assert!(matches!(
        err,
        InboxError::BindingInactive(BindingStatus::Paused)
    ));
}

#[test]
fn editing_filters_bumps_generation_and_invalidates_old_pending_deliveries() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).expect("open");
    let t0 = Utc::now();

    let bid = mcp_subscription_binding_id("agent-1", "tg-bot", "telegram.bot.updates", "{}");
    let opts_v1 = McpSubscriptionOptions {
        notify_policy: NotifyPolicy::Coalesced,
        quiet_window_ms: 0,
        max_hold_ms: 0,
        config: json!({
            "connector_id": "tg-bot",
            "event_name": "telegram.bot.updates",
            "arguments": {},
            "delivery_mode": "poll",
            "filters": { "receive": { "include": { "group_key": ["chat:-1001"] } } }
        }),
    };
    let created = store
        .ensure_mcp_subscription_binding("agent-1", &bid, opts_v1, t0)
        .expect("create");
    assert_eq!(created.binding.generation, 1);

    let scope_v1 = BindingScope {
        owner_agent_id: "agent-1",
        binding_id: &bid,
        generation: 1,
    };
    store
        .set_binding_status(scope_v1, BindingStatus::Active, t0 + TimeDelta::seconds(1))
        .expect("activate");

    let stream = store
        .acquire_source_stream_generation(
            &SourceStreamSpec {
                stream_key: "stream:v1:telegram-mcp:api.telegram.org:telegram_bot:123:updates",
                exclusive_host_key: "host:v1:telegram-mcp:api.telegram.org:telegram_bot:123",
                trusted_provider_id: "telegram-mcp",
                recovery_mode: SourceRecoveryMode::Offset,
                intake_scope_digest: "sha256:empty",
            },
            t0 + TimeDelta::seconds(1),
        )
        .expect("stream");

    let provenance = json!({"authority_class": "integration_signal"});
    let target = SourcePendingTarget {
        binding: scope_v1,
        source: "mcp:tg-bot",
        event_name: "telegram.bot.updates",
        subject: Some("msg"),
        group_key: Some("chat:-1001"),
        wake_class: WakeClass::Windowed,
        summary: "msg 1",
        provenance: &provenance,
        projected_hints: None,
    };
    store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key: &stream.stream_key,
                stream_generation: stream.stream_generation,
                lease_token: &stream.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[scope_v1],
                events: &[SourceBatchEvent {
                    source_event_id: "tg:123:1",
                    event_type: "message",
                    occurred_at: t0 + TimeDelta::seconds(2),
                    business_keys: Default::default(),
                    payload: IncomingPayload {
                        content_type: "application/json",
                        bytes: br#"{"id":1}"#,
                    },
                    targets: &[target],
                }],
                cursor: CursorUpdate::Set("offset_1"),
                gap: None,
            },
            t0 + TimeDelta::seconds(2),
        )
        .expect("commit batch");
    assert_eq!(
        store
            .list_pending_source_deliveries_for_binding(scope_v1, 10)
            .unwrap()
            .len(),
        1
    );

    // Editing filters bumps generation (1 -> 2) and invalidates gen-1 pending rows.
    let opts_v2 = McpSubscriptionOptions {
        notify_policy: NotifyPolicy::Coalesced,
        quiet_window_ms: 0,
        max_hold_ms: 0,
        config: json!({
            "connector_id": "tg-bot",
            "event_name": "telegram.bot.updates",
            "arguments": {},
            "delivery_mode": "poll",
            "filters": { "receive": { "include": { "group_key": ["chat:-1002"] } } }
        }),
    };
    let edited = store
        .ensure_mcp_subscription_binding("agent-1", &bid, opts_v2, t0 + TimeDelta::seconds(3))
        .expect("edit filters");
    assert!(edited.created);
    assert_eq!(edited.binding.generation, 2);
    assert!(store
        .list_pending_source_deliveries_for_binding(scope_v1, 10)
        .unwrap()
        .is_empty());
    assert_eq!(
        store
            .count_staged_source_events(&stream.stream_key)
            .unwrap(),
        0
    );
}

#[test]
fn retiring_binding_and_route_switch_atomically_invalidate_pending_deliveries() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).expect("open");
    let t0 = Utc::now();

    let bid = mcp_subscription_binding_id("agent-1", "tg-bot", "telegram.bot.updates", "{}");
    let opts_excl = McpSubscriptionOptions {
        notify_policy: NotifyPolicy::Coalesced,
        quiet_window_ms: 0,
        max_hold_ms: 0,
        config: json!({
            "connector_id": "tg-bot",
            "event_name": "telegram.bot.updates",
            "arguments": {},
            "delivery_mode": "poll",
            "exclusive": {
                "exclusive_host_key": "host:v1:telegram-mcp:api.telegram.org:telegram_bot:123",
                "stream_key": "stream:v1:telegram-mcp:api.telegram.org:telegram_bot:123:updates",
                "trusted_provider_id": "telegram-mcp",
                "recovery_mode": "offset",
                "intake_scope_digest": "sha256:empty"
            }
        }),
    };
    let created = store
        .ensure_mcp_subscription_binding("agent-1", &bid, opts_excl.clone(), t0)
        .expect("create");
    let scope_v1 = BindingScope {
        owner_agent_id: "agent-1",
        binding_id: &bid,
        generation: created.binding.generation,
    };
    store
        .set_binding_status(scope_v1, BindingStatus::Active, t0 + TimeDelta::seconds(1))
        .expect("activate");

    let stream = store
        .acquire_source_stream_generation(
            &SourceStreamSpec {
                stream_key: "stream:v1:telegram-mcp:api.telegram.org:telegram_bot:123:updates",
                exclusive_host_key: "host:v1:telegram-mcp:api.telegram.org:telegram_bot:123",
                trusted_provider_id: "telegram-mcp",
                recovery_mode: SourceRecoveryMode::Offset,
                intake_scope_digest: "sha256:empty",
            },
            t0 + TimeDelta::seconds(1),
        )
        .expect("stream");

    let provenance = json!({"authority_class": "integration_signal"});
    let target = SourcePendingTarget {
        binding: scope_v1,
        source: "mcp:tg-bot",
        event_name: "telegram.bot.updates",
        subject: Some("msg"),
        group_key: Some("chat:-1001"),
        wake_class: WakeClass::Windowed,
        summary: "msg 1",
        provenance: &provenance,
        projected_hints: None,
    };
    store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key: &stream.stream_key,
                stream_generation: stream.stream_generation,
                lease_token: &stream.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[scope_v1],
                events: &[SourceBatchEvent {
                    source_event_id: "tg:123:10",
                    event_type: "message",
                    occurred_at: t0 + TimeDelta::seconds(2),
                    business_keys: Default::default(),
                    payload: IncomingPayload {
                        content_type: "application/json",
                        bytes: br#"{"id":10}"#,
                    },
                    targets: &[target],
                }],
                cursor: CursorUpdate::Set("offset_10"),
                gap: None,
            },
            t0 + TimeDelta::seconds(2),
        )
        .expect("commit batch 1");

    // Retiring (TTL / terminal) must atomically clear remaining pending deliveries and staging counters.
    store
        .retire_mcp_subscription_binding(
            scope_v1,
            Some(BindingStopReason::Expired),
            None,
            t0 + TimeDelta::seconds(3),
        )
        .expect("retire");
    let stream_after_retire = store
        .get_source_stream(&stream.stream_key)
        .unwrap()
        .unwrap();
    assert_eq!(stream_after_retire.pending_delivery_count, 0);
    assert_eq!(stream_after_retire.pending_payload_bytes, 0);
    assert_eq!(
        store
            .count_staged_source_events(&stream.stream_key)
            .unwrap(),
        0
    );

    // Reactivate as exclusive (gen 2), stage a pending event, then switch exclusive -> legacy:
    // generation MUST bump (2 -> 3) and invalidate gen-2 pending rows even when filters are unchanged.
    let gen2 = store
        .ensure_mcp_subscription_binding("agent-1", &bid, opts_excl, t0 + TimeDelta::seconds(4))
        .expect("reactivate");
    assert_eq!(gen2.binding.generation, 2);
    let scope_v2 = BindingScope {
        owner_agent_id: "agent-1",
        binding_id: &bid,
        generation: 2,
    };
    store
        .set_binding_status(scope_v2, BindingStatus::Active, t0 + TimeDelta::seconds(5))
        .expect("activate gen2");
    let target2 = SourcePendingTarget {
        binding: scope_v2,
        source: "mcp:tg-bot",
        event_name: "telegram.bot.updates",
        subject: Some("msg"),
        group_key: Some("chat:-1001"),
        wake_class: WakeClass::Windowed,
        summary: "msg 2",
        provenance: &provenance,
        projected_hints: None,
    };
    store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key: &stream.stream_key,
                stream_generation: stream.stream_generation,
                lease_token: &stream.lease_token,
                expected_committed_cursor: Some("offset_10"),
                expected_last_committed_seq: 1,
                participants: &[scope_v2],
                events: &[SourceBatchEvent {
                    source_event_id: "tg:123:11",
                    event_type: "message",
                    occurred_at: t0 + TimeDelta::seconds(6),
                    business_keys: Default::default(),
                    payload: IncomingPayload {
                        content_type: "application/json",
                        bytes: br#"{"id":11}"#,
                    },
                    targets: &[target2],
                }],
                cursor: CursorUpdate::Set("offset_11"),
                gap: None,
            },
            t0 + TimeDelta::seconds(6),
        )
        .expect("commit batch 2");

    let opts_legacy = McpSubscriptionOptions {
        notify_policy: NotifyPolicy::Coalesced,
        quiet_window_ms: 0,
        max_hold_ms: 0,
        config: json!({
            "connector_id": "tg-bot",
            "event_name": "telegram.bot.updates",
            "arguments": {},
            "delivery_mode": "poll"
        }),
    };
    let switched = store
        .ensure_mcp_subscription_binding("agent-1", &bid, opts_legacy, t0 + TimeDelta::seconds(7))
        .expect("switch to legacy");
    assert!(switched.created);
    assert_eq!(switched.binding.generation, 3);
    assert_eq!(
        store
            .get_source_stream(&stream.stream_key)
            .unwrap()
            .unwrap()
            .pending_delivery_count,
        0
    );
    assert_eq!(
        store
            .count_staged_source_events(&stream.stream_key)
            .unwrap(),
        0
    );
}
