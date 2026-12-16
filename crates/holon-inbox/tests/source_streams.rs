use chrono::{DateTime, TimeDelta, Utc};
use holon_inbox::*;
use serde_json::{json, Value};
use std::sync::{Arc, Barrier};
use std::thread;

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(1_765_872_000 + seconds, 0).expect("valid timestamp")
}

fn active_mcp_binding(
    store: &mut InboxStore,
    owner: &str,
    id: &str,
    config: Value,
) -> (String, String, u64) {
    let ensured = store
        .ensure_mcp_subscription_binding(
            owner,
            id,
            McpSubscriptionOptions {
                notify_policy: NotifyPolicy::Coalesced,
                quiet_window_ms: 0,
                max_hold_ms: 0,
                config,
            },
            at(0),
        )
        .unwrap();
    let scope = BindingScope {
        owner_agent_id: owner,
        binding_id: id,
        generation: ensured.binding.generation,
    };
    store
        .set_binding_status(scope, BindingStatus::Active, at(1))
        .unwrap();
    (
        owner.to_string(),
        id.to_string(),
        ensured.binding.generation,
    )
}

fn scope_of(binding: &(String, String, u64)) -> BindingScope<'_> {
    BindingScope {
        owner_agent_id: &binding.0,
        binding_id: &binding.1,
        generation: binding.2,
    }
}

fn tg_stream_spec(stream_key: &str) -> SourceStreamSpec<'_> {
    SourceStreamSpec {
        stream_key,
        exclusive_host_key: "host:v1:telegram-mcp:api.telegram.org:telegram_bot:7700112233",
        trusted_provider_id: "telegram-mcp",
        recovery_mode: SourceRecoveryMode::Offset,
        intake_scope_digest: "sha256:tg-updates-v1",
    }
}

fn fs_stream_spec(stream_key: &str) -> SourceStreamSpec<'_> {
    SourceStreamSpec {
        stream_key,
        exclusive_host_key: "host:v1:feishu-mcp:open.feishu.cn:feishu_app:cli_example_app_01",
        trusted_provider_id: "feishu-mcp",
        recovery_mode: SourceRecoveryMode::LiveOnly,
        intake_scope_digest: "sha256:fs-live-v1",
    }
}

fn target<'a>(
    binding: BindingScope<'a>,
    event_name: &'a str,
    wake_class: WakeClass,
    summary: &'a str,
    provenance: &'a Value,
) -> SourcePendingTarget<'a> {
    SourcePendingTarget {
        binding,
        source: "mcp_subscription",
        event_name,
        subject: Some("exclusive-event"),
        group_key: Some("chat:-1001001"),
        wake_class,
        summary,
        provenance,
        projected_hints: None,
    }
}

#[test]
fn target_a_succeeds_while_target_b_quota_full_then_reopen_drains_only_b_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inbox.db");
    let stream_key = "stream:v1:telegram-mcp:api.telegram.org:telegram_bot:7700112233:updates";
    let config = InboxConfig {
        max_unread_count: 1,
        ..InboxConfig::default()
    };

    let mut store = InboxStore::open(&path, config.clone()).unwrap();
    let sub_a = active_mcp_binding(
        &mut store,
        "agent_a",
        "sub_tg_a",
        json!({"event_name": "telegram.bot.updates"}),
    );
    let sub_b = active_mcp_binding(
        &mut store,
        "agent_b",
        "sub_tg_b",
        json!({"event_name": "telegram.bot.updates"}),
    );
    // Pre-fill agent_b's inbox unread quota with an unrelated entry.
    let filler = store
        .upsert_binding(
            &BindingSpec {
                binding_id: "b-filler".into(),
                owner_agent_id: "agent_b".into(),
                kind: BindingKind::ExternalTrigger,
                notify_policy: NotifyPolicy::Quiet,
                quiet_window_ms: 0,
                max_hold_ms: 0,
                status: BindingStatus::Active,
                config: json!({}),
            },
            at(1),
        )
        .unwrap();
    let filler_entry = match store
        .ingest(
            BindingScope {
                owner_agent_id: "agent_b",
                binding_id: "b-filler",
                generation: filler.generation,
            },
            IncomingEvent {
                external_event_id: Some("filler-1"),
                business_keys: BusinessKeys::default(),
                source: "external_trigger",
                event_name: "ping",
                subject: None,
                group_key: None,
                wake_class: WakeClass::RecordOnly,
                summary: "fills quota",
                provenance: &json!({}),
                occurred_at: at(2),
                payload: None,
            },
            at(2),
        )
        .unwrap()
    {
        Receipt::Inserted(r) => r,
        other => panic!("unexpected receipt: {other:?}"),
    };

    let stream = store
        .acquire_source_stream_generation(&tg_stream_spec(stream_key), at(3))
        .unwrap();

    let prov_a = json!({"target": "a"});
    let prov_b = json!({"target": "b"});
    let targets = [
        target(
            scope_of(&sub_a),
            "telegram.bot.updates",
            WakeClass::Windowed,
            "m",
            &prov_a,
        ),
        target(
            scope_of(&sub_b),
            "telegram.bot.updates",
            WakeClass::Windowed,
            "m",
            &prov_b,
        ),
    ];
    let events = [
        SourceBatchEvent {
            source_event_id: "telegram:7700112233:9001",
            event_type: "message",
            occurred_at: at(10),
            business_keys: BusinessKeys::default(),
            payload: IncomingPayload {
                content_type: "application/json",
                bytes: br#"{"update_id":9001}"#,
            },
            targets: &targets,
        },
        SourceBatchEvent {
            source_event_id: "telegram:7700112233:9002",
            event_type: "message",
            occurred_at: at(11),
            business_keys: BusinessKeys::default(),
            payload: IncomingPayload {
                content_type: "application/json",
                bytes: br#"{"update_id":9002}"#,
            },
            targets: &targets,
        },
        SourceBatchEvent {
            source_event_id: "telegram:7700112233:9003",
            event_type: "message",
            occurred_at: at(12),
            business_keys: BusinessKeys::default(),
            payload: IncomingPayload {
                content_type: "application/json",
                bytes: br#"{"update_id":9003}"#,
            },
            targets: &targets,
        },
    ];
    store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key,
                stream_generation: stream.stream_generation,
                lease_token: &stream.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[scope_of(&sub_a), scope_of(&sub_b)],
                events: &events,
                cursor: CursorUpdate::Set("tg_v1_offset_9003"),
                gap: None,
            },
            at(13),
        )
        .unwrap();

    // Agent A delivers & ACKs all 3 events one by one (with quota = 1).
    for seq in 1..=3 {
        let out = store
            .deliver_pending_source_delivery(
                PendingDeliveryKey {
                    stream_key,
                    source_seq: seq,
                    binding: scope_of(&sub_a),
                },
                TargetAuthorizationCheck::Authorized,
                None,
                at(20 + seq as i64),
            )
            .unwrap();
        let entry = match out {
            PendingDeliveryOutcome::Delivered {
                receipt: Receipt::Inserted(entry),
                event_payload_freed,
            } => {
                assert!(!event_payload_freed, "B still pending for seq {seq}");
                entry
            }
            other => panic!("unexpected A delivery outcome: {other:?}"),
        };
        store
            .ack_ids("agent_a", &[&entry.entry_id], at(25 + seq as i64))
            .unwrap();
    }

    // Agent B hits UnreadCount backpressure on seq 1; trying seq 2 out of order is rejected.
    let bp = store
        .deliver_pending_source_delivery(
            PendingDeliveryKey {
                stream_key,
                source_seq: 1,
                binding: scope_of(&sub_b),
            },
            TargetAuthorizationCheck::Authorized,
            Some(at(60)),
            at(30),
        )
        .unwrap();
    assert_eq!(
        bp,
        PendingDeliveryOutcome::TargetBackpressure {
            limit: Backpressure::UnreadCount
        }
    );
    let b_binding = store.get_binding("agent_b", "sub_tg_b").unwrap().unwrap();
    assert_eq!(b_binding.spec.status, BindingStatus::Degraded);
    assert_eq!(b_binding.remote_checkpoint, None);

    // Out-of-order attempt on seq 2 MUST fail while seq 1 is unsettled.
    assert!(matches!(
        store.deliver_pending_source_delivery(
            PendingDeliveryKey {
                stream_key,
                source_seq: 2,
                binding: scope_of(&sub_b),
            },
            TargetAuthorizationCheck::Authorized,
            None,
            at(31),
        ),
        Err(InboxError::OutOfOrderPendingDelivery {
            expected_source_seq: 1,
            supplied_source_seq: 2
        })
    ));
    // Direct Tx #2 attempt on seq 1 before next_retry_at respects backoff.
    assert_eq!(
        store
            .deliver_pending_source_delivery(
                PendingDeliveryKey {
                    stream_key,
                    source_seq: 1,
                    binding: scope_of(&sub_b),
                },
                TargetAuthorizationCheck::Authorized,
                None,
                at(40),
            )
            .unwrap(),
        PendingDeliveryOutcome::DeferredBackoff {
            next_retry_at: at(60),
        }
    );
    // Verify attempts/next_retry_at/last_error metadata persisted and untouched by DeferredBackoff.
    let b_rows = store
        .list_pending_source_deliveries_for_binding(scope_of(&sub_b), 10)
        .unwrap();
    assert_eq!(b_rows[0].attempts, 1);
    assert_eq!(b_rows[0].next_retry_at, Some(at(60)));
    assert_eq!(
        b_rows[0].last_error.as_deref(),
        Some("max_unread_count exceeded")
    );

    // Due head-of-line scan respects seq 1's backoff and does NOT leak seq 2.
    assert!(store
        .list_due_pending_source_deliveries(Some(stream_key), at(40), 10)
        .unwrap()
        .is_empty());
    let due_at_60 = store
        .list_due_pending_source_deliveries(Some(stream_key), at(60), 10)
        .unwrap();
    assert_eq!(due_at_60.len(), 1);
    assert_eq!(due_at_60[0].source_seq, 1);

    // Reopen temp inbox.db after restart: A has 0 pending, B has [1, 2, 3] in order.
    drop(store);
    let mut store = InboxStore::open(&path, config).unwrap();
    assert!(store
        .list_pending_source_deliveries_for_binding(scope_of(&sub_a), 10)
        .unwrap()
        .is_empty());
    assert_eq!(
        store
            .list_pending_source_deliveries_for_binding(scope_of(&sub_b), 10)
            .unwrap()
            .iter()
            .map(|p| p.source_seq)
            .collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(store.count_staged_source_events(stream_key).unwrap(), 3);

    // Free B's quota by ACKing its filler entry, then drain B in strict order.
    store
        .ack_ids("agent_b", &[&filler_entry.entry_id], at(61))
        .unwrap();
    let mut delivered_external_ids = Vec::new();
    for seq in 1..=3 {
        let due = store
            .list_due_pending_source_deliveries(Some(stream_key), at(62 + seq as i64), 10)
            .unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].binding_id, "sub_tg_b");
        assert_eq!(due[0].source_seq, seq);
        let out = store
            .deliver_pending_source_delivery(
                PendingDeliveryKey {
                    stream_key,
                    source_seq: seq,
                    binding: scope_of(&sub_b),
                },
                TargetAuthorizationCheck::Authorized,
                None,
                at(62 + seq as i64),
            )
            .unwrap();
        let entry = match out {
            PendingDeliveryOutcome::Delivered {
                receipt: Receipt::Inserted(entry),
                event_payload_freed,
            } => {
                assert!(event_payload_freed, "last target settled must free payload");
                entry
            }
            other => panic!("unexpected B delivery outcome: {other:?}"),
        };
        let detail = store.read_entry_detail("agent_b", &entry.entry_id).unwrap();
        delivered_external_ids.push(detail.metadata.external_event_id.unwrap());
        store
            .ack_ids("agent_b", &[&entry.entry_id], at(65 + seq as i64))
            .unwrap();
    }

    assert_eq!(
        delivered_external_ids,
        vec![
            "telegram:7700112233:9001",
            "telegram:7700112233:9002",
            "telegram:7700112233:9003",
        ]
    );
    assert_eq!(store.agent_status("agent_a").unwrap().head_position, 3);
    assert_eq!(store.count_staged_source_events(stream_key).unwrap(), 0);
    let b_recovered = store.get_binding("agent_b", "sub_tg_b").unwrap().unwrap();
    assert_eq!(b_recovered.spec.status, BindingStatus::Active);
    assert_eq!(b_recovered.remote_checkpoint, None);
    let stream = store.get_source_stream(stream_key).unwrap().unwrap();
    assert_eq!(stream.pending_delivery_count, 0);
    assert_eq!(stream.pending_payload_bytes, 0);
    assert_eq!(
        stream.committed_cursor.as_deref(),
        Some("tg_v1_offset_9003")
    );
}

#[test]
fn same_external_event_id_across_different_streams_stays_isolated() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let sub_1 = active_mcp_binding(&mut store, "agent_a", "sub_s1", json!({}));
    let sub_2 = active_mcp_binding(&mut store, "agent_b", "sub_s2", json!({}));

    let stream_1 = "stream:v1:telegram-mcp:api.telegram.org:telegram_bot:111:updates";
    let stream_2 = "stream:v1:telegram-mcp:api.telegram.org:telegram_bot:222:updates";
    let s1 = store
        .acquire_source_stream_generation(
            &SourceStreamSpec {
                stream_key: stream_1,
                exclusive_host_key: "host:v1:telegram-mcp:api.telegram.org:telegram_bot:111",
                trusted_provider_id: "telegram-mcp",
                recovery_mode: SourceRecoveryMode::Offset,
                intake_scope_digest: "sha256:s1",
            },
            at(1),
        )
        .unwrap();
    let s2 = store
        .acquire_source_stream_generation(
            &SourceStreamSpec {
                stream_key: stream_2,
                exclusive_host_key: "host:v1:telegram-mcp:api.telegram.org:telegram_bot:222",
                trusted_provider_id: "telegram-mcp",
                recovery_mode: SourceRecoveryMode::Offset,
                intake_scope_digest: "sha256:s2",
            },
            at(1),
        )
        .unwrap();

    let prov = json!({});
    let t1 = [target(
        scope_of(&sub_1),
        "telegram.bot.updates",
        WakeClass::Immediate,
        "s1",
        &prov,
    )];
    let t2 = [target(
        scope_of(&sub_2),
        "telegram.bot.updates",
        WakeClass::Immediate,
        "s2",
        &prov,
    )];

    let shared_ext_id = "shared-ext-id-42";
    let e1 = [SourceBatchEvent {
        source_event_id: shared_ext_id,
        event_type: "message",
        occurred_at: at(5),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: br#"{"bot":111}"#,
        },
        targets: &t1,
    }];
    let e2 = [SourceBatchEvent {
        source_event_id: shared_ext_id,
        event_type: "message",
        occurred_at: at(6),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: br#"{"bot":222}"#,
        },
        targets: &t2,
    }];

    store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key: stream_1,
                stream_generation: s1.stream_generation,
                lease_token: &s1.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[scope_of(&sub_1)],
                events: &e1,
                cursor: CursorUpdate::Set("c1"),
                gap: None,
            },
            at(7),
        )
        .unwrap();
    store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key: stream_2,
                stream_generation: s2.stream_generation,
                lease_token: &s2.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[scope_of(&sub_2)],
                events: &e2,
                cursor: CursorUpdate::Set("c2"),
                gap: None,
            },
            at(8),
        )
        .unwrap();

    // Cross-stream due scan (`stream_key = None`) returns both head-of-line items.
    let due_all = store
        .list_due_pending_source_deliveries(None, at(8), 10)
        .unwrap();
    assert_eq!(due_all.len(), 2);
    assert_eq!(due_all[0].stream_key, stream_1);
    assert_eq!(due_all[1].stream_key, stream_2);

    assert!(
        !store
            .get_source_dedup(stream_1, shared_ext_id)
            .unwrap()
            .unwrap()
            .conflict_quarantined
    );
    assert!(
        !store
            .get_source_dedup(stream_2, shared_ext_id)
            .unwrap()
            .unwrap()
            .conflict_quarantined
    );

    let d1 = store
        .deliver_pending_source_delivery(
            PendingDeliveryKey {
                stream_key: stream_1,
                source_seq: 1,
                binding: scope_of(&sub_1),
            },
            TargetAuthorizationCheck::Authorized,
            None,
            at(9),
        )
        .unwrap();
    let d2 = store
        .deliver_pending_source_delivery(
            PendingDeliveryKey {
                stream_key: stream_2,
                source_seq: 1,
                binding: scope_of(&sub_2),
            },
            TargetAuthorizationCheck::Authorized,
            None,
            at(10),
        )
        .unwrap();
    assert!(matches!(
        d1,
        PendingDeliveryOutcome::Delivered {
            receipt: Receipt::Inserted(_),
            event_payload_freed: true
        }
    ));
    assert!(matches!(
        d2,
        PendingDeliveryOutcome::Delivered {
            receipt: Receipt::Inserted(_),
            event_payload_freed: true
        }
    ));
}

#[test]
fn zero_match_commits_dedup_without_payload_and_redelivery_never_recomputes_late_subscription() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let stream_key = "stream:v1:telegram-mcp:api.telegram.org:telegram_bot:7700112233:updates";
    let stream = store
        .acquire_source_stream_generation(&tg_stream_spec(stream_key), at(1))
        .unwrap();

    // Commit zero-match event: records source dedup and advances cursor, stores 0 payloads.
    let no_match_events = [SourceBatchEvent {
        source_event_id: "telegram:7700112233:9002",
        event_type: "message",
        occurred_at: at(2),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: br#"{"updateId":9002,"chatId":"-1009999"}"#,
        },
        targets: &[],
    }];
    let out = store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key,
                stream_generation: stream.stream_generation,
                lease_token: &stream.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[],
                events: &no_match_events,
                cursor: CursorUpdate::Set("tg_v1_offset_9002"),
                gap: None,
            },
            at(3),
        )
        .unwrap();
    assert!(matches!(
        out,
        SourceBatchCommitOutcome::Committed { ref stream, ref events }
            if stream.committed_cursor.as_deref() == Some("tg_v1_offset_9002")
                && stream.pending_delivery_count == 0
                && stream.pending_payload_bytes == 0
                && events == &[SourceEventCommitOutcome::Committed { source_seq: 1, staged_targets: 0 }]
    ));
    assert_eq!(store.count_staged_source_events(stream_key).unwrap(), 0);
    let dedup = store
        .get_source_dedup(stream_key, "telegram:7700112233:9002")
        .unwrap()
        .unwrap();
    assert_eq!(dedup.source_seq, 1);
    assert!(!dedup.conflict_quarantined);

    // Add a new matching subscription later and redeliver 9002 (same payload).
    let sub_late = active_mcp_binding(&mut store, "agent_c", "sub_tg_c_late", json!({}));
    let prov = json!({});
    let late_targets = [target(
        scope_of(&sub_late),
        "telegram.bot.updates",
        WakeClass::Immediate,
        "late",
        &prov,
    )];
    let redeliver_same = [SourceBatchEvent {
        source_event_id: "telegram:7700112233:9002",
        event_type: "message",
        occurred_at: at(2),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: br#"{"updateId":9002,"chatId":"-1009999"}"#,
        },
        targets: &late_targets,
    }];
    let dup = store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key,
                stream_generation: stream.stream_generation,
                lease_token: &stream.lease_token,
                expected_committed_cursor: Some("tg_v1_offset_9002"),
                expected_last_committed_seq: 1,
                participants: &[scope_of(&sub_late)],
                events: &redeliver_same,
                cursor: CursorUpdate::from_wire(Some("")),
                gap: None,
            },
            at(4),
        )
        .unwrap();
    assert!(matches!(
        dup,
        SourceBatchCommitOutcome::Committed { ref stream, ref events }
            if stream.committed_cursor.as_deref() == Some("tg_v1_offset_9002")
                && events == &[SourceEventCommitOutcome::Duplicate { source_seq: 1 }]
    ));
    assert!(store
        .list_pending_source_deliveries_for_binding(scope_of(&sub_late), 10)
        .unwrap()
        .is_empty());
    assert_eq!(store.count_staged_source_events(stream_key).unwrap(), 0);

    // Redeliver 9002 with conflicting payload: sets conflict_quarantined without
    // recomputing targets or overwriting the original payload_sha256.
    let original_sha = dedup.payload_sha256;
    let redeliver_conflict = [SourceBatchEvent {
        source_event_id: "telegram:7700112233:9002",
        event_type: "message",
        occurred_at: at(2),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: br#"{"updateId":9002,"tampered":true}"#,
        },
        targets: &late_targets,
    }];
    let conflict = store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key,
                stream_generation: stream.stream_generation,
                lease_token: &stream.lease_token,
                expected_committed_cursor: Some("tg_v1_offset_9002"),
                expected_last_committed_seq: 1,
                participants: &[scope_of(&sub_late)],
                events: &redeliver_conflict,
                cursor: CursorUpdate::Unchanged,
                gap: None,
            },
            at(5),
        )
        .unwrap();
    assert!(matches!(
        conflict,
        SourceBatchCommitOutcome::Committed { ref events, .. }
            if events == &[SourceEventCommitOutcome::ConflictQuarantined { source_seq: 1 }]
    ));
    let quarantined = store
        .get_source_dedup(stream_key, "telegram:7700112233:9002")
        .unwrap()
        .unwrap();
    assert!(quarantined.conflict_quarantined);
    assert_eq!(quarantined.payload_sha256, original_sha);
    assert!(store
        .list_pending_source_deliveries_for_binding(scope_of(&sub_late), 10)
        .unwrap()
        .is_empty());

    // Same-batch duplicate with tampered payload (tg_step_13): keeps first match and quarantines.
    let same_batch = [
        SourceBatchEvent {
            source_event_id: "telegram:7700112233:9020",
            event_type: "message",
            occurred_at: at(6),
            business_keys: BusinessKeys::default(),
            payload: IncomingPayload {
                content_type: "application/json",
                bytes: br#"{"updateId":9020,"text":"original"}"#,
            },
            targets: &late_targets,
        },
        SourceBatchEvent {
            source_event_id: "telegram:7700112233:9020",
            event_type: "message",
            occurred_at: at(6),
            business_keys: BusinessKeys::default(),
            payload: IncomingPayload {
                content_type: "application/json",
                bytes: br#"{"updateId":9020,"text":"tampered"}"#,
            },
            targets: &late_targets,
        },
    ];
    let sb = store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key,
                stream_generation: stream.stream_generation,
                lease_token: &stream.lease_token,
                expected_committed_cursor: Some("tg_v1_offset_9002"),
                expected_last_committed_seq: 1,
                participants: &[scope_of(&sub_late)],
                events: &same_batch,
                cursor: CursorUpdate::Set("tg_v1_offset_9020"),
                gap: None,
            },
            at(7),
        )
        .unwrap();
    assert!(matches!(
        sb,
        SourceBatchCommitOutcome::Committed { ref events, .. }
            if events == &[
                SourceEventCommitOutcome::Committed { source_seq: 2, staged_targets: 1 },
                SourceEventCommitOutcome::ConflictQuarantined { source_seq: 2 },
            ]
    ));
    assert!(
        store
            .get_source_dedup(stream_key, "telegram:7700112233:9020")
            .unwrap()
            .unwrap()
            .conflict_quarantined
    );
    assert_eq!(
        store
            .list_pending_source_deliveries_for_binding(scope_of(&sub_late), 10)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn stale_stream_generation_lease_token_and_stream_conflicts_are_rejected() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let stream_key = "stream:v1:telegram-mcp:api.telegram.org:telegram_bot:7700112233:updates";
    let sub_a = active_mcp_binding(&mut store, "agent_a", "sub_tg_a", json!({}));

    let s1 = store
        .ensure_source_stream(&tg_stream_spec(stream_key), at(1))
        .unwrap();
    assert_eq!(s1.stream_generation, 1);
    assert!(!s1.lease_token.is_empty());

    // Idempotent ensure does not bump generation or rotate lease_token.
    let s1_again = store
        .ensure_source_stream(&tg_stream_spec(stream_key), at(1))
        .unwrap();
    assert_eq!(s1_again.stream_generation, 1);
    assert_eq!(s1_again.lease_token, s1.lease_token);

    // Incompatible recovery mode or intake_scope_digest is rejected.
    let bad_digest = SourceStreamSpec {
        intake_scope_digest: "sha256:different",
        ..tg_stream_spec(stream_key)
    };
    assert!(matches!(
        store.ensure_source_stream(&bad_digest, at(2)),
        Err(InboxError::SourceStreamConflict(_))
    ));
    let bad_mode = SourceStreamSpec {
        recovery_mode: SourceRecoveryMode::LiveOnly,
        ..tg_stream_spec(stream_key)
    };
    assert!(matches!(
        store.acquire_source_stream_generation(&bad_mode, at(2)),
        Err(InboxError::SourceStreamConflict(_))
    ));

    // Acquiring on an existing compatible stream bumps generation AND rotates lease_token.
    let s2 = store
        .acquire_source_stream_generation(&tg_stream_spec(stream_key), at(3))
        .unwrap();
    assert_eq!(s2.stream_generation, 2);
    assert_ne!(s2.lease_token, s1.lease_token);

    // Fenced advance bumps 2 -> 3 and rotates lease_token again.
    let s3 = store
        .advance_source_stream_generation(stream_key, 2, at(3))
        .unwrap();
    assert_eq!(s3.stream_generation, 3);
    assert_ne!(s3.lease_token, s2.lease_token);
    assert!(matches!(
        store.advance_source_stream_generation(stream_key, 2, at(3)),
        Err(InboxError::StaleStreamGeneration {
            expected: 3,
            supplied: 2
        })
    ));

    // Late write carrying old stream_generation is rejected; cursor and dedup stay untouched.
    let prov = json!({});
    let targets = [target(
        scope_of(&sub_a),
        "telegram.bot.updates",
        WakeClass::Immediate,
        "late",
        &prov,
    )];
    let events = [SourceBatchEvent {
        source_event_id: "telegram:7700112233:9003",
        event_type: "message",
        occurred_at: at(4),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: br#"{"updateId":9003}"#,
        },
        targets: &targets,
    }];
    assert!(matches!(
        store.commit_source_batch(
            &SourceBatchCommit {
                stream_key,
                stream_generation: s1.stream_generation,
                lease_token: &s1.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[scope_of(&sub_a)],
                events: &events,
                cursor: CursorUpdate::Set("tg_v1_offset_9003"),
                gap: None,
            },
            at(5),
        ),
        Err(InboxError::StaleStreamGeneration {
            expected: 3,
            supplied: 1
        })
    ));
    // Matching generation with stale lease_token is also rejected.
    assert!(matches!(
        store.commit_source_batch(
            &SourceBatchCommit {
                stream_key,
                stream_generation: s3.stream_generation,
                lease_token: &s2.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[scope_of(&sub_a)],
                events: &events,
                cursor: CursorUpdate::Set("tg_v1_offset_9003"),
                gap: None,
            },
            at(5),
        ),
        Err(InboxError::StaleStreamLease)
    ));
    assert_eq!(
        store
            .get_source_stream(stream_key)
            .unwrap()
            .unwrap()
            .committed_cursor,
        None
    );
    assert!(store
        .get_source_dedup(stream_key, "telegram:7700112233:9003")
        .unwrap()
        .is_none());

    // Stale expected cursor and stale expected sequence are rejected.
    assert!(matches!(
        store.commit_source_batch(
            &SourceBatchCommit {
                stream_key,
                stream_generation: s3.stream_generation,
                lease_token: &s3.lease_token,
                expected_committed_cursor: Some("wrong-cursor"),
                expected_last_committed_seq: 0,
                participants: &[scope_of(&sub_a)],
                events: &events,
                cursor: CursorUpdate::Set("tg_v1_offset_9003"),
                gap: None,
            },
            at(6),
        ),
        Err(InboxError::StaleStreamCursor)
    ));
    assert!(matches!(
        store.commit_source_batch(
            &SourceBatchCommit {
                stream_key,
                stream_generation: s3.stream_generation,
                lease_token: &s3.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 99,
                participants: &[scope_of(&sub_a)],
                events: &events,
                cursor: CursorUpdate::Set("tg_v1_offset_9003"),
                gap: None,
            },
            at(6),
        ),
        Err(InboxError::StaleStreamSequence {
            expected: 0,
            supplied: 99
        })
    ));

    // Resetting and recreating at generation 1 mints a new lease_token, so
    // old collector s1 (gen=1, old lease_token) remains fenced.
    store.reset_exclusive_source_stream(stream_key).unwrap();
    let s_recreated = store
        .acquire_source_stream_generation(&tg_stream_spec(stream_key), at(7))
        .unwrap();
    assert_eq!(s_recreated.stream_generation, 1);
    assert_ne!(s_recreated.lease_token, s1.lease_token);
    assert!(matches!(
        store.commit_source_batch(
            &SourceBatchCommit {
                stream_key,
                stream_generation: s1.stream_generation,
                lease_token: &s1.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[scope_of(&sub_a)],
                events: &events,
                cursor: CursorUpdate::Set("tg_v1_offset_9003"),
                gap: None,
            },
            at(8),
        ),
        Err(InboxError::StaleStreamLease)
    ));
}

#[test]
fn pause_resume_revoke_generation_bump_and_delete_recreate_isolate_pending_targets() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let stream_key =
        "stream:v1:feishu-mcp:open.feishu.cn:feishu_app:cli_example_app_01:live_events";
    let sub_a = active_mcp_binding(&mut store, "agent_a", "sub_fs_a", json!({}));
    let sub_b = active_mcp_binding(&mut store, "agent_b", "sub_fs_b", json!({}));
    let stream = store
        .acquire_source_stream_generation(&fs_stream_spec(stream_key), at(1))
        .unwrap();

    let prov_a = json!({"binding": "sub_fs_a"});
    let prov_b = json!({"binding": "sub_fs_b"});
    let targets = [
        target(
            scope_of(&sub_a),
            "feishu.chat.messages",
            WakeClass::Windowed,
            "chat msg",
            &prov_a,
        ),
        target(
            scope_of(&sub_b),
            "feishu.mentions",
            WakeClass::Immediate,
            "mention msg",
            &prov_b,
        ),
    ];
    let ev1 = [SourceBatchEvent {
        source_event_id: "feishu:event:ev_201",
        event_type: "im.message.receive_v1",
        occurred_at: at(10),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: br#"{"messageId":"om_201"}"#,
        },
        targets: &targets,
    }];
    store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key,
                stream_generation: stream.stream_generation,
                lease_token: &stream.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[scope_of(&sub_a), scope_of(&sub_b)],
                events: &ev1,
                cursor: CursorUpdate::Set("ep1_seq1"),
                gap: None,
            },
            at(11),
        )
        .unwrap();

    // 1. Pause sub_a: retained pending row is NOT deleted, Tx #2 defers it,
    // Tx #1 rejects sub_a as participant, while healthy sub_b drains normally.
    store
        .set_binding_status(scope_of(&sub_a), BindingStatus::Paused, at(12))
        .unwrap();
    assert_eq!(
        store
            .deliver_pending_source_delivery(
                PendingDeliveryKey {
                    stream_key,
                    source_seq: 1,
                    binding: scope_of(&sub_a),
                },
                TargetAuthorizationCheck::Authorized,
                None,
                at(13),
            )
            .unwrap(),
        PendingDeliveryOutcome::DeferredPaused
    );
    let due = store
        .list_due_pending_source_deliveries(Some(stream_key), at(13), 10)
        .unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].binding_id, "sub_fs_b");
    assert_eq!(due[0].wake_class, WakeClass::Immediate);

    assert!(matches!(
        store.commit_source_batch(
            &SourceBatchCommit {
                stream_key,
                stream_generation: stream.stream_generation,
                lease_token: &stream.lease_token,
                expected_committed_cursor: Some("ep1_seq1"),
                expected_last_committed_seq: 1,
                participants: &[scope_of(&sub_a)],
                events: &[],
                cursor: CursorUpdate::Unchanged,
                gap: None,
            },
            at(14),
        ),
        Err(InboxError::BindingInactive(BindingStatus::Paused))
    ));

    let db = store
        .deliver_pending_source_delivery(
            PendingDeliveryKey {
                stream_key,
                source_seq: 1,
                binding: scope_of(&sub_b),
            },
            TargetAuthorizationCheck::Authorized,
            None,
            at(15),
        )
        .unwrap();
    assert!(matches!(
        db,
        PendingDeliveryOutcome::Delivered {
            receipt: Receipt::Inserted(_),
            event_payload_freed: false
        }
    ));
    assert_eq!(store.count_staged_source_events(stream_key).unwrap(), 1);

    // 2. Resume sub_a (same generation): retained pending row drains and frees payload.
    store
        .set_binding_status(scope_of(&sub_a), BindingStatus::Active, at(16))
        .unwrap();
    let da = store
        .deliver_pending_source_delivery(
            PendingDeliveryKey {
                stream_key,
                source_seq: 1,
                binding: scope_of(&sub_a),
            },
            TargetAuthorizationCheck::Authorized,
            None,
            at(17),
        )
        .unwrap();
    assert!(matches!(
        da,
        PendingDeliveryOutcome::Delivered {
            receipt: Receipt::Inserted(_),
            event_payload_freed: true
        }
    ));
    assert_eq!(store.count_staged_source_events(stream_key).unwrap(), 0);

    // 3. Generation bump (filter edit) invalidates old pending rows and NEVER hands off to gen+1.
    let ev2 = [SourceBatchEvent {
        source_event_id: "feishu:event:ev_202",
        event_type: "im.message.receive_v1",
        occurred_at: at(20),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: br#"{"messageId":"om_202"}"#,
        },
        targets: &targets,
    }];
    store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key,
                stream_generation: stream.stream_generation,
                lease_token: &stream.lease_token,
                expected_committed_cursor: Some("ep1_seq1"),
                expected_last_committed_seq: 1,
                participants: &[scope_of(&sub_a), scope_of(&sub_b)],
                events: &ev2,
                cursor: CursorUpdate::Set("ep1_seq2"),
                gap: None,
            },
            at(21),
        )
        .unwrap();

    let sub_a_gen2 = store
        .bump_or_revoke_binding_generation(scope_of(&sub_a), BindingStatus::Active, at(22))
        .unwrap();
    assert_eq!(sub_a_gen2.generation, 2);
    assert!(store
        .list_pending_source_deliveries_for_binding(scope_of(&sub_a), 10)
        .unwrap()
        .is_empty());
    assert!(store
        .list_pending_source_deliveries_for_binding(
            BindingScope {
                owner_agent_id: "agent_a",
                binding_id: "sub_fs_a",
                generation: 2
            },
            10
        )
        .unwrap()
        .is_empty());
    assert_eq!(store.count_staged_source_events(stream_key).unwrap(), 1);

    // 4. Authorization revocation at Tx #2 invalidates sub_b's pending row and frees payload.
    let revoked = store
        .deliver_pending_source_delivery(
            PendingDeliveryKey {
                stream_key,
                source_seq: 2,
                binding: scope_of(&sub_b),
            },
            TargetAuthorizationCheck::Revoked,
            None,
            at(23),
        )
        .unwrap();
    assert_eq!(
        revoked,
        PendingDeliveryOutcome::Invalidated {
            invalidated_count: 1,
            freed_events: 1,
            reason: PendingInvalidationReason::AuthorizationRevoked,
        }
    );
    assert_eq!(store.count_staged_source_events(stream_key).unwrap(), 0);

    // 5. Revoke + recreate AND purge_agent + recreate never inherit old pending rows.
    let sub_a_v2 = ("agent_a".to_string(), "sub_fs_a".to_string(), 2_u64);
    let targets_v2 = [
        target(
            scope_of(&sub_a_v2),
            "feishu.chat.messages",
            WakeClass::Immediate,
            "v2",
            &prov_a,
        ),
        target(
            scope_of(&sub_b),
            "feishu.mentions",
            WakeClass::Immediate,
            "v2",
            &prov_b,
        ),
    ];
    let ev3 = [SourceBatchEvent {
        source_event_id: "feishu:event:ev_203",
        event_type: "im.message.receive_v1",
        occurred_at: at(30),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: br#"{"messageId":"om_203"}"#,
        },
        targets: &targets_v2,
    }];
    store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key,
                stream_generation: stream.stream_generation,
                lease_token: &stream.lease_token,
                expected_committed_cursor: Some("ep1_seq2"),
                expected_last_committed_seq: 2,
                participants: &[scope_of(&sub_a_v2), scope_of(&sub_b)],
                events: &ev3,
                cursor: CursorUpdate::Set("ep1_seq3"),
                gap: None,
            },
            at(31),
        )
        .unwrap();

    store
        .bump_or_revoke_binding_generation(scope_of(&sub_a_v2), BindingStatus::Revoked, at(32))
        .unwrap();
    let recreated_a = store
        .ensure_mcp_subscription_binding(
            "agent_a",
            "sub_fs_a",
            McpSubscriptionOptions {
                notify_policy: NotifyPolicy::Coalesced,
                quiet_window_ms: 0,
                max_hold_ms: 0,
                config: json!({}),
            },
            at(33),
        )
        .unwrap();
    assert_eq!(recreated_a.binding.generation, 4);
    assert!(store
        .list_pending_source_deliveries_for_binding(
            BindingScope {
                owner_agent_id: "agent_a",
                binding_id: "sub_fs_a",
                generation: 4
            },
            10
        )
        .unwrap()
        .is_empty());

    store.purge_agent("agent_b").unwrap();
    assert_eq!(store.count_staged_source_events(stream_key).unwrap(), 0);
    let stream = store.get_source_stream(stream_key).unwrap().unwrap();
    assert_eq!(stream.pending_delivery_count, 0);
    assert_eq!(stream.pending_payload_bytes, 0);
    let recreated_b = active_mcp_binding(&mut store, "agent_b", "sub_fs_b", json!({}));
    assert_eq!(recreated_b.2, 1);
    assert!(store
        .list_pending_source_deliveries_for_binding(scope_of(&recreated_b), 10)
        .unwrap()
        .is_empty());
}

#[test]
fn capacity_backpressure_and_source_dedup_pruning_never_evict_unsettled_targets() {
    let config = InboxConfig {
        max_payload_bytes: 128,
        max_pending_deliveries_per_stream: 2,
        max_pending_payload_bytes_per_stream: 64,
        source_dedup_tombstone_ttl: TimeDelta::seconds(100),
        max_source_dedup_entries_per_stream: 2,
        ..InboxConfig::default()
    };
    let mut store = InboxStore::open_in_memory(config).unwrap();
    let sub_a = active_mcp_binding(&mut store, "agent_a", "sub_a", json!({}));
    let sub_b = active_mcp_binding(&mut store, "agent_b", "sub_b", json!({}));
    let tg_key = "stream:v1:telegram-mcp:api.telegram.org:telegram_bot:7700112233:updates";
    let fs_key = "stream:v1:feishu-mcp:open.feishu.cn:feishu_app:cli_example_app_01:live_events";
    let tg = store
        .acquire_source_stream_generation(&tg_stream_spec(tg_key), at(0))
        .unwrap();
    let fs = store
        .acquire_source_stream_generation(&fs_stream_spec(fs_key), at(0))
        .unwrap();

    let prov = json!({});
    let two_targets = [
        target(
            scope_of(&sub_a),
            "telegram.bot.updates",
            WakeClass::Immediate,
            "m",
            &prov,
        ),
        target(
            scope_of(&sub_b),
            "telegram.bot.updates",
            WakeClass::Immediate,
            "m",
            &prov,
        ),
    ];
    let one_target = [target(
        scope_of(&sub_a),
        "telegram.bot.updates",
        WakeClass::Immediate,
        "m",
        &prov,
    )];

    // 1. Offset stream per-event max_payload_bytes exceeded -> SourceBackpressure(EventPayloadBytes).
    let huge = vec![b'x'; 200];
    let huge_ev = [SourceBatchEvent {
        source_event_id: "tg:huge",
        event_type: "message",
        occurred_at: at(1),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: &huge,
        },
        targets: &one_target,
    }];
    assert!(matches!(
        store.commit_source_batch(
            &SourceBatchCommit {
                stream_key: tg_key,
                stream_generation: tg.stream_generation,
                lease_token: &tg.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[scope_of(&sub_a)],
                events: &huge_ev,
                cursor: CursorUpdate::Set("c_huge"),
                gap: None,
            },
            at(1),
        ),
        Err(InboxError::SourceBackpressure(
            SourceBackpressure::EventPayloadBytes
        ))
    ));
    assert_eq!(
        store
            .get_source_stream(tg_key)
            .unwrap()
            .unwrap()
            .committed_cursor,
        None
    );

    // 2. Offset stream: fill to 2 pending deliveries (limit = 2).
    let ev1 = [SourceBatchEvent {
        source_event_id: "tg:1",
        event_type: "message",
        occurred_at: at(2),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: b"1234567890", // 10 bytes
        },
        targets: &two_targets,
    }];
    store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key: tg_key,
                stream_generation: tg.stream_generation,
                lease_token: &tg.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[scope_of(&sub_a), scope_of(&sub_b)],
                events: &ev1,
                cursor: CursorUpdate::Set("c1"),
                gap: None,
            },
            at(2),
        )
        .unwrap();

    // Next batch overflows pending delivery count -> aborted, cursor stays "c1", dedup absent.
    let ev2 = [SourceBatchEvent {
        source_event_id: "tg:2",
        event_type: "message",
        occurred_at: at(3),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: b"ok",
        },
        targets: &one_target,
    }];
    assert!(matches!(
        store.commit_source_batch(
            &SourceBatchCommit {
                stream_key: tg_key,
                stream_generation: tg.stream_generation,
                lease_token: &tg.lease_token,
                expected_committed_cursor: Some("c1"),
                expected_last_committed_seq: 1,
                participants: &[scope_of(&sub_a)],
                events: &ev2,
                cursor: CursorUpdate::Set("c2"),
                gap: None,
            },
            at(3),
        ),
        Err(InboxError::SourceBackpressure(
            SourceBackpressure::PendingDeliveries {
                current: 2,
                needed: 1,
                limit: 2
            }
        ))
    ));
    assert_eq!(
        store
            .get_source_stream(tg_key)
            .unwrap()
            .unwrap()
            .committed_cursor
            .as_deref(),
        Some("c1")
    );
    assert!(store.get_source_dedup(tg_key, "tg:2").unwrap().is_none());

    // Settle sub_b so count drops to 1; now test pending_payload_bytes limit (10 + 60 > 64).
    store
        .deliver_pending_source_delivery(
            PendingDeliveryKey {
                stream_key: tg_key,
                source_seq: 1,
                binding: scope_of(&sub_b),
            },
            TargetAuthorizationCheck::Authorized,
            None,
            at(4),
        )
        .unwrap();
    let sixty = vec![b'b'; 60];
    let ev2_bytes = [SourceBatchEvent {
        source_event_id: "tg:2_bytes",
        event_type: "message",
        occurred_at: at(5),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: &sixty,
        },
        targets: &one_target,
    }];
    assert!(matches!(
        store.commit_source_batch(
            &SourceBatchCommit {
                stream_key: tg_key,
                stream_generation: tg.stream_generation,
                lease_token: &tg.lease_token,
                expected_committed_cursor: Some("c1"),
                expected_last_committed_seq: 1,
                participants: &[scope_of(&sub_a)],
                events: &ev2_bytes,
                cursor: CursorUpdate::Set("c2_bytes"),
                gap: None,
            },
            at(5),
        ),
        Err(InboxError::SourceBackpressure(
            SourceBackpressure::PendingPayloadBytes {
                current: 10,
                needed: 60,
                limit: 64
            }
        ))
    ));
    assert!(store
        .get_source_dedup(tg_key, "tg:2_bytes")
        .unwrap()
        .is_none());

    // 3. Source dedup pruning protects unsettled tg:1 even past TTL and past max_source_dedup_entries!
    for idx in 10..14 {
        let id = format!("tg:nomatch:{idx}");
        let nm = [SourceBatchEvent {
            source_event_id: &id,
            event_type: "message",
            occurred_at: at(idx),
            business_keys: BusinessKeys::default(),
            payload: IncomingPayload {
                content_type: "application/json",
                bytes: b"{}",
            },
            targets: &[],
        }];
        let cur = format!("c_nm_{idx}");
        let prev = store.get_source_stream(tg_key).unwrap().unwrap();
        store
            .commit_source_batch(
                &SourceBatchCommit {
                    stream_key: tg_key,
                    stream_generation: prev.stream_generation,
                    lease_token: &prev.lease_token,
                    expected_committed_cursor: prev.committed_cursor.as_deref(),
                    expected_last_committed_seq: prev.last_committed_seq,
                    participants: &[],
                    events: &nm,
                    cursor: CursorUpdate::Set(&cur),
                    gap: None,
                },
                at(idx),
            )
            .unwrap();
    }
    assert!(store.get_source_dedup(tg_key, "tg:1").unwrap().is_some());
    assert!(store
        .get_source_dedup(tg_key, "tg:nomatch:10")
        .unwrap()
        .is_none());
    assert!(store
        .get_source_dedup(tg_key, "tg:nomatch:11")
        .unwrap()
        .is_none());
    assert!(store
        .get_source_dedup(tg_key, "tg:nomatch:13")
        .unwrap()
        .is_some());

    // Cap-evicted tg:nomatch:10 can now be re-accepted with a fresh source_seq.
    let prev = store.get_source_stream(tg_key).unwrap().unwrap();
    let reaccept = [SourceBatchEvent {
        source_event_id: "tg:nomatch:10",
        event_type: "message",
        occurred_at: at(15),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: b"{}",
        },
        targets: &[],
    }];
    let reaccept_out = store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key: tg_key,
                stream_generation: prev.stream_generation,
                lease_token: &prev.lease_token,
                expected_committed_cursor: prev.committed_cursor.as_deref(),
                expected_last_committed_seq: prev.last_committed_seq,
                participants: &[],
                events: &reaccept,
                cursor: CursorUpdate::Set("c_reaccept"),
                gap: None,
            },
            at(15),
        )
        .unwrap();
    assert!(matches!(
        reaccept_out,
        SourceBatchCommitOutcome::Committed { ref events, .. }
            if events == &[SourceEventCommitOutcome::Committed { source_seq: 6, staged_targets: 0 }]
    ));

    // Advance past TTL: settled rows expire, unsettled tg:1 is STILL preserved!
    let prune = store
        .prune_retained(at(500), TimeDelta::seconds(0))
        .unwrap();
    assert!(prune.source_dedup_deleted >= 1);
    assert!(store.get_source_dedup(tg_key, "tg:1").unwrap().is_some());

    // Once sub_a settles tg:1, TTL pruning deletes tg:1 and allows re-acceptance at a new seq.
    store
        .deliver_pending_source_delivery(
            PendingDeliveryKey {
                stream_key: tg_key,
                source_seq: 1,
                binding: scope_of(&sub_a),
            },
            TargetAuthorizationCheck::Authorized,
            None,
            at(501),
        )
        .unwrap();
    assert_eq!(store.prune_source_dedup(at(502)).unwrap(), 1);
    assert!(store.get_source_dedup(tg_key, "tg:1").unwrap().is_none());
    let prev = store.get_source_stream(tg_key).unwrap().unwrap();
    assert_eq!(prev.source_dedup_count, 0);
    let tg1_again = [SourceBatchEvent {
        source_event_id: "tg:1",
        event_type: "message",
        occurred_at: at(503),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: b"{}",
        },
        targets: &[],
    }];
    let reaccepted_tg1 = store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key: tg_key,
                stream_generation: prev.stream_generation,
                lease_token: &prev.lease_token,
                expected_committed_cursor: prev.committed_cursor.as_deref(),
                expected_last_committed_seq: prev.last_committed_seq,
                participants: &[],
                events: &tg1_again,
                cursor: CursorUpdate::Set("c_tg1_again"),
                gap: None,
            },
            at(503),
        )
        .unwrap();
    assert!(matches!(
        reaccepted_tg1,
        SourceBatchCommitOutcome::Committed { ref events, .. }
            if events == &[SourceEventCommitOutcome::Committed { source_seq: 7, staged_targets: 0 }]
    ));

    // 4. LiveOnly stream overflow preserves committed pending, advances cursor, records gap.
    let fs_targets = [
        target(
            scope_of(&sub_a),
            "feishu.chat.messages",
            WakeClass::Immediate,
            "fs",
            &prov,
        ),
        target(
            scope_of(&sub_b),
            "feishu.mentions",
            WakeClass::Immediate,
            "fs",
            &prov,
        ),
    ];
    let fs_ev1 = [SourceBatchEvent {
        source_event_id: "fs:1",
        event_type: "im.message.receive_v1",
        occurred_at: at(600),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: b"12345",
        },
        targets: &fs_targets,
    }];
    store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key: fs_key,
                stream_generation: fs.stream_generation,
                lease_token: &fs.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[scope_of(&sub_a), scope_of(&sub_b)],
                events: &fs_ev1,
                cursor: CursorUpdate::Set("fs_c1"),
                gap: None,
            },
            at(600),
        )
        .unwrap();

    let fs_ev2 = [SourceBatchEvent {
        source_event_id: "fs:2",
        event_type: "im.message.receive_v1",
        occurred_at: at(601),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: b"12345",
        },
        targets: &fs_targets,
    }];
    let live_overflow = store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key: fs_key,
                stream_generation: fs.stream_generation,
                lease_token: &fs.lease_token,
                expected_committed_cursor: Some("fs_c1"),
                expected_last_committed_seq: 1,
                participants: &[scope_of(&sub_a), scope_of(&sub_b)],
                events: &fs_ev2,
                cursor: CursorUpdate::Set("fs_c2"),
                gap: None,
            },
            at(601),
        )
        .unwrap();
    match live_overflow {
        SourceBatchCommitOutcome::LiveOnlyBackpressureOverflow { stream, limit } => {
            assert_eq!(stream.committed_cursor.as_deref(), Some("fs_c2"));
            assert_eq!(stream.pending_delivery_count, 2);
            assert!(stream.gap_detected);
            let gap = stream.last_gap.expect("gap recorded");
            assert_eq!(gap.kind, SourceGapKind::HostBackpressureOverflow);
            assert!(!gap.replayable);
            assert_eq!(gap.since_cursor.as_deref(), Some("fs_c1"));
            assert!(matches!(
                limit,
                SourceBackpressure::PendingDeliveries {
                    current: 2,
                    needed: 2,
                    limit: 2
                }
            ));
        }
        other => panic!("expected live_only overflow, got {other:?}"),
    }
    assert!(store.get_source_dedup(fs_key, "fs:2").unwrap().is_none());
    assert_eq!(store.count_staged_source_events(fs_key).unwrap(), 1);
}

#[test]
fn live_only_single_event_oversize_and_mid_batch_overflow_advance_cursor_with_gap() {
    let config = InboxConfig {
        max_payload_bytes: 32,
        max_pending_deliveries_per_stream: 2,
        ..InboxConfig::default()
    };
    let mut store = InboxStore::open_in_memory(config).unwrap();
    let sub_a = active_mcp_binding(&mut store, "agent_a", "sub_a", json!({}));
    let fs_key = "stream:v1:feishu-mcp:open.feishu.cn:feishu_app:cli_example_app_01:live_events";
    let fs = store
        .acquire_source_stream_generation(&fs_stream_spec(fs_key), at(0))
        .unwrap();

    let prov = json!({});
    let one_target = [target(
        scope_of(&sub_a),
        "feishu.chat.messages",
        WakeClass::Immediate,
        "fs",
        &prov,
    )];

    // 1. Seed 1 valid pending event so staging has 1/2 slots used.
    let ev1 = [SourceBatchEvent {
        source_event_id: "fs:seed",
        event_type: "im.message.receive_v1",
        occurred_at: at(1),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: b"seed",
        },
        targets: &one_target,
    }];
    store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key: fs_key,
                stream_generation: fs.stream_generation,
                lease_token: &fs.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[scope_of(&sub_a)],
                events: &ev1,
                cursor: CursorUpdate::Set("fs_c1"),
                gap: None,
            },
            at(1),
        )
        .unwrap();

    // 2. Single oversized poison event (> 32 bytes) on live_only advances cursor
    // and records host_backpressure_overflow instead of wedging the stream.
    let oversized = vec![b'z'; 64];
    let poison_ev = [SourceBatchEvent {
        source_event_id: "fs:poison",
        event_type: "im.message.receive_v1",
        occurred_at: at(2),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: &oversized,
        },
        targets: &one_target,
    }];
    let out = store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key: fs_key,
                stream_generation: fs.stream_generation,
                lease_token: &fs.lease_token,
                expected_committed_cursor: Some("fs_c1"),
                expected_last_committed_seq: 1,
                participants: &[scope_of(&sub_a)],
                events: &poison_ev,
                cursor: CursorUpdate::Set("fs_c2"),
                gap: None,
            },
            at(2),
        )
        .unwrap();
    match out {
        SourceBatchCommitOutcome::LiveOnlyBackpressureOverflow { stream, limit } => {
            assert_eq!(limit, SourceBackpressure::EventPayloadBytes);
            assert_eq!(stream.committed_cursor.as_deref(), Some("fs_c2"));
            assert_eq!(stream.last_committed_seq, 1);
            assert_eq!(stream.pending_delivery_count, 1);
            let gap = stream.last_gap.expect("gap recorded");
            assert_eq!(gap.kind, SourceGapKind::HostBackpressureOverflow);
            assert_eq!(gap.reason, "max_payload_bytes exceeded");
            assert_eq!(gap.since_cursor.as_deref(), Some("fs_c1"));
            assert!(!gap.replayable);
        }
        other => panic!("expected live_only overflow, got {other:?}"),
    }
    assert!(store
        .get_source_dedup(fs_key, "fs:poison")
        .unwrap()
        .is_none());

    // 3. Multi-event batch mid-batch overflow: event 1 would fit (1+1<=2), event 2 overflows (2+1>2).
    // Entire batch rolls back atomically; neither event 1 nor event 2 is stored in dedup/staging;
    // prior seed event remains intact; cursor advances and gap is recorded.
    let mid_batch = [
        SourceBatchEvent {
            source_event_id: "fs:mid_1",
            event_type: "im.message.receive_v1",
            occurred_at: at(3),
            business_keys: BusinessKeys::default(),
            payload: IncomingPayload {
                content_type: "application/json",
                bytes: b"m1",
            },
            targets: &one_target,
        },
        SourceBatchEvent {
            source_event_id: "fs:mid_2",
            event_type: "im.message.receive_v1",
            occurred_at: at(4),
            business_keys: BusinessKeys::default(),
            payload: IncomingPayload {
                content_type: "application/json",
                bytes: b"m2",
            },
            targets: &one_target,
        },
    ];
    let mid_out = store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key: fs_key,
                stream_generation: fs.stream_generation,
                lease_token: &fs.lease_token,
                expected_committed_cursor: Some("fs_c2"),
                expected_last_committed_seq: 1,
                participants: &[scope_of(&sub_a)],
                events: &mid_batch,
                cursor: CursorUpdate::Set("fs_c3"),
                gap: None,
            },
            at(4),
        )
        .unwrap();
    assert!(matches!(
        mid_out,
        SourceBatchCommitOutcome::LiveOnlyBackpressureOverflow {
            ref stream,
            limit: SourceBackpressure::PendingDeliveries { current: 2, needed: 1, limit: 2 }
        } if stream.committed_cursor.as_deref() == Some("fs_c3")
            && stream.pending_delivery_count == 1
            && stream.last_committed_seq == 1
    ));
    assert!(store
        .get_source_dedup(fs_key, "fs:mid_1")
        .unwrap()
        .is_none());
    assert!(store
        .get_source_dedup(fs_key, "fs:mid_2")
        .unwrap()
        .is_none());
    assert!(store.get_source_dedup(fs_key, "fs:seed").unwrap().is_some());
    assert_eq!(store.count_staged_source_events(fs_key).unwrap(), 1);
}

#[test]
fn cursor_clear_structured_gaps_clear_gap_api_and_explicit_isolated_rebuild() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();

    // Unrelated replayable MCP subscription with remote_checkpoint + webhook + entries + ACK.
    let gh = active_mcp_binding(
        &mut store,
        "agent_gh",
        "sub_github",
        json!({"connector": "github-inbox", "event_name": "github.pr.activity"}),
    );
    let gh_receipts = store
        .ingest_poll_page(
            scope_of(&gh),
            &[IncomingEvent {
                external_event_id: Some("gh-evt-1"),
                business_keys: BusinessKeys::default(),
                source: "mcp_subscription",
                event_name: "github.pr.activity",
                subject: Some("PR #1"),
                group_key: Some("pr:1"),
                wake_class: WakeClass::Immediate,
                summary: "comment",
                provenance: &json!({}),
                occurred_at: at(1),
                payload: Some(IncomingPayload {
                    content_type: "application/json",
                    bytes: br#"{"pr":1}"#,
                }),
            }],
            Some("gh_cursor_1"),
            false,
            at(2),
        )
        .unwrap();
    let gh_entry = match &gh_receipts[0] {
        Receipt::Inserted(e) => e.clone(),
        other => panic!("unexpected receipt: {other:?}"),
    };
    let webhook = store
        .ensure_webhook_binding(
            "agent_gh",
            "ci-hook",
            WebhookOptions::default(),
            || "tok-0123456789abcdef0123456789abcdef".to_string(),
            at(2),
        )
        .unwrap();

    // Exclusive Telegram stream with structured gap + Clear cursor.
    let tg_key = "stream:v1:telegram-mcp:api.telegram.org:telegram_bot:7700112233:updates";
    let sub_tg = active_mcp_binding(&mut store, "agent_tg", "sub_tg", json!({}));
    let tg = store
        .acquire_source_stream_generation(&tg_stream_spec(tg_key), at(3))
        .unwrap();

    // Reject replayable=true gap and reject HostBackpressureOverflow on offset stream.
    let bad_replayable = SourceGap {
        kind: SourceGapKind::UpstreamRetentionExceeded,
        replayable: true,
        reason: "bad".into(),
        since_cursor: None,
        observed_at: at(4),
    };
    assert!(matches!(
        store.commit_source_batch(
            &SourceBatchCommit {
                stream_key: tg_key,
                stream_generation: tg.stream_generation,
                lease_token: &tg.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[],
                events: &[],
                cursor: CursorUpdate::Clear,
                gap: Some(&bad_replayable),
            },
            at(4),
        ),
        Err(InboxError::Invalid(_))
    ));
    let bad_offset_gap = SourceGap {
        kind: SourceGapKind::HostBackpressureOverflow,
        replayable: false,
        reason: "forbidden on offset".into(),
        since_cursor: None,
        observed_at: at(4),
    };
    assert!(matches!(
        store.commit_source_batch(
            &SourceBatchCommit {
                stream_key: tg_key,
                stream_generation: tg.stream_generation,
                lease_token: &tg.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[],
                events: &[],
                cursor: CursorUpdate::Clear,
                gap: Some(&bad_offset_gap),
            },
            at(4),
        ),
        Err(InboxError::Invalid(_))
    ));

    // Commit an event with cursor, then commit an upstream_retention_exceeded gap clearing cursor.
    let prov = json!({});
    let targets = [target(
        scope_of(&sub_tg),
        "telegram.bot.updates",
        WakeClass::Immediate,
        "msg",
        &prov,
    )];
    let ev = [SourceBatchEvent {
        source_event_id: "tg:100",
        event_type: "message",
        occurred_at: at(5),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: br#"{"updateId":100}"#,
        },
        targets: &targets,
    }];
    store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key: tg_key,
                stream_generation: tg.stream_generation,
                lease_token: &tg.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[scope_of(&sub_tg)],
                events: &ev,
                cursor: CursorUpdate::Set("tg_offset_100"),
                gap: None,
            },
            at(5),
        )
        .unwrap();

    let retention_gap = SourceGap {
        kind: SourceGapKind::UpstreamRetentionExceeded,
        replayable: false,
        reason: "checkpoint_older_than_24h_retention".into(),
        since_cursor: Some("tg_offset_100".into()),
        observed_at: at(90_000),
    };
    let cleared = store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key: tg_key,
                stream_generation: tg.stream_generation,
                lease_token: &tg.lease_token,
                expected_committed_cursor: Some("tg_offset_100"),
                expected_last_committed_seq: 1,
                participants: &[],
                events: &[],
                cursor: CursorUpdate::from_wire(None),
                gap: Some(&retention_gap),
            },
            at(90_000),
        )
        .unwrap();
    match cleared {
        SourceBatchCommitOutcome::Committed { stream, .. } => {
            assert_eq!(stream.committed_cursor, None);
            assert!(stream.gap_detected);
            assert_eq!(stream.last_gap.as_ref(), Some(&retention_gap));
        }
        other => panic!("unexpected outcome: {other:?}"),
    }

    // Explicit clear_source_stream_gap requires current generation & lease_token and
    // clears gap_detected while retaining last_gap diagnostic history.
    assert!(matches!(
        store.clear_source_stream_gap(tg_key, tg.stream_generation, "wrong-token", at(90_001)),
        Err(InboxError::StaleStreamLease)
    ));
    let acked_gap = store
        .clear_source_stream_gap(tg_key, tg.stream_generation, &tg.lease_token, at(90_001))
        .unwrap();
    assert!(!acked_gap.gap_detected);
    assert_eq!(acked_gap.last_gap.as_ref(), Some(&retention_gap));

    // Explicit isolated rebuild clears ONLY exclusive stream tables and leaves
    // GitHub subscription cursor, webhook token, and ordinary entries untouched.
    let rebuilt = store.reset_exclusive_source_stream(tg_key).unwrap();
    assert_eq!(
        rebuilt,
        SourceStreamRebuildResult {
            streams_deleted: 1,
            dedup_deleted: 1,
            events_deleted: 1,
            pending_deliveries_deleted: 1,
        }
    );
    assert!(store.get_source_stream(tg_key).unwrap().is_none());
    assert_eq!(store.count_staged_source_events(tg_key).unwrap(), 0);

    let gh_binding = store
        .get_binding("agent_gh", "sub_github")
        .unwrap()
        .unwrap();
    assert_eq!(gh_binding.remote_checkpoint.as_deref(), Some("gh_cursor_1"));
    assert!(store
        .resolve_active_webhook_by_token(&webhook.token)
        .unwrap()
        .is_some());
    assert_eq!(
        store
            .read_entry_detail("agent_gh", &gh_entry.entry_id)
            .unwrap()
            .metadata
            .external_event_id
            .as_deref(),
        Some("gh-evt-1")
    );
    assert_eq!(store.agent_status("agent_gh").unwrap().unread_count, 1);
    store
        .ack_ids("agent_gh", &[&gh_entry.entry_id], at(90_002))
        .unwrap();
    assert_eq!(store.agent_status("agent_gh").unwrap().unread_count, 0);
}

#[test]
fn tx2_respects_binding_filters_business_keys_wait_claims_and_binding_dedup_key() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let stream_key =
        "stream:v1:feishu-mcp:open.feishu.cn:feishu_app:cli_example_app_01:live_events";
    let fs = store
        .acquire_source_stream_generation(&fs_stream_spec(stream_key), at(0))
        .unwrap();

    let sub_a = active_mcp_binding(
        &mut store,
        "agent_a",
        "sub_filtered",
        json!({
            "filters": {
                "receive": { "exclude": { "group_key": ["chat:muted"] } },
                "wake": { "exclude": { "group_key": ["chat:quiet"] } }
            }
        }),
    );
    let sub_b = active_mcp_binding(&mut store, "agent_b", "sub_plain", json!({}));

    store
        .arm_wait_claim(
            ArmWait {
                binding: scope_of(&sub_b),
                wait_id: "wait-1",
                wait_generation: 1,
                work_item_id: Some("wi-1"),
                after_position: 0,
                subject: Some("deploy"),
            },
            at(1),
        )
        .unwrap();

    let prov = json!({"origin": "feishu"});
    let entity = "v1:feishu:open.feishu.cn:cli_example_app_01:message:om_10";
    let operation = "v1:feishu:open.feishu.cn:cli_example_app_01:message:om_10:created:1";
    let bkeys = BusinessKeys::from_plugin(Some(entity), Some(operation));

    let targets_1 = [
        SourcePendingTarget {
            binding: scope_of(&sub_a),
            source: "mcp_subscription",
            event_name: "feishu.chat.messages",
            subject: Some("deploy"),
            group_key: Some("chat:muted"),
            wake_class: WakeClass::Immediate,
            summary: "muted",
            provenance: &prov,
            projected_hints: Some(&json!({"terminal": false})),
        },
        SourcePendingTarget {
            binding: scope_of(&sub_b),
            source: "mcp_subscription",
            event_name: "feishu.chat.messages",
            subject: Some("deploy"),
            group_key: Some("chat:active"),
            wake_class: WakeClass::Immediate,
            summary: "active",
            provenance: &prov,
            projected_hints: None,
        },
    ];
    let targets_2 = [SourcePendingTarget {
        binding: scope_of(&sub_a),
        source: "mcp_subscription",
        event_name: "feishu.chat.messages",
        subject: Some("quiet-msg"),
        group_key: Some("chat:quiet"),
        wake_class: WakeClass::Immediate,
        summary: "quiet",
        provenance: &prov,
        projected_hints: None,
    }];
    let events = [
        SourceBatchEvent {
            source_event_id: "feishu:event:om_10",
            event_type: "im.message.receive_v1",
            occurred_at: at(5),
            business_keys: bkeys,
            payload: IncomingPayload {
                content_type: "application/json",
                bytes: br#"{"id":"om_10"}"#,
            },
            targets: &targets_1,
        },
        SourceBatchEvent {
            source_event_id: "feishu:event:om_11",
            event_type: "im.message.receive_v1",
            occurred_at: at(6),
            business_keys: BusinessKeys::default(),
            payload: IncomingPayload {
                content_type: "application/json",
                bytes: br#"{"id":"om_11"}"#,
            },
            targets: &targets_2,
        },
    ];
    store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key,
                stream_generation: fs.stream_generation,
                lease_token: &fs.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[scope_of(&sub_a), scope_of(&sub_b)],
                events: &events,
                cursor: CursorUpdate::Set("ep1_seq2"),
                gap: None,
            },
            at(7),
        )
        .unwrap();

    assert_eq!(
        store
            .deliver_pending_source_delivery(
                PendingDeliveryKey {
                    stream_key,
                    source_seq: 1,
                    binding: scope_of(&sub_a),
                },
                TargetAuthorizationCheck::Authorized,
                None,
                at(8),
            )
            .unwrap(),
        PendingDeliveryOutcome::Delivered {
            receipt: Receipt::Filtered,
            event_payload_freed: false,
        }
    );
    assert_eq!(store.agent_status("agent_a").unwrap().head_position, 0);

    let db = store
        .deliver_pending_source_delivery(
            PendingDeliveryKey {
                stream_key,
                source_seq: 1,
                binding: scope_of(&sub_b),
            },
            TargetAuthorizationCheck::Authorized,
            None,
            at(9),
        )
        .unwrap();
    let entry_b = match db {
        PendingDeliveryOutcome::Delivered {
            receipt: Receipt::Inserted(r),
            event_payload_freed: true,
        } => r,
        other => panic!("unexpected sub_b delivery: {other:?}"),
    };
    let by_entity = store
        .lookup_business_key("agent_b", BusinessKey::Entity(entity), Some(0), Some(10))
        .unwrap();
    assert_eq!(by_entity.entries.len(), 1);
    assert_eq!(by_entity.entries[0].entry, entry_b);
    let claims = store.take_matched_wait_claims("agent_b", Some(10)).unwrap();
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].matched, Some(entry_b.clone()));

    let da2 = store
        .deliver_pending_source_delivery(
            PendingDeliveryKey {
                stream_key,
                source_seq: 2,
                binding: scope_of(&sub_a),
            },
            TargetAuthorizationCheck::Authorized,
            None,
            at(10),
        )
        .unwrap();
    assert!(matches!(
        da2,
        PendingDeliveryOutcome::Delivered {
            receipt: Receipt::Inserted(EntryRef { position: 1, .. }),
            event_payload_freed: true,
        }
    ));
    let st_a = store.agent_status("agent_a").unwrap();
    assert_eq!(st_a.head_position, 1);
    assert_eq!(st_a.eligible_wake_position, 0);

    // Binding-level idempotency (binding_id, binding_generation, external_event_id)
    let stream_other = "stream:v1:feishu-mcp:open.feishu.cn:feishu_app:cli_other:live_events";
    let s_other = store
        .acquire_source_stream_generation(
            &SourceStreamSpec {
                stream_key: stream_other,
                exclusive_host_key: "host:v1:feishu-mcp:open.feishu.cn:feishu_app:cli_other",
                trusted_provider_id: "feishu-mcp",
                recovery_mode: SourceRecoveryMode::LiveOnly,
                intake_scope_digest: "sha256:other",
            },
            at(11),
        )
        .unwrap();
    let b_only = [target(
        scope_of(&sub_b),
        "feishu.chat.messages",
        WakeClass::Immediate,
        "dup",
        &prov,
    )];
    let same_payload_ev = [SourceBatchEvent {
        source_event_id: "feishu:event:om_10",
        event_type: "im.message.receive_v1",
        occurred_at: at(12),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: br#"{"id":"om_10"}"#,
        },
        targets: &b_only,
    }];
    store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key: stream_other,
                stream_generation: s_other.stream_generation,
                lease_token: &s_other.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[scope_of(&sub_b)],
                events: &same_payload_ev,
                cursor: CursorUpdate::Set("other_c0"),
                gap: None,
            },
            at(12),
        )
        .unwrap();
    let dup = store
        .deliver_pending_source_delivery(
            PendingDeliveryKey {
                stream_key: stream_other,
                source_seq: 1,
                binding: scope_of(&sub_b),
            },
            TargetAuthorizationCheck::Authorized,
            None,
            at(12),
        )
        .unwrap();
    assert_eq!(
        dup,
        PendingDeliveryOutcome::Delivered {
            receipt: Receipt::Duplicate(entry_b),
            event_payload_freed: true,
        }
    );
    assert_eq!(store.agent_status("agent_b").unwrap().head_position, 1);

    let stream_conflict = "stream:v1:feishu-mcp:open.feishu.cn:feishu_app:cli_conflict:live_events";
    let s_conflict = store
        .acquire_source_stream_generation(
            &SourceStreamSpec {
                stream_key: stream_conflict,
                exclusive_host_key: "host:v1:feishu-mcp:open.feishu.cn:feishu_app:cli_conflict",
                trusted_provider_id: "feishu-mcp",
                recovery_mode: SourceRecoveryMode::LiveOnly,
                intake_scope_digest: "sha256:conflict",
            },
            at(12),
        )
        .unwrap();
    let conflict_ev = [SourceBatchEvent {
        source_event_id: "feishu:event:om_10",
        event_type: "im.message.receive_v1",
        occurred_at: at(12),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: br#"{"id":"om_10","tampered":true}"#,
        },
        targets: &b_only,
    }];
    store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key: stream_conflict,
                stream_generation: s_conflict.stream_generation,
                lease_token: &s_conflict.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[scope_of(&sub_b)],
                events: &conflict_ev,
                cursor: CursorUpdate::Set("other_c1"),
                gap: None,
            },
            at(12),
        )
        .unwrap();
    let q = store
        .deliver_pending_source_delivery(
            PendingDeliveryKey {
                stream_key: stream_conflict,
                source_seq: 1,
                binding: scope_of(&sub_b),
            },
            TargetAuthorizationCheck::Authorized,
            None,
            at(13),
        )
        .unwrap();
    assert!(matches!(
        q,
        PendingDeliveryOutcome::ConflictQuarantined {
            event_payload_freed: true,
            ..
        }
    ));
    assert_eq!(
        store.count_staged_source_events(stream_conflict).unwrap(),
        0
    );

    let inv = store
        .invalidate_binding_pending_source_deliveries(scope_of(&sub_b), at(14))
        .unwrap();
    assert_eq!(inv, PendingInvalidationResult::default());
    let reset_all = store.reset_all_exclusive_source_streams().unwrap();
    assert_eq!(reset_all.streams_deleted, 3);
    assert!(store.list_source_streams().unwrap().is_empty());
}

#[test]
fn concurrent_connections_enforce_stream_exclusivity_and_atomic_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("concurrent.db");
    let stream_key = "stream:v1:telegram-mcp:api.telegram.org:telegram_bot:7700112233:updates";

    let mut setup = InboxStore::open(&path, InboxConfig::default()).unwrap();
    let sub_a = active_mcp_binding(&mut setup, "agent_a", "sub_tg_a", json!({}));
    let stream = setup
        .acquire_source_stream_generation(&tg_stream_spec(stream_key), at(0))
        .unwrap();
    drop(setup);

    // 1. Two concurrent connections on the SAME (generation, lease_token) both attempt
    // commit_source_batch with CursorUpdate::Unchanged -> exactly 1 commits, 1 fails with
    // StaleStreamSequence (no interleaved source_seq).
    let barrier = Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for worker in 0..2 {
        let path = path.clone();
        let barrier = Arc::clone(&barrier);
        let sub_a = sub_a.clone();
        let lease_token = stream.lease_token.clone();
        handles.push(thread::spawn(move || {
            let mut conn = InboxStore::open(&path, InboxConfig::default()).unwrap();
            let prov = json!({"worker": worker});
            let targets = [target(
                scope_of(&sub_a),
                "telegram.bot.updates",
                WakeClass::Immediate,
                "msg",
                &prov,
            )];
            let event_id = format!("tg:race:{worker}");
            let events = [SourceBatchEvent {
                source_event_id: &event_id,
                event_type: "message",
                occurred_at: at(10),
                business_keys: BusinessKeys::default(),
                payload: IncomingPayload {
                    content_type: "application/json",
                    bytes: br#"{"race":true}"#,
                },
                targets: &targets,
            }];
            barrier.wait();
            conn.commit_source_batch(
                &SourceBatchCommit {
                    stream_key,
                    stream_generation: 1,
                    lease_token: &lease_token,
                    expected_committed_cursor: None,
                    expected_last_committed_seq: 0,
                    participants: &[scope_of(&sub_a)],
                    events: &events,
                    cursor: CursorUpdate::Unchanged,
                    gap: None,
                },
                at(11),
            )
        }));
    }
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let ok_count = results.iter().filter(|r| r.is_ok()).count();
    let stale_seq_count = results
        .iter()
        .filter(|r| {
            matches!(
                r,
                Err(InboxError::StaleStreamSequence {
                    expected: 1,
                    supplied: 0
                })
            )
        })
        .count();
    assert_eq!((ok_count, stale_seq_count), (1, 1));

    // 2. Two concurrent connections attempt Tx #2 delivery for the exact same pending row ->
    // exactly 1 delivers and frees the payload, 1 gets PendingDeliveryNotFound.
    let barrier = Arc::new(Barrier::new(2));
    let mut deliver_handles = Vec::new();
    for _ in 0..2 {
        let path = path.clone();
        let barrier = Arc::clone(&barrier);
        let sub_a = sub_a.clone();
        deliver_handles.push(thread::spawn(move || {
            let mut conn = InboxStore::open(&path, InboxConfig::default()).unwrap();
            barrier.wait();
            conn.deliver_pending_source_delivery(
                PendingDeliveryKey {
                    stream_key,
                    source_seq: 1,
                    binding: scope_of(&sub_a),
                },
                TargetAuthorizationCheck::Authorized,
                None,
                at(12),
            )
        }));
    }
    let d_results: Vec<_> = deliver_handles
        .into_iter()
        .map(|h| h.join().unwrap())
        .collect();
    let delivered = d_results
        .iter()
        .filter(|r| {
            matches!(
                r,
                Ok(PendingDeliveryOutcome::Delivered {
                    receipt: Receipt::Inserted(_),
                    event_payload_freed: true
                })
            )
        })
        .count();
    let not_found = d_results
        .iter()
        .filter(|r| matches!(r, Err(InboxError::PendingDeliveryNotFound)))
        .count();
    assert_eq!((delivered, not_found), (1, 1));

    // 3. Concurrent commit_source_batch vs bump_or_revoke_binding_generation on separate connections:
    // regardless of SQLite serialization order, zero orphaned payloads remain and counters match.
    let barrier = Arc::new(Barrier::new(2));
    let p_commit = path.clone();
    let b_commit = Arc::clone(&barrier);
    let sub_commit = sub_a.clone();
    let token_commit = stream.lease_token.clone();
    let h_commit = thread::spawn(move || {
        let mut conn = InboxStore::open(&p_commit, InboxConfig::default()).unwrap();
        let prov = json!({});
        let targets = [target(
            scope_of(&sub_commit),
            "telegram.bot.updates",
            WakeClass::Immediate,
            "after-race",
            &prov,
        )];
        let events = [SourceBatchEvent {
            source_event_id: "tg:race:revoke",
            event_type: "message",
            occurred_at: at(13),
            business_keys: BusinessKeys::default(),
            payload: IncomingPayload {
                content_type: "application/json",
                bytes: br#"{"revoke":true}"#,
            },
            targets: &targets,
        }];
        b_commit.wait();
        conn.commit_source_batch(
            &SourceBatchCommit {
                stream_key,
                stream_generation: 1,
                lease_token: &token_commit,
                expected_committed_cursor: None,
                expected_last_committed_seq: 1,
                participants: &[scope_of(&sub_commit)],
                events: &events,
                cursor: CursorUpdate::Set("c_after_revoke_race"),
                gap: None,
            },
            at(13),
        )
    });
    let p_revoke = path.clone();
    let b_revoke = Arc::clone(&barrier);
    let sub_revoke = sub_a.clone();
    let h_revoke = thread::spawn(move || {
        let mut conn = InboxStore::open(&p_revoke, InboxConfig::default()).unwrap();
        b_revoke.wait();
        conn.bump_or_revoke_binding_generation(
            scope_of(&sub_revoke),
            BindingStatus::Revoked,
            at(13),
        )
    });
    let commit_res = h_commit.join().unwrap();
    let revoke_res = h_revoke.join().unwrap();
    assert!(revoke_res.is_ok());
    assert!(matches!(
        commit_res,
        Ok(SourceBatchCommitOutcome::Committed { .. })
            | Err(InboxError::StaleGeneration { .. } | InboxError::BindingInactive(_))
    ));

    let mut verify = InboxStore::open(&path, InboxConfig::default()).unwrap();
    assert_eq!(verify.agent_status("agent_a").unwrap().head_position, 1);
    assert_eq!(verify.count_staged_source_events(stream_key).unwrap(), 0);
    let final_stream = verify.get_source_stream(stream_key).unwrap().unwrap();
    assert_eq!(final_stream.pending_delivery_count, 0);
    assert_eq!(final_stream.pending_payload_bytes, 0);
}

#[test]
fn external_input_length_bounds_are_enforced() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let long_key = "k".repeat(600);
    assert!(matches!(
        store.ensure_source_stream(
            &SourceStreamSpec {
                stream_key: &long_key,
                exclusive_host_key: "host:v1:p:e:k:id",
                trusted_provider_id: "p",
                recovery_mode: SourceRecoveryMode::Offset,
                intake_scope_digest: "sha256:ok",
            },
            at(0),
        ),
        Err(InboxError::Invalid(_))
    ));

    let stream_key = "stream:v1:telegram-mcp:api.telegram.org:telegram_bot:7700112233:updates";
    let sub_a = active_mcp_binding(&mut store, "agent_a", "sub_a", json!({}));
    let stream = store
        .acquire_source_stream_generation(&tg_stream_spec(stream_key), at(1))
        .unwrap();

    // Oversized cursor rejected.
    let long_cursor = "c".repeat(5000);
    assert!(matches!(
        store.commit_source_batch(
            &SourceBatchCommit {
                stream_key,
                stream_generation: stream.stream_generation,
                lease_token: &stream.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[],
                events: &[],
                cursor: CursorUpdate::Set(&long_cursor),
                gap: None,
            },
            at(2),
        ),
        Err(InboxError::Invalid(_))
    ));

    // Oversized gap reason rejected.
    let long_gap = SourceGap {
        kind: SourceGapKind::UpstreamRetentionExceeded,
        replayable: false,
        reason: "r".repeat(600),
        since_cursor: None,
        observed_at: at(2),
    };
    assert!(matches!(
        store.commit_source_batch(
            &SourceBatchCommit {
                stream_key,
                stream_generation: stream.stream_generation,
                lease_token: &stream.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[],
                events: &[],
                cursor: CursorUpdate::Unchanged,
                gap: Some(&long_gap),
            },
            at(2),
        ),
        Err(InboxError::Invalid(_))
    ));

    // Oversized target summary rejected.
    let long_summary = "s".repeat(5000);
    let prov = json!({});
    let bad_targets = [target(
        scope_of(&sub_a),
        "telegram.bot.updates",
        WakeClass::Immediate,
        &long_summary,
        &prov,
    )];
    let bad_events = [SourceBatchEvent {
        source_event_id: "tg:len",
        event_type: "message",
        occurred_at: at(3),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: b"{}",
        },
        targets: &bad_targets,
    }];
    assert!(matches!(
        store.commit_source_batch(
            &SourceBatchCommit {
                stream_key,
                stream_generation: stream.stream_generation,
                lease_token: &stream.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[scope_of(&sub_a)],
                events: &bad_events,
                cursor: CursorUpdate::Set("c1"),
                gap: None,
            },
            at(3),
        ),
        Err(InboxError::Invalid(_))
    ));
}
