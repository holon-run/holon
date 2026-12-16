use crate::*;
use chrono::{DateTime, TimeDelta, Utc};
use rusqlite::params;
use serde_json::json;

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::<Utc>::from_timestamp(1_765_872_000 + seconds, 0).expect("valid timestamp")
}

fn active_mcp_binding(store: &mut InboxStore, owner: &str, id: &str) -> BindingScope<'static> {
    let ensured = store
        .ensure_mcp_subscription_binding(
            owner,
            id,
            McpSubscriptionOptions {
                notify_policy: NotifyPolicy::Coalesced,
                quiet_window_ms: 0,
                max_hold_ms: 0,
                config: json!({ "connector": "tg-work", "event_name": "telegram.bot.updates" }),
            },
            at(0),
        )
        .unwrap();
    let scope = BindingScope {
        owner_agent_id: Box::leak(owner.to_string().into_boxed_str()),
        binding_id: Box::leak(id.to_string().into_boxed_str()),
        generation: ensured.binding.generation,
    };
    store
        .set_binding_status(scope, BindingStatus::Active, at(1))
        .unwrap();
    scope
}

fn stream_spec(key: &'static str, mode: SourceRecoveryMode) -> SourceStreamSpec<'static> {
    SourceStreamSpec {
        stream_key: key,
        exclusive_host_key: "host:v1:telegram-mcp:api.telegram.org:telegram_bot:7700112233",
        trusted_provider_id: "telegram-mcp",
        recovery_mode: mode,
        intake_scope_digest: "sha256:test-scope",
    }
}

fn target_for<'a>(
    binding: BindingScope<'a>,
    provenance: &'a serde_json::Value,
) -> SourcePendingTarget<'a> {
    SourcePendingTarget {
        binding,
        source: "mcp_subscription",
        event_name: "telegram.bot.updates",
        subject: Some("Telegram message"),
        group_key: Some("chat:-1001001"),
        wake_class: WakeClass::Immediate,
        summary: "new message",
        provenance,
        projected_hints: None,
    }
}

#[test]
fn crash_before_and_after_source_commit_preserves_retry_and_dedup_invariants() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inbox.db");
    let stream_key = "stream:v1:telegram-mcp:api.telegram.org:telegram_bot:7700112233:updates";
    let prov_a = json!({"connector": "tg-work", "binding": "sub_a"});
    let prov_b = json!({"connector": "tg-work", "binding": "sub_b"});

    let mut store = InboxStore::open(&path, InboxConfig::default()).unwrap();
    let sub_a = active_mcp_binding(&mut store, "agent_a", "sub_a");
    let sub_b = active_mcp_binding(&mut store, "agent_b", "sub_b");
    let stream = store
        .acquire_source_stream_generation(
            &stream_spec(stream_key, SourceRecoveryMode::Offset),
            at(2),
        )
        .unwrap();
    assert_eq!(stream.stream_generation, 1);

    let targets = [target_for(sub_a, &prov_a), target_for(sub_b, &prov_b)];
    let events = [SourceBatchEvent {
        source_event_id: "telegram:7700112233:9001",
        event_type: "message",
        occurred_at: at(10),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: br#"{"update_id":9001}"#,
        },
        targets: &targets,
    }];
    let batch = SourceBatchCommit {
        stream_key,
        stream_generation: stream.stream_generation,
        lease_token: &stream.lease_token,
        expected_committed_cursor: None,
        expected_last_committed_seq: 0,
        participants: &[sub_a, sub_b],
        events: &events,
        cursor: CursorUpdate::Set("tg_v1_offset_9001"),
        gap: None,
    };

    // 1. Inject crash immediately before Tx #1 commits, then drop and reopen.
    let err = store
        .commit_source_batch_with_hook(&batch, at(11), || {
            Err(InboxError::Invalid("injected crash before Tx #1 commit"))
        })
        .unwrap_err();
    assert!(matches!(err, InboxError::Invalid(_)));
    drop(store);

    let mut store = InboxStore::open(&path, InboxConfig::default()).unwrap();
    let persisted = store.get_source_stream(stream_key).unwrap().unwrap();
    assert_eq!(persisted.committed_cursor, None);
    assert_eq!(persisted.last_committed_seq, 0);
    assert_eq!(persisted.source_dedup_count, 0);
    assert_eq!(persisted.pending_delivery_count, 0);
    assert_eq!(persisted.pending_payload_bytes, 0);
    assert!(store
        .get_source_dedup(stream_key, "telegram:7700112233:9001")
        .unwrap()
        .is_none());
    assert_eq!(store.count_staged_source_events(stream_key).unwrap(), 0);

    // 2. Retry Tx #1 cleanly, then simulate crash immediately after Tx #1 commits.
    let outcome = store.commit_source_batch(&batch, at(12)).unwrap();
    assert!(matches!(
        outcome,
        SourceBatchCommitOutcome::Committed { ref events, .. }
            if events == &[SourceEventCommitOutcome::Committed { source_seq: 1, staged_targets: 2 }]
    ));
    drop(store);

    // 3. Reopen after post-Tx #1 crash: cursor, dedup, payload, and pending targets survive.
    let mut store = InboxStore::open(&path, InboxConfig::default()).unwrap();
    let persisted = store.get_source_stream(stream_key).unwrap().unwrap();
    assert_eq!(
        persisted.committed_cursor.as_deref(),
        Some("tg_v1_offset_9001")
    );
    assert_eq!(persisted.pending_delivery_count, 2);
    assert_eq!(store.count_staged_source_events(stream_key).unwrap(), 1);

    // Redelivery of the already-committed event after reopen hits source dedup
    // and never duplicates or rebuilds targets.
    let redelivery = SourceBatchCommit {
        expected_committed_cursor: Some("tg_v1_offset_9001"),
        expected_last_committed_seq: 1,
        cursor: CursorUpdate::Unchanged,
        ..batch
    };
    let dup = store.commit_source_batch(&redelivery, at(13)).unwrap();
    assert!(matches!(
        dup,
        SourceBatchCommitOutcome::Committed { ref events, .. }
            if events == &[SourceEventCommitOutcome::Duplicate { source_seq: 1 }]
    ));
    assert_eq!(
        store
            .list_pending_source_deliveries_for_binding(sub_a, 10)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .list_pending_source_deliveries_for_binding(sub_b, 10)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn crash_before_and_after_target_commit_recovers_only_unsettled_target_in_order() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inbox.db");
    let stream_key = "stream:v1:telegram-mcp:api.telegram.org:telegram_bot:7700112233:updates";
    let prov_a = json!({"connector": "tg-work", "binding": "sub_a"});
    let prov_b = json!({"connector": "tg-work", "binding": "sub_b"});

    let mut store = InboxStore::open(&path, InboxConfig::default()).unwrap();
    let sub_a = active_mcp_binding(&mut store, "agent_a", "sub_a");
    let sub_b = active_mcp_binding(&mut store, "agent_b", "sub_b");
    let stream = store
        .acquire_source_stream_generation(
            &stream_spec(stream_key, SourceRecoveryMode::Offset),
            at(2),
        )
        .unwrap();

    let targets = [target_for(sub_a, &prov_a), target_for(sub_b, &prov_b)];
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
    ];
    store
        .commit_source_batch(
            &SourceBatchCommit {
                stream_key,
                stream_generation: stream.stream_generation,
                lease_token: &stream.lease_token,
                expected_committed_cursor: None,
                expected_last_committed_seq: 0,
                participants: &[sub_a, sub_b],
                events: &events,
                cursor: CursorUpdate::Set("tg_v1_offset_9002"),
                gap: None,
            },
            at(12),
        )
        .unwrap();

    // 1. Inject crash right before Tx #2 commits for A seq 1, then reopen.
    let key_a1 = PendingDeliveryKey {
        stream_key,
        source_seq: 1,
        binding: sub_a,
    };
    let err = store
        .deliver_pending_source_delivery_with_hook(
            key_a1,
            TargetAuthorizationCheck::Authorized,
            None,
            at(13),
            || Err(InboxError::Invalid("injected crash before Tx #2 commit")),
        )
        .unwrap_err();
    assert!(matches!(err, InboxError::Invalid(_)));
    drop(store);

    let mut store = InboxStore::open(&path, InboxConfig::default()).unwrap();
    assert_eq!(store.agent_status("agent_a").unwrap().head_position, 0);
    assert_eq!(
        store
            .list_pending_source_deliveries_for_binding(sub_a, 10)
            .unwrap()
            .len(),
        2
    );
    assert_eq!(store.count_staged_source_events(stream_key).unwrap(), 2);

    // 2. Deliver A seq 1 and seq 2 cleanly, then crash before draining B (and before wake discharge).
    let d1 = store
        .deliver_pending_source_delivery(key_a1, TargetAuthorizationCheck::Authorized, None, at(14))
        .unwrap();
    assert!(matches!(
        d1,
        PendingDeliveryOutcome::Delivered {
            receipt: Receipt::Inserted(EntryRef { position: 1, .. }),
            event_payload_freed: false
        }
    ));
    let key_a2 = PendingDeliveryKey {
        stream_key,
        source_seq: 2,
        binding: sub_a,
    };
    let d2 = store
        .deliver_pending_source_delivery(key_a2, TargetAuthorizationCheck::Authorized, None, at(15))
        .unwrap();
    assert!(matches!(
        d2,
        PendingDeliveryOutcome::Delivered {
            receipt: Receipt::Inserted(EntryRef { position: 2, .. }),
            event_payload_freed: false
        }
    ));
    drop(store);

    // 3. Reopen: A is fully delivered with undischarged wake; only B remains pending in order.
    let mut store = InboxStore::open(&path, InboxConfig::default()).unwrap();
    let status_a = store.agent_status("agent_a").unwrap();
    assert_eq!(status_a.head_position, 2);
    assert_eq!(status_a.eligible_wake_position, 2);
    assert_eq!(status_a.discharged_position, 0);
    assert!(store
        .list_pending_source_deliveries_for_binding(sub_a, 10)
        .unwrap()
        .is_empty());
    let b_pending = store
        .list_pending_source_deliveries_for_binding(sub_b, 10)
        .unwrap();
    assert_eq!(
        b_pending.iter().map(|p| p.source_seq).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert_eq!(store.count_staged_source_events(stream_key).unwrap(), 2);

    // 4. Drain B in order; each staged payload is freed as soon as B settles it.
    let db1 = store
        .deliver_pending_source_delivery(
            PendingDeliveryKey {
                stream_key,
                source_seq: 1,
                binding: sub_b,
            },
            TargetAuthorizationCheck::Authorized,
            None,
            at(16),
        )
        .unwrap();
    assert!(matches!(
        db1,
        PendingDeliveryOutcome::Delivered {
            receipt: Receipt::Inserted(EntryRef { position: 1, .. }),
            event_payload_freed: true
        }
    ));
    assert_eq!(store.count_staged_source_events(stream_key).unwrap(), 1);

    let db2 = store
        .deliver_pending_source_delivery(
            PendingDeliveryKey {
                stream_key,
                source_seq: 2,
                binding: sub_b,
            },
            TargetAuthorizationCheck::Authorized,
            None,
            at(17),
        )
        .unwrap();
    assert!(matches!(
        db2,
        PendingDeliveryOutcome::Delivered {
            receipt: Receipt::Inserted(EntryRef { position: 2, .. }),
            event_payload_freed: true
        }
    ));
    assert_eq!(store.count_staged_source_events(stream_key).unwrap(), 0);
    let final_stream = store.get_source_stream(stream_key).unwrap().unwrap();
    assert_eq!(final_stream.pending_delivery_count, 0);
    assert_eq!(final_stream.pending_payload_bytes, 0);
    assert_eq!(
        final_stream.committed_cursor.as_deref(),
        Some("tg_v1_offset_9002")
    );
}

#[test]
fn crash_before_live_only_backpressure_gap_commit_leaves_stream_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inbox.db");
    let stream_key = "stream:v1:feishu-mcp:open.feishu.cn:feishu_app:cli_app:live_events";
    let prov_a = json!({"connector": "fs-work"});
    let config = InboxConfig {
        max_pending_deliveries_per_stream: 1,
        ..InboxConfig::default()
    };

    let mut store = InboxStore::open(&path, config.clone()).unwrap();
    let sub_a = active_mcp_binding(&mut store, "agent_a", "sub_fs_a");
    let stream = store
        .acquire_source_stream_generation(
            &SourceStreamSpec {
                stream_key,
                exclusive_host_key: "host:v1:feishu-mcp:open.feishu.cn:feishu_app:cli_app",
                trusted_provider_id: "feishu-mcp",
                recovery_mode: SourceRecoveryMode::LiveOnly,
                intake_scope_digest: "sha256:fs-scope",
            },
            at(1),
        )
        .unwrap();

    // Fill staging to limit (1 pending delivery).
    let targets = [target_for(sub_a, &prov_a)];
    let ev1 = [SourceBatchEvent {
        source_event_id: "feishu:event:1",
        event_type: "im.message.receive_v1",
        occurred_at: at(2),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: b"{}",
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
                participants: &[sub_a],
                events: &ev1,
                cursor: CursorUpdate::Set("ep1_seq1"),
                gap: None,
            },
            at(3),
        )
        .unwrap();

    // Overflow batch with injected crash before Tx #1 commits.
    let ev2 = [SourceBatchEvent {
        source_event_id: "feishu:event:2",
        event_type: "im.message.receive_v1",
        occurred_at: at(4),
        business_keys: BusinessKeys::default(),
        payload: IncomingPayload {
            content_type: "application/json",
            bytes: b"{}",
        },
        targets: &targets,
    }];
    let overflow_batch = SourceBatchCommit {
        stream_key,
        stream_generation: stream.stream_generation,
        lease_token: &stream.lease_token,
        expected_committed_cursor: Some("ep1_seq1"),
        expected_last_committed_seq: 1,
        participants: &[sub_a],
        events: &ev2,
        cursor: CursorUpdate::Set("ep1_seq2"),
        gap: None,
    };
    let err = store
        .commit_source_batch_with_hook(&overflow_batch, at(5), || {
            Err(InboxError::Invalid(
                "injected crash before overflow gap commit",
            ))
        })
        .unwrap_err();
    assert!(matches!(err, InboxError::Invalid(_)));
    drop(store);

    let mut store = InboxStore::open(&path, config).unwrap();
    let stream = store.get_source_stream(stream_key).unwrap().unwrap();
    assert_eq!(stream.committed_cursor.as_deref(), Some("ep1_seq1"));
    assert!(!stream.gap_detected);
    assert!(stream.last_gap.is_none());
    assert_eq!(stream.pending_delivery_count, 1);

    // Retry commits the explicit host_backpressure_overflow gap atomically with cursor advance.
    let out = store.commit_source_batch(&overflow_batch, at(6)).unwrap();
    assert!(matches!(
        out,
        SourceBatchCommitOutcome::LiveOnlyBackpressureOverflow {
            ref stream,
            limit: SourceBackpressure::PendingDeliveries { current: 1, needed: 1, limit: 1 }
        } if stream.committed_cursor.as_deref() == Some("ep1_seq2")
            && stream.gap_detected
            && stream.last_gap.as_ref().is_some_and(|g| g.kind == SourceGapKind::HostBackpressureOverflow && !g.replayable)
    ));
    assert!(store
        .get_source_dedup(stream_key, "feishu:event:2")
        .unwrap()
        .is_none());
    assert_eq!(
        store
            .prune_source_dedup(at(6) + TimeDelta::days(30))
            .unwrap(),
        0
    );
}

#[test]
fn tx2_directly_handles_all_persisted_binding_invalidation_reasons() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let stream_key = "stream:v1:telegram-mcp:api.telegram.org:telegram_bot:7700112233:updates";
    let stream = store
        .acquire_source_stream_generation(
            &stream_spec(stream_key, SourceRecoveryMode::Offset),
            at(0),
        )
        .unwrap();
    let prov = json!({});

    // Helper to stage one pending row for a fresh active binding.
    let mut seq = 0_u64;
    let mut cursor: Option<String> = None;
    let mut stage_one = |store: &mut InboxStore, owner: &'static str, binding_id: &'static str| {
        let scope = active_mcp_binding(store, owner, binding_id);
        let targets = [target_for(scope, &prov)];
        let event_id = format!("tg:inv:{}", seq + 1);
        let next_cursor = format!("c:{}", seq + 1);
        let events = [SourceBatchEvent {
            source_event_id: &event_id,
            event_type: "message",
            occurred_at: at(10 + seq as i64),
            business_keys: BusinessKeys::default(),
            payload: IncomingPayload {
                content_type: "application/json",
                bytes: b"{}",
            },
            targets: &targets,
        }];
        store
            .commit_source_batch(
                &SourceBatchCommit {
                    stream_key,
                    stream_generation: stream.stream_generation,
                    lease_token: &stream.lease_token,
                    expected_committed_cursor: cursor.as_deref(),
                    expected_last_committed_seq: seq,
                    participants: &[scope],
                    events: &events,
                    cursor: CursorUpdate::Set(&next_cursor),
                    gap: None,
                },
                at(10 + seq as i64),
            )
            .unwrap();
        seq += 1;
        cursor = Some(next_cursor);
        (seq, scope)
    };

    // 1. BindingMissing (row removed directly out-of-band)
    let (seq1, b1) = stage_one(&mut store, "agent_1", "sub_missing");
    store
        .conn
        .execute(
            "DELETE FROM inbox_bindings WHERE binding_id = ?1",
            [b1.binding_id],
        )
        .unwrap();
    assert_eq!(
        store
            .deliver_pending_source_delivery(
                PendingDeliveryKey {
                    stream_key,
                    source_seq: seq1,
                    binding: b1,
                },
                TargetAuthorizationCheck::Authorized,
                None,
                at(100),
            )
            .unwrap(),
        PendingDeliveryOutcome::Invalidated {
            invalidated_count: 1,
            freed_events: 1,
            reason: PendingInvalidationReason::BindingMissing,
        }
    );

    // 2. BindingScopeMismatch (binding kind/owner drifted out-of-band)
    let (seq2, b2) = stage_one(&mut store, "agent_2", "sub_scope");
    store
        .conn
        .execute(
            "UPDATE inbox_bindings SET kind = 'webhook' WHERE binding_id = ?1",
            [b2.binding_id],
        )
        .unwrap();
    assert_eq!(
        store
            .deliver_pending_source_delivery(
                PendingDeliveryKey {
                    stream_key,
                    source_seq: seq2,
                    binding: b2,
                },
                TargetAuthorizationCheck::Authorized,
                None,
                at(101),
            )
            .unwrap(),
        PendingDeliveryOutcome::Invalidated {
            invalidated_count: 1,
            freed_events: 1,
            reason: PendingInvalidationReason::BindingScopeMismatch,
        }
    );

    // 3. BindingGenerationStale (generation incremented out-of-band)
    let (seq3, b3) = stage_one(&mut store, "agent_3", "sub_stale");
    store
        .conn
        .execute(
            "UPDATE inbox_bindings SET generation = generation + 1 WHERE binding_id = ?1",
            [b3.binding_id],
        )
        .unwrap();
    assert_eq!(
        store
            .deliver_pending_source_delivery(
                PendingDeliveryKey {
                    stream_key,
                    source_seq: seq3,
                    binding: b3,
                },
                TargetAuthorizationCheck::Authorized,
                None,
                at(102),
            )
            .unwrap(),
        PendingDeliveryOutcome::Invalidated {
            invalidated_count: 1,
            freed_events: 1,
            reason: PendingInvalidationReason::BindingGenerationStale,
        }
    );

    // 4. BindingRevoked (status flipped to revoked out-of-band)
    let (seq4, b4) = stage_one(&mut store, "agent_4", "sub_revoked");
    store
        .conn
        .execute(
            "UPDATE inbox_bindings SET status = 'revoked' WHERE binding_id = ?1",
            params![b4.binding_id],
        )
        .unwrap();
    assert_eq!(
        store
            .deliver_pending_source_delivery(
                PendingDeliveryKey {
                    stream_key,
                    source_seq: seq4,
                    binding: b4,
                },
                TargetAuthorizationCheck::Authorized,
                None,
                at(103),
            )
            .unwrap(),
        PendingDeliveryOutcome::Invalidated {
            invalidated_count: 1,
            freed_events: 1,
            reason: PendingInvalidationReason::BindingRevoked,
        }
    );
    assert_eq!(store.count_staged_source_events(stream_key).unwrap(), 0);
}
