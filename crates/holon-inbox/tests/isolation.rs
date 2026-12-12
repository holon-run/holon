use chrono::{DateTime, Utc};
use holon_inbox::{
    ArmWait, BindingKind, BindingScope, BindingSpec, BindingStatus, InboxConfig, InboxError,
    InboxStore, IncomingEvent, NotifyPolicy, Receipt, WakeClass,
};
use serde_json::json;
use std::{sync::Barrier, thread};

#[test]
fn rejects_foreign_database_without_changing_its_journal_or_schema() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("unrelated.db");
    let foreign = rusqlite::Connection::open(&path).unwrap();
    foreign
        .execute_batch("CREATE TABLE unrelated(note TEXT); INSERT INTO unrelated VALUES ('keep');")
        .unwrap();
    assert!(matches!(
        InboxStore::open(&path, InboxConfig::default()),
        Err(InboxError::Invalid(_))
    ));
    let journal: String = foreign
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(journal, "delete");
    let tables: u32 = foreign
        .query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))
        .unwrap();
    assert_eq!(tables, 1);
}

#[test]
fn separate_connections_serialize_intake_and_wait_registration() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inbox.db");
    let mut writer = InboxStore::open(&path, InboxConfig::default()).unwrap();
    let mut waiter = InboxStore::open(&path, InboxConfig::default()).unwrap();
    let mut writer_two = InboxStore::open(&path, InboxConfig::default()).unwrap();
    let now = DateTime::<Utc>::UNIX_EPOCH;
    let scope = BindingScope {
        owner_agent_id: "agent",
        binding_id: "binding",
        generation: 1,
    };
    writer
        .upsert_binding(
            &BindingSpec {
                binding_id: scope.binding_id.into(),
                owner_agent_id: scope.owner_agent_id.into(),
                kind: BindingKind::ExternalTrigger,
                notify_policy: NotifyPolicy::Coalesced,
                quiet_window_ms: 0,
                max_hold_ms: 0,
                status: BindingStatus::Active,
                config: json!({}),
            },
            now,
        )
        .unwrap();

    let barrier = Barrier::new(3);
    let provenance = json!({});
    let event = IncomingEvent {
        external_event_id: Some("occurrence"),
        business_keys: Default::default(),
        source: "fixture",
        event_name: "complete",
        subject: Some("build-7"),
        group_key: None,
        wake_class: WakeClass::Immediate,
        summary: "complete",
        provenance: &provenance,
        occurred_at: now,
        payload: None,
    };
    thread::scope(|s| {
        let a = s.spawn(|| {
            barrier.wait();
            writer.ingest(scope, event, now).unwrap()
        });
        let b = s.spawn(|| {
            barrier.wait();
            writer_two.ingest(scope, event, now).unwrap()
        });
        barrier.wait();
        waiter
            .arm_wait_claim(
                ArmWait {
                    binding: scope,
                    wait_id: "wait",
                    wait_generation: 1,
                    work_item_id: None,
                    after_position: 0,
                    subject: event.subject,
                },
                now,
            )
            .unwrap();
        let entry = match (a.join().unwrap(), b.join().unwrap()) {
            (Receipt::Inserted(entry), Receipt::Duplicate(duplicate))
            | (Receipt::Duplicate(duplicate), Receipt::Inserted(entry)) => {
                assert_eq!(entry, duplicate);
                entry
            }
            other => panic!("expected one committed receipt, got {other:?}"),
        };
        let claims = waiter
            .take_matched_wait_claims(scope.owner_agent_id, None)
            .unwrap();
        assert_eq!(claims.len(), 1);
        assert_eq!(claims[0].matched.as_ref(), Some(&entry));
        assert_eq!(entry.position, 1);
    });
    let status = waiter.agent_status(scope.owner_agent_id).unwrap();
    assert_eq!((status.head_position, status.unread_count), (1, 1));
}
