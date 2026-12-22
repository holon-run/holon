use std::{path::Path, sync::Arc, time::Duration};

use chrono::{DateTime, TimeDelta, Utc};
use holon_inbox::{
    ArmWait, BindingKind, BindingScope, BindingSpec, BindingStatus, EntryRef, InboxConfig,
    InboxError, InboxStore, IncomingEvent, IncomingPayload, NotifyPolicy, ReadQuery, Receipt,
    WakeClass,
};
use rusqlite::Connection;
use serde_json::{json, Value};
use tokio::{sync::mpsc, time};

use crate::{config::AppConfig, host::RuntimeHost, provider::StubProvider};

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_770_000_000 + seconds, 0).unwrap()
}

fn config(home: &Path, runtime: Value) -> anyhow::Result<AppConfig> {
    std::fs::write(
        home.join("config.json"),
        json!({"model":{"default":"openai/gpt-5.4"},"runtime":runtime}).to_string(),
    )?;
    let mut config = AppConfig::load_with_home(Some(home.to_path_buf()))?;
    config.user_home_dir = Some(home.to_path_buf());
    Ok(config)
}

fn host(config: AppConfig) -> RuntimeHost {
    RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("unused"))).unwrap()
}

fn bind(store: &mut InboxStore, owner: &'static str) -> BindingScope<'static> {
    let binding_id = match owner {
        "alice" => "alice-fixture",
        "bob" => "bob-fixture",
        _ => panic!("unexpected fixture owner"),
    };
    let binding = store
        .upsert_binding(
            &BindingSpec {
                binding_id: binding_id.into(),
                owner_agent_id: owner.into(),
                kind: BindingKind::ExternalTrigger,
                notify_policy: NotifyPolicy::Coalesced,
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
        binding_id,
        generation: binding.generation,
    }
}

fn ingest(
    store: &mut InboxStore,
    scope: BindingScope<'_>,
    id: &str,
    bytes: &[u8],
    now: DateTime<Utc>,
) -> holon_inbox::Result<Receipt> {
    store.ingest(
        scope,
        IncomingEvent {
            external_event_id: Some(id),
            business_keys: Default::default(),
            source: "fixture",
            event_name: "delivery",
            subject: None,
            group_key: None,
            wake_class: WakeClass::Immediate,
            summary: "synthetic inbox retention fixture",
            provenance: &json!({}),
            occurred_at: at(0),
            payload: Some(IncomingPayload {
                content_type: "application/octet-stream",
                bytes,
            }),
        },
        now,
    )
}

fn put(store: &mut InboxStore, scope: BindingScope<'_>, id: &str) -> EntryRef {
    match ingest(store, scope, id, b"fixture", at(0)).unwrap() {
        Receipt::Inserted(entry) => entry,
        receipt => panic!("unexpected receipt: {receipt:?}"),
    }
}

async fn status(host: &RuntimeHost, owner: &'static str) -> (u64, u64) {
    let status = host
        .with_inbox(move |store| store.agent_status(owner))
        .await
        .unwrap();
    (status.retained_floor_position, status.unread_count)
}

async fn mount(host: &RuntimeHost, wall: DateTime<Utc>) -> mpsc::UnboundedReceiver<time::Instant> {
    let (ticks, receiver) = mpsc::unbounded_channel();
    let start = time::Instant::now();
    host.mount_inbox_with_clock(InboxConfig::default(), move || {
        let now = time::Instant::now();
        let _ = ticks.send(now);
        wall + TimeDelta::seconds((now - start).as_secs().try_into().unwrap())
    })
    .await
    .unwrap();
    receiver
}

async fn tick(ticks: &mut mpsc::UnboundedReceiver<time::Instant>, interval: u64) -> time::Instant {
    time::timeout(Duration::from_secs(interval + 1), ticks.recv())
        .await
        .expect("mounted inbox did not run its next cycle")
        .expect("mounted inbox pruner exited")
}

fn ledger_counts(path: &Path) -> (i64, i64, i64) {
    let db = Connection::open(path).unwrap();
    db.query_row(
        "SELECT (SELECT count(*) FROM inbox_entries),
                (SELECT count(*) FROM inbox_payloads),
                (SELECT count(*) FROM inbox_dedup_tombstones)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .unwrap()
}

#[test]
fn inbox_retention_config_rejects_bad_startup_values() {
    let home = tempfile::tempdir().unwrap();
    for (key, value, semantic) in [
        ("inbox_acked_retention_secs", json!(0), true),
        ("inbox_acked_retention_secs", json!(-1), false),
        ("inbox_acked_retention_secs", json!(1.5), false),
        ("inbox_acked_retention_secs", json!(u64::MAX), true),
        (
            "inbox_acked_retention_secs",
            json!(100_000_000_000u64),
            true,
        ),
        ("inbox_prune_interval_secs", json!(-1), false),
        ("inbox_prune_interval_secs", json!("1"), false),
        ("inbox_prune_interval_secs", Value::Null, false),
        ("inbox_prune_interval_secs", json!(u64::MAX), true),
    ] {
        let Err(error) = config(home.path(), json!({(key):value})) else {
            panic!("accepted invalid runtime key {key}");
        };
        let expected = if semantic { key } else { "failed to parse" };
        assert!(format!("{error:#}").contains(expected), "{error:#}");
    }
    assert!(config(
        home.path(),
        json!({"inbox_acked_retention_secs":1,"inbox_prune_interval_secs":0}),
    )
    .is_ok());
}

#[tokio::test(start_paused = true)]
async fn inbox_pruner_upgrades_old_ledger_only_after_full_interval_and_resumes_after_restart() {
    let home = tempfile::tempdir().unwrap();
    let disabled = config(home.path(), json!({"inbox_prune_interval_secs":0})).unwrap();
    let path = disabled.runtime_db_path().with_file_name("inbox.db");
    // Build the on-disk fixture using the existing inbox schema, before mounting.
    {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut old = InboxStore::open(&path, InboxConfig::default()).unwrap();
        let alice = bind(&mut old, "alice");
        put(&mut old, alice, "old");
        old.ack_through("alice", 1, at(1)).unwrap();
    }
    let off = host(disabled);
    let mut disabled_ticks = mount(&off, at(604_801)).await;
    time::advance(Duration::from_secs(86_400)).await;
    assert_eq!(status(&off, "alice").await, (0, 0));
    assert!(disabled_ticks.try_recv().is_err());
    assert_eq!(ledger_counts(&path), (1, 1, 1));
    off.shutdown().await.unwrap();
    drop(off);

    let on = host(config(home.path(), json!({})).unwrap());
    let start = time::Instant::now();
    let mut ticks = mount(&on, at(604_801)).await;
    assert_eq!(status(&on, "alice").await, (0, 0));
    time::advance(Duration::from_secs(3599)).await;
    assert_eq!(status(&on, "alice").await, (0, 0));
    assert!(ticks.try_recv().is_err());
    assert_eq!(ledger_counts(&path), (1, 1, 1));
    time::advance(Duration::from_secs(1)).await;
    assert_eq!((tick(&mut ticks, 1).await - start).as_secs(), 3600);
    assert_eq!(status(&on, "alice").await, (1, 0));
    assert_eq!(ledger_counts(&path), (0, 0, 0));
    on.shutdown().await.unwrap();
    time::advance(Duration::from_secs(86_400)).await;
    assert!(ticks.recv().await.is_none());
}

#[tokio::test(start_paused = true)]
async fn inbox_pruner_keeps_protected_suffix_and_owner_cursors() {
    let home = tempfile::tempdir().unwrap();
    let config = config(
        home.path(),
        json!({"inbox_acked_retention_secs":10,"inbox_prune_interval_secs":2}),
    )
    .unwrap();
    let path = config.runtime_db_path().with_file_name("inbox.db");
    let host = host(config);
    let mut ticks = mount(&host, at(20)).await;
    tick(&mut ticks, 2).await;
    assert_eq!(status(&host, "alice").await, (0, 0));
    assert_eq!(ledger_counts(&path), (0, 0, 0));

    host.with_inbox(|store| {
        let alice = bind(store, "alice");
        let bob = bind(store, "bob");
        let first = put(store, alice, "exact-cutoff");
        put(store, alice, "unread");
        let young = put(store, alice, "young");
        store.arm_wait_claim(
            ArmWait {
                binding: alice,
                wait_id: "active",
                wait_generation: 1,
                work_item_id: Some("fixture"),
                after_position: young.position,
                subject: None,
            },
            at(1),
        )?;
        let claimed = put(store, alice, "claimed");
        let suffix = put(store, alice, "suffix");
        put(store, bob, "bob-old");
        store.ack_ids("alice", &[&first.entry_id], at(14))?;
        store.ack_ids("alice", &[&young.entry_id], at(18))?;
        store.ack_ids("alice", &[&claimed.entry_id, &suffix.entry_id], at(1))?;
        store.ack_through("bob", 1, at(1))?;
        Ok(())
    })
    .await
    .unwrap();
    tick(&mut ticks, 2).await;
    assert_eq!(status(&host, "alice").await, (1, 1));
    assert_eq!(status(&host, "bob").await, (1, 0));
    assert_eq!(ledger_counts(&path), (4, 4, 6));
    host.with_inbox(|store| {
        assert!(matches!(
            store.read_entries(
                "alice",
                ReadQuery {
                    after_position: Some(0),
                    ..Default::default()
                },
                at(24),
            ),
            Err(InboxError::GapDetected {
                retained_floor_position: 1
            })
        ));
        let omitted = store.read_entries(
            "alice",
            ReadQuery {
                include_acked: true,
                ..Default::default()
            },
            at(24),
        )?;
        assert_eq!(
            omitted
                .entries
                .iter()
                .map(|e| e.last_position)
                .collect::<Vec<_>>(),
            [2, 3, 4, 5]
        );
        assert_eq!(omitted.next_after_position, 5);
        let bob_empty = store.read_entries("bob", ReadQuery::default(), at(24))?;
        assert!(bob_empty.entries.is_empty());
        assert_eq!(bob_empty.last_position, None);
        assert_eq!(bob_empty.next_after_position, 1);
        let result = store.read_entries(
            "alice",
            ReadQuery {
                after_position: Some(1),
                include_acked: true,
                ..Default::default()
            },
            at(24),
        )?;
        assert_eq!(
            result
                .entries
                .iter()
                .map(|e| e.last_position)
                .collect::<Vec<_>>(),
            [2, 3, 4, 5]
        );
        store.ack_through("alice", 2, at(1))?;
        Ok(())
    })
    .await
    .unwrap();
    tick(&mut ticks, 2).await;
    assert_eq!(status(&host, "alice").await, (2, 0));
    assert_eq!(ledger_counts(&path), (3, 3, 6));
    tick(&mut ticks, 2).await;
    assert_eq!(status(&host, "alice").await, (3, 0));
    assert_eq!(ledger_counts(&path), (2, 2, 6));
    host.shutdown().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn inbox_pruner_retries_atomically_and_expires_tombstones_independently() {
    let home = tempfile::tempdir().unwrap();
    let config = config(
        home.path(),
        json!({"inbox_acked_retention_secs":1,"inbox_prune_interval_secs":2}),
    )
    .unwrap();
    let path = config.runtime_db_path().with_file_name("inbox.db");
    let host = host(config);
    let mut ticks = mount(&host, at(604_794)).await;
    let (scope, original) = host
        .with_inbox(|store| {
            let scope = bind(store, "alice");
            let original = put(store, scope, "replay");
            store.ack_through("alice", 1, at(1))?;
            Ok((scope, original))
        })
        .await
        .unwrap();
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TRIGGER reject_floor BEFORE UPDATE OF retained_floor_position ON inbox_agent_state
         BEGIN SELECT RAISE(ABORT, 'synthetic write failure'); END;",
    )
    .unwrap();
    tick(&mut ticks, 2).await;
    assert_eq!(status(&host, "alice").await, (0, 0));
    assert_eq!(ledger_counts(&path), (1, 1, 1));
    db.execute_batch("DROP TRIGGER reject_floor").unwrap();
    tick(&mut ticks, 2).await;
    assert_eq!(status(&host, "alice").await, (1, 0));
    assert_eq!(ledger_counts(&path), (0, 0, 1));
    host.with_inbox(move |store| {
        assert_eq!(
            ingest(store, scope, "replay", b"fixture", at(604_798))?,
            Receipt::Duplicate(original.clone())
        );
        assert!(matches!(
            ingest(store, scope, "replay", b"changed", at(604_798)),
            Err(InboxError::ExternalIdConflict { first }) if first == original
        ));
        Ok(())
    })
    .await
    .unwrap();
    tick(&mut ticks, 2).await;
    assert_eq!(status(&host, "alice").await, (1, 0));
    assert_eq!(ledger_counts(&path), (0, 0, 0));
    host.shutdown().await.unwrap();
}
