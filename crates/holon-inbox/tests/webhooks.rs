use chrono::{DateTime, TimeDelta, Utc};
use holon_inbox::{
    BindingStatus, InboxConfig, InboxError, InboxStore, IncomingEvent, NotifyPolicy, Receipt,
    WakeClass, WebhookOptions,
};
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
                filters: None,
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
    assert_eq!(summary.created_at, at(0));
    assert_eq!(summary.updated_at, at(0));
    assert_eq!(
        summary.token_fingerprint,
        token(41).chars().take(16).collect::<String>()
    );
    assert!(!format!("{summary:?}").contains(&token(41)));
    assert!(store.list_webhook_bindings("bob").unwrap().is_empty());
}

#[test]
fn webhook_listing_tracks_binding_created_at_and_updated_at_independently_of_token_rotation() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    store
        .ensure_webhook_binding(
            "alice",
            "deploy",
            WebhookOptions::default(),
            || token(51),
            at(1_000),
        )
        .unwrap();

    // Updating binding options reuses the token but advances binding updated_at while preserving created_at.
    let updated = store
        .ensure_webhook_binding(
            "alice",
            "deploy",
            WebhookOptions {
                notify_policy: NotifyPolicy::Quiet,
                quiet_window_ms: 500,
                max_hold_ms: 1_500,
                filters: None,
            },
            || token(52),
            at(5_000),
        )
        .unwrap();
    assert!(!updated.rotated);
    let listed = store.list_webhook_bindings("alice").unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].created_at, at(1_000));
    assert_eq!(listed[0].updated_at, at(5_000));

    // Rotating advances updated_at while preserving original binding created_at.
    store
        .rotate_webhook_binding("alice", "deploy", &token(53), at(9_000))
        .unwrap();
    let listed = store.list_webhook_bindings("alice").unwrap();
    assert_eq!(listed[0].created_at, at(1_000));
    assert_eq!(listed[0].updated_at, at(9_000));

    // Revoking advances updated_at while preserving original binding created_at.
    store
        .revoke_webhook_binding("alice", "deploy", at(12_000))
        .unwrap();
    let listed = store.list_webhook_bindings("alice").unwrap();
    assert_eq!(listed[0].created_at, at(1_000));
    assert_eq!(listed[0].updated_at, at(12_000));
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
fn ensure_binding_if_absent_preserves_existing_policy_and_revocation() {
    let mut store = InboxStore::open_in_memory(InboxConfig::default()).unwrap();
    let initial = holon_inbox::BindingSpec {
        binding_id: "legacy-callback:alice".into(),
        owner_agent_id: "alice".into(),
        kind: holon_inbox::BindingKind::ExternalTrigger,
        notify_policy: NotifyPolicy::Coalesced,
        quiet_window_ms: 0,
        max_hold_ms: 0,
        status: BindingStatus::Active,
        config: json!({}),
    };
    let created = store.ensure_binding_if_absent(&initial, at(0)).unwrap();
    assert_eq!(created.generation, 1);
    assert_eq!(created.spec.quiet_window_ms, 0);

    // Operator customizes policy on the existing binding.
    let customized = holon_inbox::BindingSpec {
        quiet_window_ms: 30_000,
        max_hold_ms: 60_000,
        config: json!({ "filters": { "receive_event_types": ["deploy"] } }),
        ..initial.clone()
    };
    store.upsert_binding(&customized, at(10)).unwrap();

    // Calling ensure_binding_if_absent with defaults must preserve customized policy.
    let preserved = store.ensure_binding_if_absent(&initial, at(20)).unwrap();
    assert_eq!(preserved.generation, 1);
    assert_eq!(preserved.spec.quiet_window_ms, 30_000);
    assert_eq!(preserved.spec.max_hold_ms, 60_000);
    assert_eq!(preserved.spec.config, customized.config);

    // Revoking the binding must not be undone by ensure_binding_if_absent.
    let revoked = store
        .bump_or_revoke_binding_generation(
            holon_inbox::BindingScope {
                owner_agent_id: "alice",
                binding_id: "legacy-callback:alice",
                generation: preserved.generation,
            },
            BindingStatus::Revoked,
            at(30),
        )
        .unwrap();
    assert_eq!(revoked.spec.status, BindingStatus::Revoked);

    let still_revoked = store.ensure_binding_if_absent(&initial, at(40)).unwrap();
    assert_eq!(still_revoked.spec.status, BindingStatus::Revoked);
    assert_eq!(still_revoked.generation, revoked.generation);

    let err = store
        .ingest(
            holon_inbox::BindingScope {
                owner_agent_id: "alice",
                binding_id: "legacy-callback:alice",
                generation: still_revoked.generation,
            },
            event(Some("evt-after-revoke")),
            at(50),
        )
        .unwrap_err();
    assert!(matches!(
        err,
        InboxError::BindingInactive(BindingStatus::Revoked)
    ));
}
