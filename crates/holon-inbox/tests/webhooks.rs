use chrono::{DateTime, TimeDelta, Utc};
use holon_inbox::{
    BindingStatus, InboxConfig, InboxError, InboxStore, IncomingEvent, NotifyPolicy, Receipt,
    WakeClass, WebhookOptions,
};
use rusqlite::Connection;
use serde_json::json;
use std::sync::OnceLock;

fn at(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(1_770_000_000, 0).unwrap() + TimeDelta::milliseconds(ms)
}

fn token(n: u64) -> String {
    format!("tok-{n:032}")
}

fn event(external_event_id: Option<&'static str>) -> IncomingEvent<'static> {
    static PROVENANCE: OnceLock<serde_json::Value> = OnceLock::new();
    IncomingEvent {
        external_event_id,
        business_keys: Default::default(),
        source: "webhook",
        event_name: "webhook",
        subject: None,
        group_key: None,
        wake_class: WakeClass::Immediate,
        summary: "summary",
        provenance: PROVENANCE.get_or_init(|| json!({ "kind": "webhook" })),
        occurred_at: at(1),
        payload: None,
    }
}

#[test]
fn webhook_ensure_is_idempotent_and_returns_the_same_token() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let first = store
        .ensure_webhook_binding(
            "alice",
            "default",
            WebhookOptions::default(),
            || token(1),
            at(0),
        )
        .unwrap();
    assert_eq!(first.binding.generation, 1);
    assert_eq!(first.binding.spec.status, BindingStatus::Active);
    assert!(first.rotated);

    let again = store
        .ensure_webhook_binding(
            "alice",
            "default",
            WebhookOptions {
                notify_policy: NotifyPolicy::Quiet,
                quiet_window_ms: 500,
                max_hold_ms: 900,
            },
            || token(2),
            at(10),
        )
        .unwrap();
    assert_eq!(again.token, first.token);
    assert!(!again.rotated);
    assert_eq!(again.binding.generation, 1);
    assert_eq!(again.binding.spec.quiet_window_ms, 500);

    // Token fn is not consumed on the idempotent path.
    assert!(store
        .resolve_active_webhook_by_token(&first.token)
        .unwrap()
        .is_some());
}

#[test]
fn webhook_revoke_then_ensure_rotates_token_and_generation() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let first = store
        .ensure_webhook_binding(
            "alice",
            "default",
            WebhookOptions::default(),
            || token(1),
            at(0),
        )
        .unwrap();
    store
        .revoke_webhook_binding("alice", "default", at(10))
        .unwrap();
    assert!(store
        .resolve_active_webhook_by_token(&first.token)
        .unwrap()
        .is_none());

    let second = store
        .ensure_webhook_binding(
            "alice",
            "default",
            WebhookOptions::default(),
            || token(2),
            at(20),
        )
        .unwrap();
    assert_eq!(second.token, token(2));
    assert_eq!(second.binding.generation, 3);
    assert_eq!(second.binding.spec.status, BindingStatus::Active);
    assert!(store
        .resolve_active_webhook_by_token(&token(1))
        .unwrap()
        .is_none());
    assert!(store
        .resolve_active_webhook_by_token(&token(2))
        .unwrap()
        .is_some());
}

#[test]
fn webhook_rotate_fences_the_old_token_immediately() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let first = store
        .ensure_webhook_binding(
            "alice",
            "default",
            WebhookOptions::default(),
            || token(1),
            at(0),
        )
        .unwrap();
    let rotated = store
        .rotate_webhook_binding("alice", "default", &token(2), at(10))
        .unwrap();
    assert_eq!(rotated.binding.generation, first.binding.generation + 1);
    assert!(store
        .resolve_active_webhook_by_token(&first.token)
        .unwrap()
        .is_none());
    assert!(store
        .resolve_active_webhook_by_token(&token(2))
        .unwrap()
        .is_some());
    assert!(matches!(
        store.rotate_webhook_binding("alice", "missing", &token(3), at(20)),
        Err(InboxError::BindingNotFound)
    ));
}

#[test]
fn webhook_listing_never_exposes_the_token_secret() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    store
        .ensure_webhook_binding(
            "alice",
            "default",
            WebhookOptions::default(),
            || token(41),
            at(0),
        )
        .unwrap();
    let summaries = store.list_webhook_bindings("alice").unwrap();
    assert_eq!(summaries.len(), 1);
    let summary = &summaries[0];
    assert_eq!(summary.webhook_name, "default");
    assert_eq!(
        summary.token_fingerprint,
        token(41).chars().take(16).collect::<String>()
    );
    assert!(!format!("{summary:?}").contains(&token(41)));
    assert!(store.list_webhook_bindings("bob").unwrap().is_empty());
}

#[test]
fn webhook_ingest_deduplicates_by_external_event_id() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let outcome = store
        .ensure_webhook_binding(
            "alice",
            "default",
            WebhookOptions::default(),
            || token(1),
            at(0),
        )
        .unwrap();
    let scope = holon_inbox::BindingScope {
        owner_agent_id: "alice",
        binding_id: &outcome.binding.spec.binding_id,
        generation: outcome.binding.generation,
    };
    let first = store
        .ingest(scope, event(Some("delivery-1")), at(10))
        .unwrap();
    let replay = store
        .ingest(scope, event(Some("delivery-1")), at(20))
        .unwrap();
    assert!(matches!(replay, Receipt::Duplicate(existing) if existing == first_entry(&first)));
    assert_eq!(store.agent_status("alice").unwrap().head_position, 1);
}

fn first_entry(receipt: &Receipt) -> holon_inbox::EntryRef {
    match receipt {
        Receipt::Inserted(entry) => entry.clone(),
        other => panic!("expected insert, got {other:?}"),
    }
}

#[test]
fn webhook_purge_agent_clears_tokens_and_bindings() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    store
        .ensure_webhook_binding(
            "alice",
            "default",
            WebhookOptions::default(),
            || token(1),
            at(0),
        )
        .unwrap();
    store.purge_agent("alice").unwrap();
    assert!(store.list_webhook_bindings("alice").unwrap().is_empty());
    assert!(store
        .resolve_active_webhook_by_token(&token(1))
        .unwrap()
        .is_none());
}

#[test]
fn v1_database_upgrades_in_place_with_webhook_support() {
    legacy_database_upgrades_in_place_with_webhook_support(1);
}

#[test]
fn v3_database_upgrades_in_place_preserving_webhooks() {
    legacy_database_upgrades_in_place_with_webhook_support(3);
}

fn legacy_database_upgrades_in_place_with_webhook_support(version: i64) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("inbox.db");
    {
        let mut store = InboxStore::open(&path, InboxConfig::default()).unwrap();
        store
            .ensure_webhook_binding(
                "alice",
                "default",
                WebhookOptions::default(),
                || token(1),
                at(0),
            )
            .unwrap();
    }
    // Simulate a v1 ledger: no webhook table or business keys.
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "DROP INDEX idx_inbox_entries_entity_key;
             DROP INDEX idx_inbox_entries_operation_key;
             ALTER TABLE inbox_entries DROP COLUMN entity_key;
             ALTER TABLE inbox_entries DROP COLUMN operation_key;",
        )
        .unwrap();
        if version == 1 {
            conn.execute_batch(
                "DROP TABLE inbox_webhook_tokens;
                 ALTER TABLE inbox_bindings DROP COLUMN mcp_failure_kind;
                 DELETE FROM inbox_bindings WHERE kind = 'webhook';",
            )
            .unwrap();
        }
        conn.pragma_update(None, "user_version", version).unwrap();
    }
    let mut store = InboxStore::open(&path, InboxConfig::default()).unwrap();
    let expected_token = token(if version == 1 { 2 } else { 1 });
    let migrated = store
        .ensure_webhook_binding(
            "alice",
            "default",
            WebhookOptions::default(),
            || token(2),
            at(10),
        )
        .unwrap();
    assert_eq!(migrated.token, expected_token);
    assert!(store
        .resolve_active_webhook_by_token(&expected_token)
        .unwrap()
        .is_some());
    let conn = Connection::open(&path).unwrap();
    conn.prepare("SELECT entity_key, operation_key FROM inbox_entries")
        .unwrap();
    conn.prepare("SELECT mcp_failure_kind FROM inbox_bindings")
        .unwrap();
}
