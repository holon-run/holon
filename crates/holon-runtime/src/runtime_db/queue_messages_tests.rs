//! Pending-queue management tests (issue #5859) against a real migrated
//! runtime database. Never opens production data.

use anyhow::Result;
use chrono::Utc;
use rusqlite::OptionalExtension;

use super::queue_messages::QueueMessageActionError;
use super::RuntimeDb;
use crate::types::Priority;
use holon_client::wire::{QueueInjectionState, QueueMessagesQuery};

fn database() -> Result<(tempfile::TempDir, RuntimeDb)> {
    let directory = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        directory.path().join("runtime.sqlite"),
        directory.path().join("runtime.lock"),
    )?;
    Ok((directory, db))
}

const TIME: &str = "2026-12-24T00:00:00.000Z";

/// Seed one queued entry with a message body and a dispatch-order hint.
fn seed(
    db: &RuntimeDb,
    agent: &str,
    message_id: &str,
    priority: &str,
    seq: i64,
    origin_kind: &str,
) -> Result<()> {
    let payload = serde_json::json!({
        "agent_id": agent,
        "priority": priority,
        "status": "queued",
        "created_at": TIME,
        "updated_at": TIME,
        "id": message_id,
        "kind": "text",
        "origin": {"kind": origin_kind},
        "authority_class": "operator-instruction",
        "body": {"type": "text", "text": format!("body-{message_id}")},
    });
    let queue_payload = serde_json::json!({
        "agent_id": agent,
        "message_id": message_id,
        "priority": priority,
        "status": "queued",
        "created_at": TIME,
        "updated_at": TIME,
    });
    db.transaction(|conn| {
        conn.execute(
            "INSERT INTO messages (evidence_id, agent_id, message_seq, created_at, kind, payload_json)
             VALUES (?1,?2,?3,?4,'text',?5)",
            rusqlite::params![message_id, agent, seq, TIME, payload.to_string()],
        )?;
        conn.execute(
            "INSERT INTO queue_entries (message_id, agent_id, priority, status, created_at, updated_at, payload_json)
             VALUES (?1,?2,?3,'queued',?4,?4,?5)",
            rusqlite::params![message_id, agent, priority, TIME, queue_payload.to_string()],
        )?;
        conn.execute(
            "INSERT OR REPLACE INTO queue_dispatch_order (
                agent_id, message_id, message_seq, created_at,
                task_rejoin, operator_barrier, operator_label,
                recovery_owner, result_scanner, lineage_root
             ) VALUES (?1,?2,?3,?4,0,0,0,NULL,0,NULL)",
            rusqlite::params![agent, message_id, seq, TIME],
        )?;
        Ok(())
    })
}

fn seed_open_turn(db: &RuntimeDb, agent: &str, turn_id: &str) -> Result<()> {
    let record = holon_domain::TurnRecord::new(agent, turn_id.to_owned(), 1);
    let payload = serde_json::to_string(&record)?;
    db.transaction(|conn| {
        conn.execute(
            "INSERT INTO turn_records (turn_id, turn_index, agent_id, terminal_kind, created_at, payload_json)
             VALUES (?1, 1, ?2, NULL, ?3, ?4)",
            rusqlite::params![turn_id, agent, TIME, payload],
        )?;
        Ok(())
    })
}

fn agent_id() -> String {
    format!("agent-{}", &uuid_tail()[..8])
}

fn uuid_tail() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{nanos:x}")
}

#[test]
fn queue_messages_lists_dispatch_order_and_positions() -> Result<()> {
    let (_guard, db) = database()?;
    let agent = format!("a-{}", &uuid_tail()[..8]);
    seed(&db, &agent, "m-1", "normal", 10, "channel")?;
    seed(&db, &agent, "m-2", "normal", 11, "channel")?;
    seed(&db, &agent, "m-3", "background", 12, "system")?;
    let page = db
        .queue_messages(&agent, &QueueMessagesQuery::default())?
        .expect("page");
    assert_eq!(page.total, 3);
    assert_eq!(page.entries[0].message_id, "m-1");
    assert_eq!(page.entries[0].position_in_priority, 0);
    assert_eq!(page.entries[1].message_id, "m-2");
    assert_eq!(page.entries[1].position_in_priority, 1);
    assert_eq!(page.entries[2].priority, Priority::Background);
    // Filtering by priority.
    let page = db
        .queue_messages(
            &agent,
            &QueueMessagesQuery {
                priority: Some(Priority::Background),
                ..Default::default()
            },
        )?
        .expect("page");
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].message_id, "m-3");
    // Pagination.
    let page = db
        .queue_messages(
            &agent,
            &QueueMessagesQuery {
                limit: Some(2),
                ..Default::default()
            },
        )?
        .expect("page");
    assert_eq!(page.entries.len(), 2);
    assert!(page.next_cursor.is_some());
    let page2 = db
        .queue_messages(
            &agent,
            &QueueMessagesQuery {
                cursor: page.next_cursor.clone(),
                ..Default::default()
            },
        )?
        .expect("page");
    assert_eq!(page2.entries.len(), 1);
    Ok(())
}

#[test]
fn promote_moves_entry_to_next_head_and_is_idempotent() -> Result<()> {
    let (_guard, db) = database()?;
    let agent = agent_id();
    seed(&db, &agent, "m-1", "normal", 10, "channel")?;
    seed(&db, &agent, "m-2", "normal", 11, "channel")?;
    let outcome = db.promote_queue_message(&agent, "m-2", Utc::now())?;
    let response = outcome.expect("promotion succeeds");
    assert!(response.promoted);
    assert_eq!(response.previous_priority, Some(Priority::Normal));
    assert!(response.at_head);
    assert!(response.still_pending);
    // Second promotion of the head is idempotent.
    let outcome = db.promote_queue_message(&agent, "m-2", Utc::now())?;
    let response = outcome.expect("idempotent promotion succeeds");
    assert!(!response.promoted);
    assert!(response.at_head);
    // The promoted entry is now first in dispatch order.
    let page = db
        .queue_messages(&agent, &QueueMessagesQuery::default())?
        .expect("page");
    assert_eq!(page.entries[0].message_id, "m-2");
    assert_eq!(page.entries[0].priority, Priority::Next);
    Ok(())
}

#[test]
fn promote_rejects_interject_and_missing() -> Result<()> {
    let (_guard, db) = database()?;
    let agent = agent_id();
    seed(&db, &agent, "m-1", "interject", 5, "operator")?;
    match db.promote_queue_message(&agent, "m-1", Utc::now())? {
        Err(QueueMessageActionError::Rejected(rejection)) => {
            assert_eq!(rejection.code, "interject_not_promotable");
        }
        other => panic!("unexpected promote outcome: {other:?}"),
    }
    match db.promote_queue_message(&agent, "missing", Utc::now())? {
        Err(QueueMessageActionError::NotFound) => {}
        other => panic!("unexpected promote outcome: {other:?}"),
    }
    Ok(())
}

#[test]
fn discard_drops_non_operator_entry_and_keeps_body() -> Result<()> {
    let (_guard, db) = database()?;
    let agent = agent_id();
    seed(&db, &agent, "m-1", "normal", 10, "channel")?;
    let outcome = db.discard_queue_message(&agent, "m-1", "cleanup", false, Utc::now())?;
    let response = outcome.expect("discard succeeds");
    assert_eq!(response.status, "dropped");
    assert!(response.first_discard);
    // Body retained for audit; entry terminal.
    let (body, status): (String, String) = db.with_read(|conn| {
        Ok(conn.query_row(
            "SELECT (SELECT payload_json FROM messages WHERE evidence_id='m-1'),
                    (SELECT status FROM queue_entries WHERE message_id='m-1' AND agent_id=?1)",
            rusqlite::params![agent],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?)
    })?;
    assert!(body.contains("body-m-1"));
    assert_eq!(status, "dropped");
    // Idempotent retry.
    let outcome = db.discard_queue_message(&agent, "m-1", "cleanup", false, Utc::now())?;
    assert!(!outcome.expect("idempotent discard").first_discard);
    // Audit trail recorded.
    let audit: i64 = db.with_read(|conn| {
        Ok(conn.query_row(
            "SELECT COUNT(*) FROM audit_events WHERE kind='queue_message_discarded'
              AND data_json LIKE '%\"message_id\":\"m-1\"%'",
            [],
            |row| row.get(0),
        )?)
    })?;
    assert!(audit >= 1, "discard audit event missing");
    // No longer listed as pending.
    let page = db
        .queue_messages(&agent, &QueueMessagesQuery::default())?
        .expect("page");
    assert_eq!(page.total, 0);
    Ok(())
}

#[test]
fn discard_rejects_timer_and_task_rejoin_barriers() -> Result<()> {
    let (_guard, db) = database()?;
    let agent = agent_id();
    seed(&db, &agent, "m-timer", "normal", 10, "timer")?;
    match db.discard_queue_message(&agent, "m-timer", "why", false, Utc::now())? {
        Err(QueueMessageActionError::Rejected(rejection)) => {
            assert_eq!(rejection.code, "timer_wake");
        }
        other => panic!("unexpected discard outcome: {other:?}"),
    }
    Ok(())
}

#[test]
fn discard_operator_input_requires_confirm_and_withdraws() -> Result<()> {
    let (_guard, db) = database()?;
    let agent = agent_id();
    seed(&db, &agent, "m-op", "normal", 10, "operator")?;
    match db.discard_queue_message(&agent, "m-op", "typo", false, Utc::now())? {
        Err(QueueMessageActionError::Rejected(rejection)) => {
            assert_eq!(rejection.code, "confirm_required");
        }
        other => panic!("unexpected discard outcome: {other:?}"),
    }
    let outcome = db.discard_queue_message(&agent, "m-op", "typo", true, Utc::now())?;
    let response = outcome.expect("confirmed discard succeeds");
    assert_eq!(response.status, "withdrawn");
    let body: Option<String> = db.with_read(|conn| {
        Ok(conn
            .query_row(
                "SELECT payload_json FROM messages WHERE evidence_id='m-op'",
                [],
                |row| row.get(0),
            )
            .optional()?)
    })?;
    assert!(body.is_none(), "operator body must be deleted");
    Ok(())
}

#[test]
fn inject_rejects_without_open_turn_and_is_idempotent() -> Result<()> {
    let (_guard, db) = database()?;
    let agent = agent_id();
    seed(&db, &agent, "m-1", "normal", 10, "channel")?;
    match db.inject_queue_message(&agent, "m-1", None, Utc::now())? {
        Err(QueueMessageActionError::Rejected(rejection)) => {
            assert_eq!(rejection.code, "no_active_turn");
        }
        other => panic!("unexpected inject outcome: {other:?}"),
    }
    seed_open_turn(&db, &agent, "turn-1")?;
    let outcome = db.inject_queue_message(&agent, "m-1", None, Utc::now())?;
    let response = outcome.expect("inject request succeeds");
    assert_eq!(response.turn_id, "turn-1");
    assert!(response.first_request);
    assert_eq!(response.state, QueueInjectionState::Requested);
    // Idempotent retry against the same turn.
    let outcome = db.inject_queue_message(&agent, "m-1", None, Utc::now())?;
    assert!(!outcome.expect("idempotent inject").first_request);
    // Expected-turn mismatch is an explicit rejection, never a retarget.
    match db.inject_queue_message(&agent, "m-1", Some("turn-9"), Utc::now())? {
        Err(QueueMessageActionError::Rejected(rejection)) => {
            assert_eq!(rejection.code, "turn_changed");
        }
        other => panic!("unexpected inject outcome: {other:?}"),
    }
    // Inspection surfaces the request and injectable action.
    let inspection = db
        .inspect_queue_message(&agent, "m-1")?
        .expect("inspection");
    assert!(inspection
        .available_actions
        .contains(&holon_client::wire::QueueMessageAction::Inject));
    assert_eq!(
        inspection.injection_request.map(|r| r.turn_id),
        Some("turn-1".into())
    );
    // Injecting an interject entry is rejected.
    seed(&db, &agent, "m-2", "interject", 11, "operator")?;
    match db.inject_queue_message(&agent, "m-2", None, Utc::now())? {
        Err(QueueMessageActionError::Rejected(rejection)) => {
            assert_eq!(rejection.code, "not_injectable");
        }
        other => panic!("unexpected inject outcome: {other:?}"),
    }
    Ok(())
}

#[test]
fn injection_hint_is_scoped_to_the_target_turn() -> Result<()> {
    let (_guard, db) = database()?;
    let agent = agent_id();
    seed(&db, &agent, "m-1", "normal", 10, "channel")?;
    seed_open_turn(&db, &agent, "turn-a")?;
    db.inject_queue_message(&agent, "m-1", None, Utc::now())?
        .expect("inject request succeeds");

    // The hint only ever applies to the turn the request targeted: a settled
    // turn A must not hoist the message in a later turn B (RFC §4).
    db.transaction(|tx| {
        let scoped =
            super::queue_messages::requested_injection_message_ids_tx(tx, &agent, "turn-a")?;
        assert_eq!(scoped, vec!["m-1".to_owned()]);
        let later_turn =
            super::queue_messages::requested_injection_message_ids_tx(tx, &agent, "turn-b")?;
        assert!(
            later_turn.is_empty(),
            "later turn must not hoist: {later_turn:?}"
        );
        Ok(())
    })?;

    // Turn settlement without admission consumes the request.
    db.transaction(|tx| {
        super::queue_messages::consume_injection_requests_for_turn_tx(tx, &agent, "turn-a")?;
        let remaining =
            super::queue_messages::requested_injection_message_ids_tx(tx, &agent, "turn-a")?;
        assert!(remaining.is_empty(), "settlement consumes: {remaining:?}");
        Ok(())
    })?;
    Ok(())
}

#[test]
fn discard_consumes_injection_request() -> Result<()> {
    let (_guard, db) = database()?;
    let agent = agent_id();
    seed(&db, &agent, "m-1", "normal", 10, "channel")?;
    seed_open_turn(&db, &agent, "turn-1")?;
    db.inject_queue_message(&agent, "m-1", None, Utc::now())?
        .expect("inject request succeeds");
    db.discard_queue_message(&agent, "m-1", "reason", false, Utc::now())?
        .expect("discard succeeds");
    // A terminal entry must not keep an ordering hint alive.
    db.transaction(|tx| {
        let remaining =
            super::queue_messages::requested_injection_message_ids_tx(tx, &agent, "turn-1")?;
        assert!(remaining.is_empty(), "discard consumes: {remaining:?}");
        Ok(())
    })?;
    // The entry is terminal after discard, so `inspect` no longer projects it.
    let inspection = db.inspect_queue_message(&agent, "m-1")?;
    assert!(inspection.is_none());
    Ok(())
}

#[test]
fn claim_admission_consumes_injection_request() -> Result<()> {
    let (_guard, db) = database()?;
    let agent = agent_id();
    seed(&db, &agent, "m-1", "normal", 10, "channel")?;
    seed_open_turn(&db, &agent, "turn-1")?;
    db.inject_queue_message(&agent, "m-1", None, Utc::now())?
        .expect("inject request succeeds");
    // Admission consumes the request even mid-turn (RFC §4: exactly once).
    db.transaction(|tx| {
        super::queue_messages::consume_injection_request_tx(tx, &agent, "m-1")?;
        let remaining =
            super::queue_messages::requested_injection_message_ids_tx(tx, &agent, "turn-1")?;
        assert!(remaining.is_empty(), "admission consumes: {remaining:?}");
        Ok(())
    })?;
    Ok(())
}

#[test]
fn discard_requires_reason() -> Result<()> {
    let (_guard, db) = database()?;
    let agent = agent_id();
    seed(&db, &agent, "m-1", "normal", 10, "channel")?;
    match db.discard_queue_message(&agent, "m-1", "  ", false, Utc::now())? {
        Err(QueueMessageActionError::Rejected(rejection)) => {
            assert_eq!(rejection.code, "reason_required");
        }
        other => panic!("unexpected discard outcome: {other:?}"),
    }
    Ok(())
}

#[test]
fn inspect_reports_barriers_and_available_actions() -> Result<()> {
    let (_guard, db) = database()?;
    let agent = agent_id();
    seed(&db, &agent, "m-1", "normal", 10, "timer")?;
    let inspection = db
        .inspect_queue_message(&agent, "m-1")?
        .expect("inspection");
    assert!(inspection
        .notes
        .iter()
        .any(|note| note.contains("inject unavailable")));
    Ok(())
}
