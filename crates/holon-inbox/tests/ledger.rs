use chrono::{DateTime, TimeDelta, Utc};
use holon_inbox::{
    AgentStatus, ArmWait, Backpressure, BatchProgress, BindingKind, BindingScope, BindingSpec,
    BindingStatus, BusinessKey, BusinessKeys, ContextBoundary, ContextScope, ContextWindow,
    DueWake, EntryRef, InboxConfig, InboxError, InboxStore, IncomingEvent, IncomingPayload,
    NotifyPolicy, ReadQuery, Receipt, WaitKey, WaitStatus, WakeClass, MAX_CONTEXT_LIMIT,
    MCP_GROUP_KEY_MAX_CHARS,
};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::sync::OnceLock;

fn at(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_770_000_000, 0).unwrap() + TimeDelta::milliseconds(ms)
}

fn bind_filtered(store: &mut InboxStore, config: Value) -> BindingScope<'static> {
    let binding = store
        .upsert_binding(
            &BindingSpec {
                binding_id: "filtered".into(),
                owner_agent_id: "alice".into(),
                kind: BindingKind::McpSubscription,
                notify_policy: NotifyPolicy::Coalesced,
                quiet_window_ms: 100,
                max_hold_ms: 230,
                status: BindingStatus::Active,
                config,
            },
            at(0),
        )
        .unwrap();
    BindingScope {
        owner_agent_id: "alice",
        binding_id: "filtered",
        generation: binding.generation,
    }
}

#[test]
fn binding_filters_keep_explicit_reads_and_waits_separate_from_active_wakes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inbox.db");
    let mut store = InboxStore::open(&path, InboxConfig::default()).unwrap();
    let scope = bind_filtered(
        &mut store,
        json!({"filters": {
            "receive": {
                "include": {"group_key": ["keep", "alternate"], "event_name": ["notice", "chat"]},
                "exclude": {"group_key": ["alternate"], "event_name": ["notice"]}
            },
            "wake": {
                "include": {"group_key": ["keep"], "event_name": ["notice", "chat"]},
                "exclude": {"event_name": ["chat"]}
            }
        }}),
    );
    store
        .arm_wait_claim(wait(scope, "quiet-wait", 0, Some("quiet")), at(1))
        .unwrap();
    store
        .arm_wait_claim(wait(scope, "drop-wait", 0, Some("dropped")), at(1))
        .unwrap();

    let windowed = IncomingEvent {
        event_name: "notice",
        group_key: Some("keep"),
        wake_class: WakeClass::Windowed,
        ..event(Some("windowed"), Some(b"windowed"))
    };
    let silent = IncomingEvent {
        event_name: "chat",
        subject: Some("quiet"),
        group_key: Some("keep"),
        ..event(Some("silent"), Some(b"quiet"))
    };
    let excluded = IncomingEvent {
        group_key: Some("alternate"),
        subject: Some("dropped"),
        ..windowed
    };
    let missing = IncomingEvent {
        group_key: None,
        ..windowed
    };
    let different_case = IncomingEvent {
        event_name: "Notice",
        ..windowed
    };
    let mixed = [windowed, silent, excluded, missing, different_case];
    let receipts = store
        .ingest_poll_page(scope, &mixed, Some("mixed"), false, at(10))
        .unwrap();
    let [accepted, record_only, reject1, reject2, reject3]: [_; 5] = receipts.try_into().unwrap();
    let accepted = inserted(accepted);
    let record_only = inserted(record_only);
    for rejected in [reject1, reject2, reject3] {
        assert_eq!(rejected, Receipt::Filtered);
    }

    // Both rows are readable, but even an immediate event that is only
    // recorded cannot flush an already-open window or join its summary.
    let read = store
        .read_entries("alice", ReadQuery::default(), at(11))
        .unwrap();
    assert_eq!(read.entries.len(), 2);
    assert_eq!(read.entries[0].latest.wake_class, WakeClass::Windowed);
    assert_eq!(read.entries[1].latest.entry, record_only);
    assert_eq!(read.entries[1].latest.wake_class, WakeClass::Immediate);
    let claims = store.take_matched_wait_claims("alice", None).unwrap();
    assert_eq!(claims.len(), 1);
    assert_eq!(claims[0].matched.as_ref(), Some(&record_only));
    assert!(store.list_due_agent_wakes(at(109)).unwrap().is_empty());

    // After reopen the persisted decision still excludes silent events from
    // the count/group and the replay does not add a position or rearm a wake.
    drop(store);
    let mut store = InboxStore::open(&path, InboxConfig::default()).unwrap();
    let replay = store
        .ingest_poll_page(scope, &mixed, Some("replayed"), false, at(100))
        .unwrap();
    assert_eq!(
        replay,
        [
            Receipt::Duplicate(accepted.clone()),
            Receipt::Duplicate(record_only.clone()),
            Receipt::Filtered,
            Receipt::Filtered,
            Receipt::Filtered,
        ]
    );
    let due = store.list_due_agent_wakes(at(110)).unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].eligible_wake_position, accepted.position);
    let (unread, groups) = store
        .read_wake_preview("alice", due[0].through_position, 5)
        .unwrap();
    assert_eq!(unread, 1);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].count, 1);
    assert_eq!(groups[0].latest.entry, accepted);
    store
        .mark_wake_discharged("alice", due[0].through_position, at(110))
        .unwrap();
    assert_eq!(
        store
            .ack_ids("alice", &[&record_only.entry_id], at(111))
            .unwrap(),
        1
    );
    let late_silent = IncomingEvent {
        external_event_id: Some("only-recorded"),
        wake_class: WakeClass::Windowed,
        ..silent
    };
    inserted(store.ingest(scope, late_silent, at(120)).unwrap());
    drop(store);
    let mut store = InboxStore::open(&path, InboxConfig::default()).unwrap();
    assert!(store.list_due_agent_wakes(at(1_000)).unwrap().is_empty());

    let immediate = IncomingEvent {
        // The second allowed group matches the list; the exclude branch
        // does not match because it requires *both* of its fields.
        event_name: "chat",
        group_key: Some("alternate"),
        ..event(Some("alternate-chat"), Some(b"another group"))
    };
    let alternate = inserted(store.ingest(scope, immediate, at(1_001)).unwrap());
    assert!(store.list_due_agent_wakes(at(1_001)).unwrap().is_empty());
    let alert = inserted(
        store
            .ingest(
                scope,
                IncomingEvent {
                    external_event_id: Some("urgent"),
                    wake_class: WakeClass::Immediate,
                    ..windowed
                },
                at(1_002),
            )
            .unwrap(),
    );
    assert!(alert.position > alternate.position);
    assert_eq!(
        store.list_due_agent_wakes(at(1_002)).unwrap()[0].eligible_wake_position,
        alert.position
    );
}

#[test]
fn all_filtered_poll_advances_but_storage_failure_rolls_back_mixed_poll() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inbox.db");
    let mut store = InboxStore::open(&path, InboxConfig::default()).unwrap();
    let scope = bind_filtered(
        &mut store,
        json!({"filters": {"receive": {"include": {"event_name": ["delivery"]}}}}),
    );
    let dropped = IncomingEvent {
        event_name: "ignore",
        ..event(Some("ignored"), Some(b"ignored"))
    };
    assert_eq!(
        store
            .ingest_poll_page(scope, &[dropped], Some("all-filtered"), false, at(1))
            .unwrap(),
        [Receipt::Filtered]
    );
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_filtered_page_tail BEFORE INSERT ON inbox_entries
         WHEN NEW.external_event_id = 'cannot-store'
         BEGIN SELECT RAISE(ABORT, 'fixture storage failure'); END;",
    )
    .unwrap();
    let mixed = [
        dropped,
        event(Some("before-error"), Some(b"valid")),
        event(Some("cannot-store"), Some(b"not stored")),
        dropped,
    ];
    assert!(matches!(
        store.ingest_poll_page(scope, &mixed, Some("must-not-commit"), true, at(2)),
        Err(InboxError::Storage(_))
    ));
    let binding = store.get_binding("alice", "filtered").unwrap().unwrap();
    assert_eq!(binding.remote_checkpoint.as_deref(), Some("all-filtered"));
    assert!(!binding.gap_detected);
    for table in ["inbox_entries", "inbox_payloads", "inbox_dedup_tombstones"] {
        assert_eq!(table_count(&db, table), 0, "{table}");
    }
    assert!(store.list_due_agent_wakes(at(1_000)).unwrap().is_empty());
}

#[test]
fn business_key_lookup_keeps_each_delivery_and_ack_in_its_own_inbox() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let push = bind(&mut store, "alice", "repository");
    let poll = bind_with(
        &mut store,
        "alice",
        "pull-request",
        BindingKind::McpSubscription,
        NotifyPolicy::Coalesced,
    );
    let bob = bind(&mut store, "bob", "other-owner");
    let entity = "v1:github:github.com:42:review_comment:99";
    let operation = "v1:github:github.com:42:review_comment:99:created:1";
    let delivery = IncomingEvent {
        business_keys: BusinessKeys::from_plugin(Some(entity), Some(operation)),
        source: "mcp:webhook",
        group_key: Some("review_comment"),
        ..event(Some("push-id"), Some(b"accepted body"))
    };
    let first = inserted(store.ingest(push, delivery, at(1)).unwrap());
    assert_eq!(
        store.ingest(push, delivery, at(2)).unwrap(),
        Receipt::Duplicate(first.clone())
    );
    let copy = IncomingEvent {
        external_event_id: Some("poll-id"),
        source: "mcp:poll",
        ..delivery
    };
    let second = inserted(
        store
            .ingest_poll_page(poll, &[copy], Some("cursor"), false, at(3))
            .unwrap()
            .remove(0),
    );
    let next = store
        .bump_or_revoke_binding_generation(push, BindingStatus::Active, at(4))
        .unwrap();
    let third = inserted(
        store
            .ingest(
                BindingScope {
                    generation: next.generation,
                    ..push
                },
                delivery,
                at(5),
            )
            .unwrap(),
    );
    // Sharing a grouping hint neither grants a business identity nor causes
    // unrelated, keyless deliveries from different sources to collide.
    let invalid = IncomingEvent {
        business_keys: BusinessKeys::from_plugin(Some("v2:invalid"), Some(operation)),
        external_event_id: Some("invalid-keys"),
        ..delivery
    };
    let missing = IncomingEvent {
        business_keys: BusinessKeys::default(),
        external_event_id: Some("missing-keys"),
        ..copy
    };
    let invalid_ref = inserted(store.ingest(poll, invalid, at(6)).unwrap());
    let missing_ref = inserted(store.ingest(poll, missing, at(6)).unwrap());
    assert_ne!(invalid_ref, missing_ref);
    for (reference, source) in [(invalid_ref, "mcp:webhook"), (missing_ref, "mcp:poll")] {
        let detail = store
            .read_entry_detail("alice", &reference.entry_id)
            .unwrap();
        assert_eq!(detail.metadata.source, source);
        assert_eq!(detail.metadata.group_key.as_deref(), Some("review_comment"));
        assert!(detail.metadata.entity_key.is_none());
        assert!(detail.metadata.operation_key.is_none());
    }
    store.ingest(bob, delivery, at(6)).unwrap();
    store.ack_ids("alice", &[&first.entry_id], at(7)).unwrap();
    let before = store.agent_status("alice").unwrap();

    let key = BusinessKey::Operation(operation);
    let first_page = store
        .lookup_business_key("alice", key, None, Some(1))
        .unwrap();
    assert!(first_page.has_more);
    let row = &first_page.entries[0];
    assert_eq!(row.entry, first);
    assert_eq!(row.entity_key.as_deref(), Some(entity));
    assert_eq!(row.operation_key.as_deref(), Some(operation));
    assert_eq!(row.source, "mcp:webhook");
    assert_eq!(row.acked_at, Some(at(7)));
    let rest = store
        .lookup_business_key("alice", key, Some(first_page.next_after_position), Some(2))
        .unwrap();
    assert!(!rest.has_more);
    assert_eq!(rest.entries[0].entry, second);
    assert_eq!(rest.entries[0].source, "mcp:poll");
    assert_eq!(rest.entries[1].entry, third);
    assert_eq!(rest.entries[1].binding_generation, next.generation);
    assert!(rest.entries.iter().all(|row| row.acked_at.is_none()));
    assert_eq!(store.agent_status("alice").unwrap(), before);
    let other = store.lookup_business_key("bob", key, None, None).unwrap();
    assert_eq!(other.entries.len(), 1);
    assert_eq!(other.entries[0].binding_id, "other-owner");
}

#[test]
fn exact_business_keys_distinguish_edits_reruns_repositories_instances_and_chats() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let scope = bind(&mut store, "alice", "fixtures");
    let pr = "v1:github:github.com:42:pr:7";
    let comment = "v1:github:github.com:42:review_comment:99";
    let run = "v1:github:github.com:42:workflow_run:123";
    let telegram = "v1:telegram:telegram.org:bot-9%3Achat-100:message:21";
    let vectors = [
        (pr, Some("opened:1"), 2),
        (comment, Some("created:1"), 3),
        (comment, None, 1),
        (comment, Some("edited:change-1"), 1),
        (comment, Some("edited:change-2"), 1),
        (run, Some("completed:1"), 1),
        (run, Some("completed:2"), 1),
        ("v1:github:github.com:43:pr:7", Some("opened:1"), 1),
        (
            "v1:github:github.example%3A8443:42:pr:7",
            Some("opened:1"),
            1,
        ),
        (telegram, Some("created:1"), 1),
        (
            "v1:telegram:telegram.org:bot-9%3Achat-200:message:21",
            Some("created:1"),
            1,
        ),
    ];
    let mut position = 0;
    for (entity, suffix, copies) in vectors {
        let operation = suffix.map(|suffix| format!("{entity}:{suffix}"));
        for _ in 0..copies {
            position += 1;
            let id = position.to_string();
            let input = IncomingEvent {
                business_keys: BusinessKeys::from_plugin(Some(entity), operation.as_deref()),
                ..event(Some(&id), None)
            };
            inserted(store.ingest(scope, input, at(position)).unwrap());
        }
    }
    for (entity, suffix, copies) in vectors {
        if let Some(suffix) = suffix {
            let key = format!("{entity}:{suffix}");
            let page = store
                .lookup_business_key("alice", BusinessKey::Operation(&key), None, None)
                .unwrap();
            assert_eq!(page.entries.len(), copies, "{key}");
        }
    }
    let comments = store
        .lookup_business_key("alice", BusinessKey::Entity(comment), None, None)
        .unwrap();
    assert_eq!(comments.entries.len(), 6);
    assert_eq!(
        comments
            .entries
            .iter()
            .filter(|entry| entry.operation_key.is_none())
            .count(),
        1
    );
}

fn bind_with(
    store: &mut InboxStore,
    owner: &'static str,
    id: &'static str,
    kind: BindingKind,
    policy: NotifyPolicy,
) -> BindingScope<'static> {
    let binding = store
        .upsert_binding(
            &BindingSpec {
                binding_id: id.into(),
                owner_agent_id: owner.into(),
                kind,
                notify_policy: policy,
                quiet_window_ms: 100,
                max_hold_ms: 230,
                status: BindingStatus::Active,
                config: json!({}),
            },
            at(0),
        )
        .unwrap();
    BindingScope {
        owner_agent_id: owner,
        binding_id: id,
        generation: binding.generation,
    }
}

fn bind(store: &mut InboxStore, owner: &'static str, id: &'static str) -> BindingScope<'static> {
    bind_with(
        store,
        owner,
        id,
        BindingKind::ExternalTrigger,
        NotifyPolicy::Coalesced,
    )
}

fn event<'a>(id: Option<&'a str>, bytes: Option<&'a [u8]>) -> IncomingEvent<'a> {
    static PROVENANCE: OnceLock<Value> = OnceLock::new();
    IncomingEvent {
        external_event_id: id,
        business_keys: Default::default(),
        source: "fixture",
        event_name: "delivery",
        subject: Some("subject"),
        group_key: None,
        wake_class: WakeClass::Immediate,
        summary: "test delivery",
        provenance: PROVENANCE.get_or_init(|| json!({"test": true})),
        // Deliberately independent of the receive timestamps used in tests.
        occurred_at: at(0),
        payload: bytes.map(|bytes| IncomingPayload {
            content_type: "application/octet-stream",
            bytes,
        }),
    }
}

fn context_positions(window: &ContextWindow) -> Vec<u64> {
    window
        .entries
        .iter()
        .map(|row| row.entry.position)
        .collect()
}

#[test]
fn context_is_bounded_to_owner_source_incarnation_and_conversation() {
    use ContextBoundary::{More, NaturalEnd, Uncertain};

    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let main = bind(&mut store, "alice", "main");
    let another_binding = bind(&mut store, "alice", "other");
    let foreign = bind(&mut store, "bob", "private");
    for (index, (binding, source, key)) in [
        (main, "source", "thread"),            // alice: 1
        (main, "source", "other-thread"),      // 2
        (main, "different-source", "thread"),  // 3
        (another_binding, "source", "thread"), // 4
        (main, "source", "thread"),            // 5
        (main, "source", "thread"),            // 6 (anchor)
        (main, "source", "other-thread"),      // 7
        (main, "source", "thread"),            // 8
        (main, "source", "thread"),            // 9
        (foreign, "source", "thread"),         // bob: 1
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("context-{index}");
        let receipt = store
            .ingest(
                binding,
                IncomingEvent {
                    source,
                    group_key: Some(key),
                    ..event(Some(&id), None)
                },
                at(1),
            )
            .unwrap();
        assert!(matches!(receipt, Receipt::Inserted(_)));
    }
    // ACKed context is still visible until retention removes it.
    store.ack_through("alice", 5, at(2)).unwrap();
    let status = store.agent_status("alice").unwrap();
    let window = store.read_context("alice", 6, 1, 1).unwrap();
    assert_eq!(window.scope, ContextScope::SameConversation);
    assert_eq!(context_positions(&window), [5, 6, 8]);
    assert!(window.entries[0].acked_at.is_some());
    assert_eq!((window.before, window.after), (More, More));
    assert_eq!(store.read_context("alice", 6, 1, 1).unwrap(), window);
    let no_neighbors = store.read_context("alice", 6, 0, 0).unwrap();
    assert_eq!(context_positions(&no_neighbors), [6]);
    assert_eq!((no_neighbors.before, no_neighbors.after), (More, More));
    let all = store
        .read_context("alice", 6, MAX_CONTEXT_LIMIT, 2)
        .unwrap();
    assert_eq!(context_positions(&all), [1, 5, 6, 8, 9]);
    assert_eq!((all.before, all.after), (NaturalEnd, NaturalEnd));
    assert_eq!(store.agent_status("alice").unwrap(), status);

    for (before, after) in [(MAX_CONTEXT_LIMIT + 1, 0), (0, u64::MAX)] {
        assert!(matches!(
            store.read_context("alice", 6, before, after),
            Err(InboxError::Invalid(_))
        ));
    }
    for (owner, position) in [("bob", 6), ("alice", 0), ("alice", u64::MAX)] {
        assert!(matches!(
            store.read_context(owner, position, 1, 1),
            Err(InboxError::EntryNotFound)
        ));
    }

    let new = store
        .bump_or_revoke_binding_generation(main, BindingStatus::Active, at(3))
        .unwrap();
    store
        .ingest(
            BindingScope {
                generation: new.generation,
                ..main
            },
            IncomingEvent {
                source: "source",
                group_key: Some("thread"),
                ..event(Some("context-new-generation"), None)
            },
            at(4),
        )
        .unwrap();
    let old = store.read_context("alice", 6, 50, 50).unwrap();
    assert_eq!(context_positions(&old), [1, 5, 6, 8, 9]);
    assert_eq!((old.before, old.after), (Uncertain, Uncertain));
}

#[test]
fn context_reports_pruned_prefix_and_uncertain_history_without_mutation() {
    use ContextBoundary::{More, NaturalEnd, RetentionTruncated, Uncertain};

    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let scope = bind_with(
        &mut store,
        "alice",
        "mcp-fixture",
        BindingKind::McpSubscription,
        NotifyPolicy::Coalesced,
    );
    let possible_prefix = "界".repeat(MCP_GROUP_KEY_MAX_CHARS);
    let fixtures = [
        Some("other-thread"),
        Some("thread"),
        Some("thread"),
        None,
        Some(" "),
        Some(possible_prefix.as_str()),
        Some(possible_prefix.as_str()),
    ];
    let ids = (0..fixtures.len())
        .map(|index| format!("context-{index}"))
        .collect::<Vec<_>>();
    let events = fixtures
        .into_iter()
        .zip(&ids)
        .map(|(group_key, id)| IncomingEvent {
            source: "mcp:fixture",
            group_key,
            ..event(Some(id.as_str()), None)
        })
        .collect::<Vec<_>>();
    store
        .ingest_poll_page(scope, &events, Some("resume"), false, at(1))
        .unwrap();
    // The deleted entry is from a different thread; a floor is not proof of
    // lost conversation entries, only proof of missing inbox history.
    store.ack_through("alice", 1, at(2)).unwrap();
    store.prune_retained(at(3), TimeDelta::zero()).unwrap();
    let status = store.agent_status("alice").unwrap();
    let binding = store.get_binding("alice", "mcp-fixture").unwrap().unwrap();
    assert_eq!(binding.remote_checkpoint.as_deref(), Some("resume"));
    let full = store.read_context("alice", 3, 10, 10).unwrap();
    assert_eq!(context_positions(&full), [2, 3]);
    assert_eq!(full.retained_floor_position, 1);
    assert_eq!((full.before, full.after), (RetentionTruncated, NaturalEnd));
    let short = store.read_context("alice", 3, 0, 0).unwrap();
    assert_eq!(short.before, More);
    assert_eq!(short.retained_floor_position, 1);
    for position in 4..=7 {
        let alone = store.read_context("alice", position, 10, 10).unwrap();
        assert_eq!(context_positions(&alone), [position]);
        assert_eq!(alone.scope, ContextScope::AnchorOnlyNoReliableKey);
        assert_eq!((alone.before, alone.after), (Uncertain, Uncertain));
    }
    assert!(matches!(
        store.read_context("alice", 1, 10, 10),
        Err(InboxError::EntryNotFound)
    ));
    assert_eq!(store.read_context("alice", 3, 10, 10).unwrap(), full);
    assert_eq!(store.agent_status("alice").unwrap(), status);
    assert_eq!(
        store.get_binding("alice", "mcp-fixture").unwrap(),
        Some(binding)
    );

    store
        .ingest_poll_page(scope, &[], Some("after-gap"), true, at(4))
        .unwrap();
    assert_eq!(
        store.read_context("alice", 3, 10, 10).unwrap().after,
        Uncertain
    );
}

fn inserted(receipt: Receipt) -> EntryRef {
    match receipt {
        Receipt::Inserted(entry) => entry,
        other => panic!("expected an insertion, got {other:?}"),
    }
}

fn put(store: &mut InboxStore, scope: BindingScope<'_>, id: &str, ms: i64) -> EntryRef {
    inserted(
        store
            .ingest(scope, event(Some(id), Some(b"data")), at(ms))
            .unwrap(),
    )
}

#[test]
fn page_ack_tracks_consumed_rows_before_grouping_and_detail_is_idempotent() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let a = bind(&mut store, "owner", "a");
    let b = bind(&mut store, "owner", "b");
    let mut ids = Vec::new();
    for (i, (scope, key)) in [(a, "g"), (b, "g"), (a, "x"), (a, "g"), (a, "g"), (a, "g")]
        .into_iter()
        .enumerate()
    {
        let id = i.to_string();
        let mut incoming = event(Some(&id), Some(id.as_bytes()));
        incoming.group_key = Some(key);
        ids.push(inserted(store.ingest(scope, incoming, at(i as i64)).unwrap()).entry_id);
    }
    let query = ReadQuery {
        binding_id: Some("a"),
        group_key: Some("g"),
        group_by_key: true,
        limit: Some(2),
        include_payload: true,
        ack: true,
        ..Default::default()
    };
    let page = store.read_entries("owner", query, at(10)).unwrap();
    assert!(page.has_more);
    assert_eq!(page.next_after_position, 4);
    assert_eq!(page.acked_count, 2);
    assert_eq!(page.entries.len(), 1);
    let summary = &page.entries[0];
    assert_eq!(summary.count, 2);
    assert_eq!(summary.latest.acked_at, Some(at(10)));
    assert_eq!(
        summary
            .latest_payload
            .as_ref()
            .unwrap()
            .payload_text
            .as_deref(),
        Some("3")
    );
    for (i, id) in ids.iter().enumerate() {
        let detail = store.read_entry_detail("owner", id).unwrap();
        assert_eq!(detail.acked_count, 0);
        assert_eq!(detail.metadata.acked_at, matches!(i, 0 | 3).then(|| at(10)));
    }
    let status = store.agent_status("owner").unwrap();
    assert_eq!((status.unread_count, status.unread_bytes), (4, 4));
    let detail = store.read_and_ack_entry("owner", &ids[5], at(11)).unwrap();
    assert_eq!(detail.acked_count, 1);
    let again = store.read_and_ack_entry("owner", &ids[5], at(12)).unwrap();
    assert_eq!(again.acked_count, 0);
    assert_eq!(again.metadata.acked_at, Some(at(11)));
    assert_eq!(
        store.ack_ids("owner", &[&ids[0], &ids[5]], at(13)).unwrap(),
        0
    );
    assert_eq!(store.agent_status("owner").unwrap().unread_count, 3);
}

#[test]
fn inline_payload_caps_utf8_before_a_split_character_and_omits_binary_data() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let scope = bind(&mut store, "owner", "a");
    const LIMIT: usize = 16 * 1024;
    let full = format!("\"{}\"", "a".repeat(LIMIT - 2));
    let long = format!("{}é", "x".repeat(LIMIT - 1));
    let binary = [full.as_bytes(), &[255]].concat();
    for (i, bytes) in [full.as_bytes(), long.as_bytes(), &binary, &[255]]
        .into_iter()
        .enumerate()
    {
        let id = i.to_string();
        let mut incoming = event(Some(&id), Some(bytes));
        incoming.payload.as_mut().unwrap().content_type = "application/test+json; charset=utf-8";
        store.ingest(scope, incoming, at(i as i64)).unwrap();
    }
    let page = store
        .read_entries(
            "owner",
            ReadQuery {
                include_payload: true,
                ..Default::default()
            },
            at(6),
        )
        .unwrap();
    let payload =
        |i: usize| serde_json::to_value(page.entries[i].latest_payload.as_ref().unwrap()).unwrap();
    assert_eq!(payload(0)["payload_json"], "a".repeat(LIMIT - 2));
    assert_eq!(payload(0)["truncated"], false);
    assert_eq!(payload(1)["payload_text"], "x".repeat(LIMIT - 1));
    assert_eq!(payload(1)["truncated"], true);
    for i in [2, 3] {
        let meta = payload(i);
        assert_eq!(meta.as_object().unwrap().len(), 4);
        assert_eq!(meta["truncated"], true);
        assert_eq!(meta["payload_sha256"].as_str().unwrap().len(), 64);
        assert_eq!(meta["payload_size"], page.entries[i].latest.payload_size);
        assert!(meta["content_type"].is_string());
    }
    assert_eq!(store.agent_status("owner").unwrap().unread_count, 4);
}

#[test]
fn wake_preview_groups_unread_through_watermark_before_limiting() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let scope = bind(&mut store, "owner", "binding");
    let other = bind(&mut store, "other", "other-binding");
    put(&mut store, other, "other-owner-event", 1);
    put(&mut store, scope, "acked", 1);
    store.ack_through("owner", 1, at(2)).unwrap();

    for position in 2..=15 {
        let mut metadata = event(None, Some(b"not preview metadata"));
        metadata.source = if position == 12 { "github" } else { "telegram" };
        metadata.group_key = (position <= 12).then_some("shared-key");
        let summary = format!("summary {position}");
        metadata.summary = &summary;
        assert_eq!(
            inserted(store.ingest(scope, metadata, at(position)).unwrap()).position,
            position as u64
        );
    }

    let (unread, groups) = store.read_wake_preview("owner", 14, 4).unwrap();
    assert_eq!(unread, 13); // #15 belongs to the next batch.
    let ranges: Vec<_> = groups
        .iter()
        .map(|item| (item.first_position, item.last_position, item.count))
        .collect();
    assert_eq!(ranges, [(14, 14, 1), (13, 13, 1), (12, 12, 1), (2, 11, 10)]);
    assert_eq!(groups[2].latest.source, "github");
    assert_eq!(groups[3].latest.source, "telegram");
    assert_eq!(groups[3].latest.summary, "summary 11");
    assert_eq!(groups[3].latest.entry.position, 11);

    let (same_unread, limited) = store.read_wake_preview("owner", 14, 2).unwrap();
    assert_eq!(same_unread, unread);
    assert_eq!(limited, groups[..2]);
    assert_eq!(store.agent_status("owner").unwrap().unread_count, 14);
    let empty = store.read_wake_preview("missing", 14, 4).unwrap();
    assert_eq!(empty, (0, Vec::new()));
}

fn wait<'a>(
    binding: BindingScope<'a>,
    wait_id: &'a str,
    after_position: u64,
    subject: Option<&'a str>,
) -> ArmWait<'a> {
    ArmWait {
        binding,
        wait_id,
        wait_generation: 1,
        work_item_id: Some(wait_id),
        after_position,
        subject,
    }
}

fn key<'a>(scope: BindingScope<'a>, wait_id: &'a str) -> WaitKey<'a> {
    WaitKey {
        owner_agent_id: scope.owner_agent_id,
        wait_id,
        wait_generation: 1,
    }
}

#[test]
fn idempotency_is_scoped_by_binding_and_generation_with_per_owner_positions() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let a = bind(&mut store, "alice", "hook-a");
    let a2 = bind(&mut store, "alice", "hook-b");
    let b = bind(&mut store, "bob", "hook-c");
    let incoming = event(Some("same-upstream-id"), Some(b"payload"));

    let first = inserted(store.ingest(a, incoming, at(1)).unwrap());
    assert_eq!(first.position, 1);
    store
        .mark_wake_discharged("alice", first.position, at(2))
        .unwrap();
    let before_retry = store.agent_status("alice").unwrap();
    assert_eq!(
        store.ingest(a, incoming, at(3)).unwrap(),
        Receipt::Duplicate(first.clone()),
    );
    assert_eq!(store.agent_status("alice").unwrap(), before_retry);
    assert!(store.list_due_agent_wakes(at(3)).unwrap().is_empty());

    let other_binding = inserted(store.ingest(a2, incoming, at(4)).unwrap());
    let other_owner = inserted(store.ingest(b, incoming, at(5)).unwrap());
    assert_eq!(other_binding.position, 2);
    assert_eq!(other_owner.position, 1);
    assert_ne!(other_binding.entry_id, first.entry_id);
    assert_ne!(other_owner.entry_id, first.entry_id);
    store.ack_ids("alice", &[&first.entry_id], at(6)).unwrap();
    for (owner, entry) in [("alice", &other_binding), ("bob", &other_owner)] {
        assert!(store
            .read_entry_detail(owner, &entry.entry_id)
            .unwrap()
            .metadata
            .acked_at
            .is_none());
    }

    let next = store
        .bump_or_revoke_binding_generation(a, BindingStatus::Active, at(7))
        .unwrap();
    assert!(next.generation > a.generation);
    assert!(matches!(
        store.ingest(a, incoming, at(8)),
        Err(InboxError::StaleGeneration { expected, supplied })
            if expected == next.generation && supplied == a.generation
    ));
    let next_scope = BindingScope {
        generation: next.generation,
        ..a
    };
    let next_entry = inserted(store.ingest(next_scope, incoming, at(9)).unwrap());
    assert_eq!(next_entry.position, 3);
    assert_eq!(
        store.ingest(next_scope, incoming, at(10)).unwrap(),
        Receipt::Duplicate(next_entry),
    );
    let wrong_owner = BindingScope {
        owner_agent_id: "bob",
        ..a2
    };
    assert!(matches!(
        store.get_binding("bob", a2.binding_id),
        Err(InboxError::ScopeMismatch)
    ));
    assert!(store.ingest(wrong_owner, incoming, at(11)).is_err());
    assert!(store.read_entry_detail("bob", &first.entry_id).is_err());
    assert_eq!(store.agent_status("bob").unwrap().head_position, 1);
}

#[test]
fn payload_conflict_quarantines_the_id_and_the_tombstone_survives_entry_prune() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inbox.db");
    let mut store = InboxStore::open(&path, InboxConfig::default()).unwrap();
    let scope = bind(&mut store, "alice", "hook-a");
    let original = event(Some("replay-id"), Some(b"first"));
    let different = event(Some("replay-id"), Some(b"other"));
    let first = inserted(store.ingest(scope, original, at(1)).unwrap());

    assert!(matches!(
        store.ingest(scope, different, at(2)),
        Err(InboxError::ExternalIdConflict { first: existing }) if existing == first
    ));
    let unchanged = store.read_entry_detail("alice", &first.entry_id).unwrap();
    assert_eq!(unchanged.payload.unwrap().bytes.as_slice(), b"first");
    assert_eq!(store.agent_status("alice").unwrap().head_position, 1);
    assert!(store
        .get_binding("alice", "hook-a")
        .unwrap()
        .unwrap()
        .last_error
        .is_some());

    store.ack_through("alice", first.position, at(3)).unwrap();
    store
        .prune_retained(at(1_000), TimeDelta::milliseconds(100))
        .unwrap();
    assert!(matches!(
        store.read_entry_detail("alice", &first.entry_id),
        Err(InboxError::EntryNotFound)
    ));
    assert_eq!(
        store.ingest(scope, original, at(1_001)).unwrap(),
        Receipt::Duplicate(first.clone()),
    );
    assert!(matches!(
        store.ingest(scope, different, at(1_002)),
        Err(InboxError::ExternalIdConflict { first: existing }) if existing == first
    ));
    assert_eq!(store.agent_status("alice").unwrap().head_position, 1);

    let db = Connection::open(&path).unwrap();
    let quarantined: bool = db
        .query_row(
            "SELECT conflict_quarantined FROM inbox_dedup_tombstones
             WHERE binding_id = ?1 AND external_event_id = 'replay-id'",
            [scope.binding_id],
            |row| row.get(0),
        )
        .unwrap();
    assert!(quarantined);
}

#[test]
fn redundant_empty_ping_does_not_change_the_wake_gate_or_retry() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let scope = bind(&mut store, "alice", "hook-a");
    let ping = event(None, None);
    let windowed = IncomingEvent {
        wake_class: WakeClass::Windowed,
        ..ping
    };
    let first = inserted(store.ingest(scope, windowed, at(10)).unwrap());
    let held = store.agent_status("alice").unwrap();
    assert_eq!(held.wake_hold_until, Some(at(110)));
    assert_eq!(
        store.ingest(scope, ping, at(20)).unwrap(),
        Receipt::CoalescedPing(first.clone()),
    );
    assert_eq!(
        store.agent_status("alice").unwrap(),
        AgentStatus {
            oldest_unread_at: Some(at(20)),
            ..held
        },
    );
    assert!(store.list_due_agent_wakes(at(109)).unwrap().is_empty());
    assert_eq!(store.list_due_agent_wakes(at(110)).unwrap().len(), 1);

    store
        .record_wake_failure("alice", "test retry", at(200), at(110))
        .unwrap();
    let retrying = store.agent_status("alice").unwrap();
    assert_eq!(retrying.wake_attempts, 1);
    assert_eq!(retrying.next_wake_retry_at, Some(at(200)));
    assert_eq!(retrying.last_wake_error.as_deref(), Some("test retry"));
    assert_eq!(
        store
            .ingest(scope, event(None, Some(b"")), at(120))
            .unwrap(),
        Receipt::CoalescedPing(first.clone()),
    );
    assert_eq!(
        store.agent_status("alice").unwrap(),
        AgentStatus {
            oldest_unread_at: Some(at(120)),
            ..retrying
        },
    );
    assert!(store.list_due_agent_wakes(at(199)).unwrap().is_empty());
    assert_eq!(store.list_due_agent_wakes(at(200)).unwrap().len(), 1);

    store
        .mark_wake_discharged("alice", first.position, at(200))
        .unwrap();
    // A discharged bare Ping no longer coalesces: a fresh knock must advance
    // a new position so the external signal can wake the agent again.
    let second = inserted(store.ingest(scope, ping, at(210)).unwrap());
    assert_eq!(second.position, first.position + 1);
    assert_eq!(
        store.ingest(scope, ping, at(212)).unwrap(),
        Receipt::CoalescedPing(second.clone()),
    );
    assert_eq!(store.list_due_agent_wakes(at(220)).unwrap().len(), 1);
    let discharged = store.agent_status("alice").unwrap();
    assert_eq!(discharged.unread_count, 2);
    assert_eq!(discharged.wake_attempts, 0);
    assert_eq!(discharged.next_wake_retry_at, None);
    assert_eq!(discharged.last_wake_error, None);
    assert_eq!(
        store
            .read_entry_detail("alice", &second.entry_id)
            .unwrap()
            .metadata
            .received_at,
        at(212),
    );
    store
        .mark_wake_discharged("alice", second.position, at(225))
        .unwrap();
    store.ack_through("alice", first.position, at(230)).unwrap();
    let fresh = inserted(store.ingest(scope, ping, at(240)).unwrap());
    assert_eq!(fresh.position, second.position + 1);
    assert_eq!(store.list_due_agent_wakes(at(240)).unwrap().len(), 1);
}

#[test]
fn windowed_zero_max_hold_extends_to_each_quiet_deadline() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let owner = "alice";
    let binding_id = "uncapped-hook";
    let binding = store
        .upsert_binding(
            &BindingSpec {
                binding_id: binding_id.into(),
                owner_agent_id: owner.into(),
                kind: BindingKind::ExternalTrigger,
                notify_policy: NotifyPolicy::Coalesced,
                quiet_window_ms: 100,
                max_hold_ms: 0,
                status: BindingStatus::Active,
                config: json!({}),
            },
            at(0),
        )
        .unwrap();
    let scope = BindingScope {
        owner_agent_id: owner,
        binding_id,
        generation: binding.generation,
    };
    for (id, received, deadline) in [("first", 10, 110), ("second", 100, 200)] {
        let record = IncomingEvent {
            wake_class: WakeClass::Windowed,
            ..event(Some(id), Some(b"data"))
        };
        store.ingest(scope, record, at(received)).unwrap();
        let status = store.agent_status(owner).unwrap();
        assert_eq!(status.wake_window_started_at, Some(at(10)));
        assert_eq!(status.wake_hold_until, Some(at(deadline)));
        assert!(store
            .list_due_agent_wakes(at(deadline - 1))
            .unwrap()
            .is_empty());
    }
    let due = store.list_due_agent_wakes(at(200)).unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].eligible_wake_position, 2);
}

#[test]
fn quiet_and_record_only_do_not_wake_windowed_is_capped_and_immediate_flushes() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let quiet = bind_with(
        &mut store,
        "alice",
        "quiet-hook",
        BindingKind::ExternalTrigger,
        NotifyPolicy::Quiet,
    );
    let normal = bind(&mut store, "alice", "normal-hook");
    let fixture = event(Some("one"), Some(b"data"));
    let record_only = IncomingEvent {
        wake_class: WakeClass::RecordOnly,
        ..fixture
    };
    let windowed = IncomingEvent {
        wake_class: WakeClass::Windowed,
        ..fixture
    };
    let emit_window = |store: &mut InboxStore, id: &str, ms| {
        store
            .ingest(
                normal,
                IncomingEvent {
                    external_event_id: Some(id),
                    ..windowed
                },
                at(ms),
            )
            .unwrap();
    };

    store.ingest(quiet, fixture, at(1)).unwrap();
    store.ingest(normal, record_only, at(2)).unwrap();
    let silent = store.agent_status("alice").unwrap();
    assert_eq!(silent.head_position, 2);
    assert_eq!(silent.eligible_wake_position, 0);
    assert!(store.list_due_agent_wakes(at(2)).unwrap().is_empty());

    for (id, received, deadline) in [("w1", 10, 110), ("w2", 100, 200), ("w3", 190, 240)] {
        emit_window(&mut store, id, received);
        let held = store.agent_status("alice").unwrap();
        assert_eq!(held.wake_window_started_at, Some(at(10)));
        assert_eq!(held.wake_hold_until, Some(at(deadline)));
        assert!(store
            .list_due_agent_wakes(at(deadline - 1))
            .unwrap()
            .is_empty());
    }

    let last = inserted(
        store
            .ingest(
                normal,
                IncomingEvent {
                    external_event_id: Some("recorded-after-window"),
                    ..record_only
                },
                at(200),
            )
            .unwrap(),
    );
    let eligible = last.position - 1;
    let instance = store.list_due_agent_wakes(at(240)).unwrap()[0]
        .instance
        .clone();
    assert!(!instance.is_empty());
    // Neither field is proof of membership in an unfulfilled trigger set:
    // quiet and record-only rows remain readable, but cannot wake on their own.
    assert!(matches!(
        store.refresh_wake("alice", &instance, 0, 2, 10).unwrap(),
        holon_inbox::WakeRefresh::Stale
    ));
    assert!(matches!(
        store
            .refresh_wake("alice", &instance, eligible, last.position, 10)
            .unwrap(),
        holon_inbox::WakeRefresh::Stale
    ));
    assert_eq!(
        store.list_due_agent_wakes(at(240)).unwrap(),
        vec![DueWake {
            instance: instance.clone(),
            after_position: 0,
            owner_agent_id: "alice".into(),
            eligible_wake_position: eligible,
            through_position: last.position,
        }],
    );
    store
        .mark_wake_discharged("alice", last.position, at(240))
        .unwrap();
    assert!(store.list_due_agent_wakes(at(241)).unwrap().is_empty());

    emit_window(&mut store, "w4", 250);
    assert!(store.list_due_agent_wakes(at(251)).unwrap().is_empty());
    let immediate = put(&mut store, normal, "immediate", 252);
    let flushed = store.agent_status("alice").unwrap();
    assert_eq!(flushed.wake_window_started_at, None);
    assert_eq!(flushed.wake_hold_until, None);
    assert_eq!(
        store.list_due_agent_wakes(at(252)).unwrap(),
        vec![DueWake {
            instance,
            after_position: last.position,
            owner_agent_id: "alice".into(),
            eligible_wake_position: immediate.position,
            through_position: immediate.position,
        }],
    );
    store
        .mark_wake_discharged("alice", immediate.position, at(253))
        .unwrap();
    let done = store.agent_status("alice").unwrap();
    assert_eq!(done.discharged_position, immediate.position);
    assert_eq!(done.unread_count, immediate.position);
    assert!(store.list_due_agent_wakes(at(1_000)).unwrap().is_empty());
}

#[test]
fn wait_registered_after_delivery_can_claim_an_already_acked_event() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let scope = bind(&mut store, "alice", "hook-a");
    let other = bind(&mut store, "alice", "hook-b");
    let anchor = put(&mut store, scope, "anchor", 1);
    put(&mut store, other, "wrong-binding", 2);
    store
        .ingest(
            scope,
            IncomingEvent {
                subject: Some("not-requested"),
                ..event(Some("wrong-subject"), Some(b"data"))
            },
            at(3),
        )
        .unwrap();
    let matching = put(&mut store, scope, "match", 4);
    store
        .ack_ids("alice", &[&matching.entry_id], at(5))
        .unwrap();

    let spec = wait(scope, "work-1", anchor.position, Some("subject"));
    let claim = store.arm_wait_claim(spec, at(6)).unwrap();
    assert_eq!(claim.admission_status, WaitStatus::MatchedPending);
    assert_eq!(claim.matched.as_ref(), Some(&matching));
    assert_eq!(claim.work_item_id.as_deref(), Some("work-1"));
    assert_eq!(
        store.take_matched_wait_claims("alice", Some(1)).unwrap(),
        vec![claim.clone()],
    );
    assert!(store
        .take_matched_wait_claims("bob", None)
        .unwrap()
        .is_empty());
    assert!(store
        .mark_wait_admitted(
            WaitKey {
                wait_generation: 2,
                ..key(scope, spec.wait_id)
            },
            at(7),
        )
        .is_err());
    let admitted = store
        .mark_wait_admitted(key(scope, spec.wait_id), at(8))
        .unwrap();
    assert_eq!(admitted.admission_status, WaitStatus::Admitted);
    assert_eq!(admitted.matched, claim.matched);
    assert!(store
        .take_matched_wait_claims("alice", None)
        .unwrap()
        .is_empty());
    let second = store
        .arm_wait_claim(
            wait(scope, "work-2", anchor.position, Some("subject")),
            at(9),
        )
        .unwrap();
    assert_eq!(second.admission_status, WaitStatus::Armed);
    assert_eq!(second.matched, None);
}

#[test]
fn delivery_matches_earliest_armed_wait_once_without_acking() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let scope = bind(&mut store, "alice", "hook-a");
    let earlier = wait(scope, "z-earlier", 0, Some("subject"));
    let later = wait(scope, "a-later", 0, None);
    assert_eq!(
        store
            .arm_wait_claim(earlier, at(1))
            .unwrap()
            .admission_status,
        WaitStatus::Armed,
    );
    assert_eq!(
        store.arm_wait_claim(later, at(2)).unwrap().admission_status,
        WaitStatus::Armed,
    );
    let first = put(&mut store, scope, "first", 3);
    let pending = store.take_matched_wait_claims("alice", None).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].wait_id, earlier.wait_id);
    assert_eq!(pending[0].admission_status, WaitStatus::MatchedPending);
    assert_eq!(pending[0].matched.as_ref(), Some(&first));
    assert!(store
        .read_entry_detail("alice", &first.entry_id)
        .unwrap()
        .metadata
        .acked_at
        .is_none());
    assert_eq!(store.agent_status("alice").unwrap().unread_count, 1);

    store.ack_ids("alice", &[&first.entry_id], at(4)).unwrap();
    assert_eq!(
        store
            .ingest(scope, event(Some("first"), Some(b"data")), at(5))
            .unwrap(),
        Receipt::Duplicate(first),
    );
    assert_eq!(
        store.take_matched_wait_claims("alice", None).unwrap(),
        pending
    );
    let admitted = store
        .mark_wait_admitted(key(scope, earlier.wait_id), at(6))
        .unwrap();
    assert_eq!(admitted.admission_status, WaitStatus::Admitted);

    let second = put(&mut store, scope, "second", 7);
    let pending = store.take_matched_wait_claims("alice", None).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].wait_id, later.wait_id);
    assert_eq!(pending[0].matched.as_ref(), Some(&second));
    assert_eq!(
        store
            .cancel_wait_claim(key(scope, later.wait_id), at(8))
            .unwrap()
            .admission_status,
        WaitStatus::Cancelled,
    );
    assert!(store
        .take_matched_wait_claims("alice", None)
        .unwrap()
        .is_empty());
}

#[test]
fn each_backpressure_limit_rejects_the_new_entry_without_evicting_unread_data() {
    for (reason, config, existing, attempted) in [
        (
            Backpressure::PayloadBytes,
            InboxConfig {
                max_payload_bytes: 3,
                ..InboxConfig::default()
            },
            None,
            &b"four"[..],
        ),
        (
            Backpressure::UnreadCount,
            InboxConfig {
                max_unread_count: 1,
                ..InboxConfig::default()
            },
            Some(&b"ok"[..]),
            &b"x"[..],
        ),
        (
            Backpressure::UnreadBytes,
            InboxConfig {
                max_unread_bytes: 3,
                ..InboxConfig::default()
            },
            Some(&b"ok"[..]),
            &b"xx"[..],
        ),
    ] {
        let mut store = InboxStore::open_in_memory(config).unwrap();
        let scope = bind(&mut store, "alice", "hook-a");
        let prior = existing.map(|bytes| {
            inserted(
                store
                    .ingest(scope, event(Some("prior"), Some(bytes)), at(1))
                    .unwrap(),
            )
        });
        let before = store.agent_status("alice").unwrap();
        let rejected = store.ingest(scope, event(Some("rejected"), Some(attempted)), at(2));
        assert!(
            matches!(&rejected, Err(InboxError::Backpressure(limit)) if *limit == reason),
            "{reason:?}: got {rejected:?}",
        );
        let after = store.agent_status("alice").unwrap();
        assert_eq!(after.head_position, before.head_position);
        assert_eq!(after.eligible_wake_position, before.eligible_wake_position);
        assert_eq!(after.unread_count, before.unread_count);
        assert_eq!(after.unread_bytes, before.unread_bytes);
        assert_eq!(after.oldest_unread_at, before.oldest_unread_at);
        let health = store
            .get_binding("alice", scope.binding_id)
            .unwrap()
            .unwrap();
        assert_eq!(health.spec.status, BindingStatus::Degraded);
        assert!(health.last_error.is_some());
        if let (Some(prior), Some(bytes)) = (prior, existing) {
            let detail = store.read_entry_detail("alice", &prior.entry_id).unwrap();
            assert_eq!(detail.metadata.acked_at, None);
            assert_eq!(detail.payload.unwrap().bytes.as_slice(), bytes);
        }
    }
}

#[test]
fn retention_keeps_later_acks_until_the_unread_prefix_ages_out() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let scope = bind(&mut store, "alice", "hook-a");
    let first = put(&mut store, scope, "first", 1);
    let second = put(&mut store, scope, "second", 2);
    store.ack_ids("alice", &[&second.entry_id], at(3)).unwrap();

    let retention = TimeDelta::milliseconds(100);
    let assert_blocked = |store: &mut InboxStore, now| {
        let result = store.prune_retained(now, retention).unwrap();
        assert_eq!((result.entries_deleted, result.floors_advanced), (0, 0));
        assert_eq!(
            store.agent_status("alice").unwrap().retained_floor_position,
            0
        );
        assert_eq!(
            store
                .read_entry_detail("alice", &second.entry_id)
                .unwrap()
                .metadata
                .acked_at,
            Some(at(3)),
        );
    };
    assert_blocked(&mut store, at(1_000));
    store
        .ack_through("alice", first.position, at(1_100))
        .unwrap();
    assert_blocked(&mut store, at(1_199));

    let result = store.prune_retained(at(1_200), retention).unwrap();
    assert_eq!((result.entries_deleted, result.floors_advanced), (2, 1));
    let status = store.agent_status("alice").unwrap();
    assert_eq!(status.retained_floor_position, second.position);
    assert_eq!(status.retained_floor_position, status.head_position);
}

#[test]
fn retention_stops_at_active_claim_then_prunes_the_newly_eligible_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inbox.db");
    let mut store = InboxStore::open(&path, InboxConfig::default()).unwrap();
    let scope = bind(&mut store, "alice", "hook-a");
    let blocker = put(&mut store, scope, "unread", 1);
    let claim_wait = wait(scope, "protect", blocker.position, None);
    store.arm_wait_claim(claim_wait, at(2)).unwrap();
    let claimed = put(&mut store, scope, "claimed", 3);
    let later = put(&mut store, scope, "later", 4);
    let newest = put(&mut store, scope, "newest", 5);
    store
        .ack_ids("alice", &[&claimed.entry_id, &later.entry_id], at(6))
        .unwrap();

    let db = Connection::open(&path).unwrap();
    let payload_exists = |entry: &EntryRef| -> bool {
        db.query_row(
            "SELECT EXISTS(SELECT 1 FROM inbox_payloads WHERE entry_id = ?1)",
            [&entry.entry_id],
            |row| row.get(0),
        )
        .unwrap()
    };
    let retention = TimeDelta::milliseconds(100);
    let result = store.prune_retained(at(1_000), retention).unwrap();
    assert_eq!((result.entries_deleted, result.floors_advanced), (0, 0));
    let status = store.agent_status("alice").unwrap();
    assert_eq!(status.retained_floor_position, 0);
    assert_eq!(status.unread_count, 2);
    assert!(payload_exists(&later));
    assert!(payload_exists(&claimed));
    assert!(payload_exists(&blocker));
    assert_eq!(
        store
            .read_entry_detail("alice", &claimed.entry_id)
            .unwrap()
            .metadata
            .acked_at,
        Some(at(6)),
    );

    store
        .ack_through("alice", blocker.position, at(1_001))
        .unwrap();
    let result = store.prune_retained(at(1_200), retention).unwrap();
    assert_eq!((result.entries_deleted, result.floors_advanced), (1, 1));
    assert_eq!(
        store.agent_status("alice").unwrap().retained_floor_position,
        blocker.position,
    );
    assert!(!payload_exists(&blocker));
    assert!(payload_exists(&claimed));
    assert!(payload_exists(&later));

    store
        .mark_wait_admitted(key(scope, claim_wait.wait_id), at(1_201))
        .unwrap();
    let result = store.prune_retained(at(1_202), retention).unwrap();
    assert_eq!((result.entries_deleted, result.floors_advanced), (2, 1));
    assert_eq!(
        store.agent_status("alice").unwrap().retained_floor_position,
        later.position,
    );
    assert!(!payload_exists(&claimed));
    assert!(!payload_exists(&later));
    assert!(payload_exists(&newest));

    for after_position in [0, later.position - 1] {
        let below = ReadQuery {
            after_position: Some(after_position),
            ..ReadQuery::default()
        };
        assert!(matches!(
            store.read_entries("alice", below, at(1_203)),
            Err(InboxError::GapDetected { retained_floor_position })
                if retained_floor_position == later.position
        ));
        assert!(matches!(
            store.arm_wait_claim(wait(scope, "old-anchor", after_position, None), at(1_203)),
            Err(InboxError::GapDetected { retained_floor_position })
                if retained_floor_position == later.position
        ));
    }
    let omitted_page = store
        .read_entries("alice", ReadQuery::default(), at(1_203))
        .unwrap();
    assert_eq!(omitted_page.entries.len(), 1);
    assert_eq!(omitted_page.entries[0].latest.entry, newest);
    assert_eq!(omitted_page.next_after_position, newest.position);
    assert!(!omitted_page.has_more);

    let omitted_empty = store
        .read_entries(
            "alice",
            ReadQuery {
                binding_id: Some("missing-binding"),
                ..ReadQuery::default()
            },
            at(1_203),
        )
        .unwrap();
    assert!(omitted_empty.entries.is_empty());
    assert_eq!(omitted_empty.last_position, None);
    assert_eq!(omitted_empty.next_after_position, later.position);
    assert!(!omitted_empty.has_more);

    let page = store
        .read_entries(
            "alice",
            ReadQuery {
                after_position: Some(later.position),
                ..ReadQuery::default()
            },
            at(1_203),
        )
        .unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].latest.entry, newest);
    let floor_wait = store
        .arm_wait_claim(wait(scope, "floor-anchor", later.position, None), at(1_203))
        .unwrap();
    assert_eq!(floor_wait.matched, Some(newest));
}

#[test]
fn empty_poll_cannot_clear_or_activate_a_paused_revoked_or_stale_binding() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let scope = bind_with(
        &mut store,
        "alice",
        "subscription",
        BindingKind::McpSubscription,
        NotifyPolicy::Coalesced,
    );
    store
        .ingest_poll_page(scope, &[], Some("C1"), false, at(1))
        .unwrap();
    store
        .set_binding_status(scope, BindingStatus::Paused, at(2))
        .unwrap();
    assert!(matches!(
        store.ingest_poll_page(scope, &[], None, true, at(3)),
        Err(InboxError::BindingInactive(BindingStatus::Paused))
    ));
    let binding = store
        .get_binding("alice", scope.binding_id)
        .unwrap()
        .unwrap();
    assert_eq!(binding.spec.status, BindingStatus::Paused);
    assert_eq!(binding.remote_checkpoint.as_deref(), Some("C1"));
    assert!(!binding.gap_detected);

    let revoked = store
        .bump_or_revoke_binding_generation(scope, BindingStatus::Revoked, at(4))
        .unwrap();
    assert!(matches!(
        store.ingest_poll_page(scope, &[], None, true, at(5)),
        Err(InboxError::StaleGeneration { .. })
    ));
    let current_scope = BindingScope {
        generation: revoked.generation,
        ..scope
    };
    assert!(matches!(
        store.ingest_poll_page(current_scope, &[], None, true, at(6)),
        Err(InboxError::BindingInactive(BindingStatus::Revoked))
    ));
    let binding = store
        .get_binding("alice", scope.binding_id)
        .unwrap()
        .unwrap();
    assert_eq!(binding.spec.status, BindingStatus::Revoked);
    assert!(!binding.gap_detected);
}

#[test]
fn storage_error_mid_batch_rolls_back_entries_progress_wake_and_wait_match() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inbox.db");
    let mut store = InboxStore::open(&path, InboxConfig::default()).unwrap();
    let scope = bind_with(
        &mut store,
        "alice",
        "subscription",
        BindingKind::McpSubscription,
        NotifyPolicy::Coalesced,
    );
    let initial = store
        .ingest_batch(
            scope,
            &[event(Some("initial"), Some(b"data"))],
            BatchProgress {
                remote_checkpoint: Some("initial-cursor"),
                gap_detected: Some(false),
            },
            at(1),
        )
        .unwrap();
    let anchor = inserted(initial.into_iter().next().unwrap());
    store
        .mark_wake_discharged("alice", anchor.position, at(2))
        .unwrap();
    store
        .arm_wait_claim(wait(scope, "page-match", anchor.position, None), at(3))
        .unwrap();
    let before = store.agent_status("alice").unwrap();
    let db = Connection::open(&path).unwrap();
    // Fail on the second INSERT, after the first event can mutate the transaction.
    db.execute_batch(
        "CREATE TRIGGER reject_batch_tail BEFORE INSERT ON inbox_entries
         WHEN NEW.external_event_id = 'abort-this-entry'
         BEGIN SELECT RAISE(ABORT, 'test failure in second insert'); END;",
    )
    .unwrap();
    let first = event(Some("first-of-page"), Some(b"data"));
    let progress = BatchProgress {
        remote_checkpoint: Some("next-cursor"),
        gap_detected: Some(true),
    };
    assert!(matches!(
        store.ingest_batch(
            scope,
            &[first, event(Some("abort-this-entry"), Some(b"data"))],
            progress,
            at(4),
        ),
        Err(InboxError::Storage(_))
    ));
    let binding = store
        .get_binding("alice", scope.binding_id)
        .unwrap()
        .unwrap();
    assert_eq!(binding.remote_checkpoint.as_deref(), Some("initial-cursor"));
    assert!(!binding.gap_detected);
    assert_eq!(store.agent_status("alice").unwrap(), before);
    assert!(store.list_due_agent_wakes(at(4)).unwrap().is_empty());
    assert!(store
        .take_matched_wait_claims("alice", None)
        .unwrap()
        .is_empty());
    for table in ["inbox_entries", "inbox_payloads", "inbox_dedup_tombstones"] {
        assert_eq!(table_count(&db, table), 1, "{table}");
    }

    let page = store
        .ingest_batch(
            scope,
            &[first, event(Some("valid-tail"), Some(b"data"))],
            progress,
            at(5),
        )
        .unwrap();
    let [first_receipt, second_receipt]: [Receipt; 2] = page.try_into().unwrap();
    let first_entry = inserted(first_receipt);
    let second_entry = inserted(second_receipt);
    assert_eq!(first_entry.position, anchor.position + 1);
    assert_eq!(second_entry.position, first_entry.position + 1);
    let binding = store
        .get_binding("alice", scope.binding_id)
        .unwrap()
        .unwrap();
    assert_eq!(binding.remote_checkpoint.as_deref(), Some("next-cursor"));
    assert!(binding.gap_detected);
    let pending = store.take_matched_wait_claims("alice", None).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].matched.as_ref(), Some(&first_entry));
}

fn table_count(db: &Connection, table: &str) -> u64 {
    db.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
        row.get(0)
    })
    .unwrap()
}

#[test]
fn disk_ledger_reopens_in_wal_and_purge_removes_only_the_target_from_all_six_tables() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inbox.db");
    let config = InboxConfig::default();
    let mut store = InboxStore::open(&path, config.clone()).unwrap();
    let a = bind(&mut store, "alice", "hook-a");
    let b = bind(&mut store, "bob", "hook-b");
    let a_entry = put(&mut store, a, "same-id", 1);
    let b_entry = put(&mut store, b, "same-id", 1);
    store
        .arm_wait_claim(wait(a, "a-wait", 0, None), at(2))
        .unwrap();
    store
        .arm_wait_claim(wait(b, "b-wait", 0, None), at(2))
        .unwrap();
    drop(store);

    let mut store = InboxStore::open(&path, config).unwrap();
    let db = Connection::open(&path).unwrap();
    let journal_mode: String = db
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(journal_mode, "wal");
    assert_eq!(
        store
            .ingest(a, event(Some("same-id"), Some(b"data")), at(3))
            .unwrap(),
        Receipt::Duplicate(a_entry.clone()),
    );
    let pending = store.take_matched_wait_claims("alice", None).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].matched.as_ref(), Some(&a_entry));
    let tables = [
        "inbox_agent_state",
        "inbox_bindings",
        "inbox_entries",
        "inbox_payloads",
        "inbox_dedup_tombstones",
        "inbox_wait_claims",
    ];
    for table in tables {
        assert_eq!(table_count(&db, table), 2, "{table}");
    }

    store.purge_agent("alice").unwrap();
    for table in tables {
        assert_eq!(table_count(&db, table), 1, "{table}");
    }
    let old_payload: bool = db
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM inbox_payloads WHERE entry_id = ?1)",
            [&a_entry.entry_id],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!old_payload);
    assert!(store.get_binding("alice", a.binding_id).unwrap().is_none());
    assert!(store
        .take_matched_wait_claims("alice", None)
        .unwrap()
        .is_empty());
    assert_eq!(store.agent_status("alice").unwrap(), AgentStatus::default());
    assert_eq!(store.agent_status("bob").unwrap().head_position, 1);
    assert!(store.get_binding("bob", b.binding_id).unwrap().is_some());
    let pending = store.take_matched_wait_claims("bob", None).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].matched.as_ref(), Some(&b_entry));
    assert_eq!(
        store
            .read_entry_detail("bob", &b_entry.entry_id)
            .unwrap()
            .payload
            .unwrap()
            .bytes
            .as_slice(),
        b"data",
    );
    assert_eq!(
        store
            .ingest(b, event(Some("same-id"), Some(b"data")), at(4))
            .unwrap(),
        Receipt::Duplicate(b_entry),
    );
}
