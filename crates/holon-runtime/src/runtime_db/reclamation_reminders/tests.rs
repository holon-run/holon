use super::*;
use crate::runtime_db::agent_relations::{
    independent_creation_records, supervised_creation_records,
};
use crate::runtime_db::RuntimeDb;
use crate::types::{
    AgentCanonicalDurability, AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset,
    AgentState, AgentStatus, AgentSupervisionRecord, AgentSupervisionState, AgentVisibility,
    AuthorityClass, BriefKind, BriefRecord, MessageBody, MessageEnvelope, MessageKind,
    MessageOrigin, Priority, TranscriptEntry, TranscriptEntryKind, WaitConditionKind,
    WaitConditionRecord, WaitConditionStatus, WorkItemRecord, WorkItemState,
};
use chrono::{TimeZone, Utc};
use serde_json::json;
use tempfile::tempdir;

fn open_db_at(dir: &std::path::Path) -> RuntimeDb {
    RuntimeDb::open_and_migrate(dir.join("runtime.sqlite"), dir.join("runtime.lock")).unwrap()
}

fn seed_parent(db: &RuntimeDb, parent_id: &str) -> AgentIdentityRecord {
    let identity = AgentIdentityRecord::new(
        parent_id,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    let relations =
        independent_creation_records(&identity, None, AgentCanonicalDurability::Persistent);
    db.agent_identities()
        .create_with_relations(&identity, &relations)
        .unwrap();
    let mut state = AgentState::new(parent_id);
    state.status = AgentStatus::AwakeIdle;
    db.agent_states().upsert_for_fixture(&state).unwrap();
    identity
}

fn seed_supervised_child(
    db: &RuntimeDb,
    parent_id: &str,
    child_id: &str,
    created_at: DateTime<Utc>,
) -> AgentIdentityRecord {
    let task_id = format!("task-{child_id}");
    let mut child = AgentIdentityRecord::new(
        child_id,
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_id.to_string()),
        Some(task_id.clone()),
    );
    child.created_at = created_at;
    child.updated_at = created_at;
    let relations = supervised_creation_records(&child, parent_id, &task_id, None);
    db.agent_identities()
        .create_with_relations(&child, &relations)
        .unwrap();
    let mut state = AgentState::new(child_id);
    state.status = AgentStatus::AwakeIdle;
    db.agent_states().upsert_for_fixture(&state).unwrap();
    child
}

fn transfer_supervision(db: &RuntimeDb, child_id: &str, new_supervisor: &str, now: DateTime<Utc>) {
    let child = db.agent_identities().latest(child_id).unwrap().unwrap();
    let mut edge = db
        .agent_canonical_relations()
        .latest(child_id)
        .unwrap()
        .unwrap()
        .supervision
        .unwrap();
    edge.supervisor_agent_id = new_supervisor.to_string();
    edge.delegated_from_task_id = None;
    edge.revision += 1;
    edge.updated_at = now;
    let mut transferred = child
        .clone()
        .with_lineage_parent_agent_id(child.parent_agent_id.clone());
    transferred.parent_agent_id = Some(new_supervisor.to_string());
    transferred.delegated_from_task_id = None;
    transferred.revision += 1;
    transferred.updated_at = now;
    db.agent_identities().upsert(&transferred).unwrap();
    db.agent_canonical_relations()
        .upsert_supervision(&edge)
        .unwrap();
}

fn bump_incarnation(db: &RuntimeDb, child_id: &str, now: DateTime<Utc>) {
    let mut identity = db.agent_identities().latest(child_id).unwrap().unwrap();
    identity.incarnation += 1;
    identity.revision += 1;
    identity.updated_at = now;
    db.agent_identities().upsert(&identity).unwrap();
}

fn append_message_activity(db: &RuntimeDb, child_id: &str, text: &str) {
    let message = MessageEnvelope::new(
        child_id,
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "test".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text { text: text.into() },
    );
    db.messages()
        .append_with_index_changes(&message, &[])
        .unwrap();
}

fn append_brief_output(db: &RuntimeDb, child_id: &str, text: &str) {
    let brief = BriefRecord::new(child_id, BriefKind::Ack, text, None, None);
    db.evidence().append_brief(&brief).unwrap();
}

fn append_transcript_output(db: &RuntimeDb, child_id: &str, now: DateTime<Utc>) {
    let mut entry = TranscriptEntry::new(
        child_id,
        TranscriptEntryKind::AssistantRound,
        Some(1),
        None,
        json!({"text": "fresh output"}),
    );
    entry.created_at = now;
    db.transaction(|tx| {
        crate::runtime_db::evidence::append_transcript_entry_tx(tx, &entry)?;
        Ok(())
    })
    .unwrap();
}

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, 8, 0, 0).unwrap()
}

#[test]
fn default_policy_waits_seven_days_batches_and_repeats_weekly_after_delivery() {
    let dir = tempdir().unwrap();
    let db = open_db_at(dir.path());
    let base = t0();
    seed_parent(&db, "parent-a");
    // Old identity created 30 days ago must still start from first reliable observation.
    seed_supervised_child(
        &db,
        "parent-a",
        "child-1",
        base - chrono::Duration::days(30),
    );
    seed_supervised_child(
        &db,
        "parent-a",
        "child-2",
        base - chrono::Duration::days(10),
    );
    db.work_items()
        .insert_new(&WorkItemRecord::new(
            "child-1",
            "long-running topic",
            WorkItemState::Open,
        ))
        .unwrap();

    // Day 0: first reliable observation; identity age must not trigger immediate reminder.
    let first = db.scan_subagent_reminder_round(16, base, true).unwrap();
    assert!(first.ran);
    assert_eq!(first.observed, 2);
    assert_eq!(first.changed, 2);
    assert_eq!(first.staged_outbox, 0);
    assert!(db.pending_subagent_reminders(None, 16).unwrap().is_empty());

    // 600 seconds later: daily scan not due and no reminder.
    let at_600s = db
        .scan_subagent_reminder_round(16, base + chrono::Duration::seconds(600), true)
        .unwrap();
    assert!(!at_600s.ran);
    assert!(db.pending_subagent_reminders(None, 16).unwrap().is_empty());

    // Days 1..6: daily rounds execute, observations stay unchanged, still no reminder.
    for day in 1..=6 {
        let now = base + chrono::Duration::days(day);
        let round = db.scan_subagent_reminder_round(16, now, true).unwrap();
        assert!(round.ran, "day {day} should run");
        assert_eq!(
            round.changed, 0,
            "day {day} should not rewrite unchanged rows"
        );
        assert_eq!(round.staged_outbox, 0, "day {day} is under 7 days");
        assert!(db.pending_subagent_reminders(None, 16).unwrap().is_empty());
    }

    // Day 7: first eligible daily scan batches both children into one calm reminder.
    let day7 = base + chrono::Duration::days(7);
    let round7 = db.scan_subagent_reminder_round(16, day7, true).unwrap();
    assert!(round7.ran);
    assert_eq!(round7.staged_outbox, 1);
    let pending = db.pending_subagent_reminders(None, 16).unwrap();
    assert_eq!(pending.len(), 1);
    let msg = &pending[0];
    assert_eq!(msg.agent_id, "parent-a");
    let MessageBody::Text { text } = &msg.body else {
        panic!("expected text reminder");
    };
    assert!(
        text.contains("child-1 (incarnation 1, open_work_item)"),
        "{text}"
    );
    assert!(text.contains("child-2 (incarnation 1)"), "{text}");
    assert!(text.contains("continue to keep"), "{text}");
    assert!(text.contains("does not require or urge deletion"), "{text}");

    // Deliver 3 hours after staging; repeat interval starts from actual delivery time.
    let delivered_at = day7 + chrono::Duration::hours(3);
    assert!(db.subagent_reminder_is_current(msg, delivered_at).unwrap());
    db.acknowledge_subagent_reminder(&msg.id, delivered_at)
        .unwrap();
    assert!(db.pending_subagent_reminders(None, 16).unwrap().is_empty());

    // Day 8..Day 14 (Day 14 is 6d 21h after delivered_at): no repeat yet.
    for day in 8..=14 {
        let now = base + chrono::Duration::days(day);
        let round = db.scan_subagent_reminder_round(16, now, true).unwrap();
        assert!(round.ran, "day {day} scan should run");
        assert_eq!(
            round.staged_outbox, 0,
            "day {day} must not repeat before 7d after delivery"
        );
        assert!(db.pending_subagent_reminders(None, 16).unwrap().is_empty());
    }

    // Day 15 (7d 21h after delivered_at): weekly repeat is eligible again.
    let day15 = base + chrono::Duration::days(15);
    let round15 = db.scan_subagent_reminder_round(16, day15, true).unwrap();
    assert!(round15.ran);
    assert_eq!(round15.staged_outbox, 1);
    assert_eq!(db.pending_subagent_reminders(None, 16).unwrap().len(), 1);
    // Reminders never create deletion jobs.
    assert!(db
        .agent_deletions()
        .latest_for_agent("child-1")
        .unwrap()
        .is_none());
    assert!(db
        .agent_deletions()
        .latest_for_agent("child-2")
        .unwrap()
        .is_none());
}

#[test]
fn explicit_disable_suppresses_ordinary_reminders_without_advancing_schedule() {
    let dir = tempdir().unwrap();
    let db = open_db_at(dir.path());
    let base = t0();
    seed_parent(&db, "parent-a");
    seed_supervised_child(&db, "parent-a", "child-disabled", base);

    let disabled_first = db.scan_subagent_reminder_round(16, base, false).unwrap();
    assert!(!disabled_first.ran);
    assert!(db.subagent_reminder_scan_state().unwrap().is_none());

    let disabled_later = db
        .scan_subagent_reminder_round(16, base + chrono::Duration::days(10), false)
        .unwrap();
    assert!(!disabled_later.ran);
    assert!(db.pending_subagent_reminders(None, 16).unwrap().is_empty());
}

#[test]
fn activity_output_active_execution_transfer_and_incarnation_reset_clock() {
    let dir = tempdir().unwrap();
    let db = open_db_at(dir.path());
    let base = t0();
    seed_parent(&db, "parent-a");
    seed_parent(&db, "parent-b");

    for child in [
        "child-msg",
        "child-brief",
        "child-transcript",
        "child-exec",
        "child-transfer",
        "child-incarnation",
        "child-control",
    ] {
        seed_supervised_child(&db, "parent-a", child, base);
    }

    // Day 0 observation.
    assert_eq!(
        db.scan_subagent_reminder_round(16, base, true)
            .unwrap()
            .changed,
        7
    );

    // Day 6 changes across each distinct reset trigger.
    let day6 = base + chrono::Duration::days(6);
    append_message_activity(&db, "child-msg", "day 6 interaction");
    append_brief_output(&db, "child-brief", "day 6 brief output");
    append_transcript_output(&db, "child-transcript", day6);
    db.wait_conditions()
        .upsert(&WaitConditionRecord {
            id: "wait-exec".into(),
            agent_id: "child-exec".into(),
            work_item_id: None,
            status: WaitConditionStatus::Active,
            kind: WaitConditionKind::External,
            source: None,
            subject_ref: None,
            waiting_for: "external_signal".into(),
            wake_sources: Vec::new(),
            continuation: None,
            created_at: day6,
            updated_at: day6,
            expires_at: None,
            resolved_at: None,
            cancelled_at: None,
            turn_id: None,
            trigger_message_id: None,
            triggered_at: None,
        })
        .unwrap();
    transfer_supervision(&db, "child-transfer", "parent-b", day6);
    bump_incarnation(&db, "child-incarnation", day6);

    // Day 6 daily scan records resets (and clears child-exec while wait is active).
    let round6 = db.scan_subagent_reminder_round(16, day6, true).unwrap();
    assert!(round6.ran);
    assert_eq!(round6.staged_outbox, 0);

    // Clear wait on child-exec before Day 7; its continuous idle clock starts fresh on Day 7.
    db.transaction(|tx| {
        tx.execute(
            "UPDATE wait_conditions SET status = 'resolved' WHERE wait_condition_id = 'wait-exec'",
            [],
        )?;
        Ok(())
    })
    .unwrap();

    // Day 7: ONLY untouched child-control is eligible.
    let day7 = base + chrono::Duration::days(7);
    let round7 = db.scan_subagent_reminder_round(16, day7, true).unwrap();
    assert_eq!(round7.staged_outbox, 1);
    let pending7 = db.pending_subagent_reminders(None, 16).unwrap();
    assert_eq!(pending7.len(), 1);
    assert_eq!(pending7[0].agent_id, "parent-a");
    let MessageBody::Text { text } = &pending7[0].body else {
        panic!("expected text");
    };
    assert!(text.contains("child-control"), "{text}");
    for reset_child in [
        "child-msg",
        "child-brief",
        "child-transcript",
        "child-exec",
        "child-transfer",
        "child-incarnation",
    ] {
        assert!(
            !text.contains(reset_child),
            "{reset_child} must have reset: {text}"
        );
    }
    db.acknowledge_subagent_reminder(&pending7[0].id, day7)
        .unwrap();

    // Day 13 (7 days after Day 6 resets): msg, brief, transcript, incarnation remind parent-a;
    // child-transfer reminds parent-b (current supervisor, never creator parent-a);
    // child-exec only became idle on Day 7 so still NOT eligible until Day 14.
    let day13 = base + chrono::Duration::days(13);
    let round13 = db.scan_subagent_reminder_round(16, day13, true).unwrap();
    assert_eq!(round13.staged_outbox, 2);
    let pending13 = db.pending_subagent_reminders(None, 16).unwrap();
    assert_eq!(pending13.len(), 2);

    let msg_a = pending13.iter().find(|m| m.agent_id == "parent-a").unwrap();
    let msg_b = pending13.iter().find(|m| m.agent_id == "parent-b").unwrap();
    let MessageBody::Text { text: text_a } = &msg_a.body else {
        panic!("expected text");
    };
    let MessageBody::Text { text: text_b } = &msg_b.body else {
        panic!("expected text");
    };
    assert!(text_a.contains("child-msg"), "{text_a}");
    assert!(text_a.contains("child-brief"), "{text_a}");
    assert!(text_a.contains("child-transcript"), "{text_a}");
    assert!(
        text_a.contains("child-incarnation (incarnation 2)"),
        "{text_a}"
    );
    assert!(!text_a.contains("child-transfer"), "{text_a}");
    assert!(!text_a.contains("child-exec"), "{text_a}");
    assert!(text_b.contains("child-transfer"), "{text_b}");

    db.acknowledge_subagent_reminder(&msg_a.id, day13).unwrap();
    db.acknowledge_subagent_reminder(&msg_b.id, day13).unwrap();

    // Day 14: child-exec (idle since Day 7) and child-control (7d after Day 7 delivery) become eligible.
    let day14 = base + chrono::Duration::days(14);
    let round14 = db.scan_subagent_reminder_round(16, day14, true).unwrap();
    assert_eq!(round14.staged_outbox, 1);
    let pending14 = db.pending_subagent_reminders(None, 16).unwrap();
    let MessageBody::Text { text: text_14 } = &pending14[0].body else {
        panic!("expected text");
    };
    assert!(text_14.contains("child-exec"), "{text_14}");
    assert!(text_14.contains("child-control"), "{text_14}");
}

#[test]
fn pre_delivery_recheck_handles_post_scan_changes_busy_recovery_and_undelivered_quota() {
    let dir = tempdir().unwrap();
    let db = open_db_at(dir.path());
    let base = t0();
    seed_parent(&db, "parent-a");
    seed_parent(&db, "parent-b");
    seed_supervised_child(&db, "parent-a", "child-alpha", base);
    seed_supervised_child(&db, "parent-a", "child-beta", base);

    db.scan_subagent_reminder_round(16, base, true).unwrap();

    // Make parent-a busy at the moment Day 7 daily scan runs: outbox is staged,
    // delivery is deferred while busy, and weekly quota is NOT consumed yet.
    let mut parent_state = db.agent_states().latest("parent-a").unwrap().unwrap();
    parent_state.status = AgentStatus::AwakeRunning;
    db.agent_states().upsert_for_fixture(&parent_state).unwrap();

    let day7 = base + chrono::Duration::days(7);
    let round7 = db.scan_subagent_reminder_round(16, day7, true).unwrap();
    assert_eq!(round7.staged_outbox, 1);
    let msg = db
        .pending_subagent_reminders(None, 16)
        .unwrap()
        .pop()
        .unwrap();

    // While busy: deferred without settling.
    assert!(!db.subagent_reminder_is_current(&msg, day7).unwrap());
    assert_eq!(db.pending_subagent_reminders(None, 16).unwrap().len(), 1);

    // Parent recovers to idle, then BEFORE delivery child-alpha is transferred to parent-b.
    parent_state.status = AgentStatus::AwakeIdle;
    db.agent_states().upsert_for_fixture(&parent_state).unwrap();
    let check_time = day7 + chrono::Duration::minutes(5);
    transfer_supervision(&db, "child-alpha", "parent-b", check_time);

    // Pre-delivery recheck rejects stale batch and settles outbox so old supervisor A never receives it.
    assert!(!db.subagent_reminder_is_current(&msg, check_time).unwrap());
    assert!(db.pending_subagent_reminders(None, 16).unwrap().is_empty());

    // Because nothing was delivered, neither parent-a's daily quota nor child-beta's weekly quota
    // was consumed: next daily scan at Day 8 immediately reminds parent-a for child-beta only!
    let day8 = base + chrono::Duration::days(8);
    let round8 = db.scan_subagent_reminder_round(16, day8, true).unwrap();
    assert_eq!(round8.staged_outbox, 1);
    let msg8 = db
        .pending_subagent_reminders(None, 16)
        .unwrap()
        .pop()
        .unwrap();
    let MessageBody::Text { text } = &msg8.body else {
        panic!("expected text");
    };
    assert!(text.contains("child-beta"), "{text}");
    assert!(!text.contains("child-alpha"), "{text}");

    // Now test post-scan incarnation change before delivery.
    bump_incarnation(&db, "child-beta", day8 + chrono::Duration::minutes(1));
    assert!(!db
        .subagent_reminder_is_current(&msg8, day8 + chrono::Duration::minutes(2))
        .unwrap());
    assert!(db.pending_subagent_reminders(None, 16).unwrap().is_empty());
}

#[test]
fn legacy_short_window_pending_outbox_rejected_and_upgraded_on_recheck() {
    let dir = tempdir().unwrap();
    let db = open_db_at(dir.path());
    let base = t0();
    seed_parent(&db, "parent-a");
    seed_supervised_child(&db, "parent-a", "child-legacy", base);

    // Simulate a legacy DB upgraded right after old 600s grace staged a pending outbox
    // (with matching current evidence format and old 600s next_reminder_at).
    let fact = db
        .transaction(|tx| fact_tx(tx, "child-legacy"))
        .unwrap()
        .unwrap();
    let legacy_due = base + chrono::Duration::seconds(600);
    let legacy_msg = MessageEnvelope::new(
        "parent-a",
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "subagent_reclamation".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Background,
        MessageBody::Text {
            text: "legacy short-window reminder".into(),
        },
    );
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO subagent_cleanup_observations(
                child_agent_id, parent_agent_id, evidence, observed_since,
                next_reminder_at, blocker, orphaned, notice_id
             ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, 0, NULL)",
            params![
                "child-legacy",
                "parent-a",
                fact.evidence,
                timestamp(base),
                timestamp(legacy_due),
            ],
        )?;
        tx.execute(
            "INSERT INTO subagent_cleanup_outbox(
                parent_agent_id, message_id, created_at, state, message_json, candidates_json
             ) VALUES (?1, ?2, ?3, 'pending', ?4, ?5)",
            params![
                "parent-a",
                legacy_msg.id,
                timestamp(legacy_due),
                serde_json::to_string(&legacy_msg)?,
                serde_json::to_string(&vec![fact.clone()])?,
            ],
        )?;
        Ok(())
    })
    .unwrap();

    // At 15 minutes after observed_since (< 7 days), pre-delivery recheck rejects & settles
    // the legacy pending record and upgrades next_reminder_at to observed_since + 7 days.
    let after_upgrade = base + chrono::Duration::minutes(15);
    assert!(!db
        .subagent_reminder_is_current(&legacy_msg, after_upgrade)
        .unwrap());
    assert!(db.pending_subagent_reminders(None, 16).unwrap().is_empty());

    let upgraded_next: String = db
        .with_read(|conn| {
            conn.query_row(
                "SELECT next_reminder_at FROM subagent_cleanup_observations WHERE child_agent_id = 'child-legacy'",
                [],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })
        .unwrap();
    assert_eq!(upgraded_next, timestamp(base + chrono::Duration::days(7)));

    // Scanning on Day 1..Day 6 emits nothing; Day 7 emits the reminder.
    let day1 = base + chrono::Duration::days(1);
    assert_eq!(
        db.scan_subagent_reminder_round(16, day1, true)
            .unwrap()
            .staged_outbox,
        0
    );
    let day7 = base + chrono::Duration::days(7);
    assert_eq!(
        db.scan_subagent_reminder_round(16, day7, true)
            .unwrap()
            .staged_outbox,
        1
    );
    assert_eq!(db.pending_subagent_reminders(None, 16).unwrap().len(), 1);
}

#[test]
fn daily_scan_paginates_full_set_resumes_mid_round_and_handles_restarts_and_downtime() {
    let dir = tempdir().unwrap();
    let base = t0();
    {
        let db = open_db_at(dir.path());
        seed_parent(&db, "parent-a");
        for i in 0..7 {
            seed_supervised_child(&db, "parent-a", &format!("child-{i:02}"), base);
        }

        // Round 1 with page_limit = 3 (< 7): completes all 3 pages in the same round.
        let round1 = db.scan_subagent_reminder_round(3, base, true).unwrap();
        assert!(round1.ran);
        assert_eq!(round1.observed, 7);
        assert_eq!(round1.changed, 7);
        assert!(!round1.has_more);
        assert!(round1.cursor.is_none());
        assert_eq!(round1.next_due_at, Some(base + chrono::Duration::hours(24)));
    }

    // Frequent restarts within 24h must neither re-run completed round nor push out next_due_at.
    for hour in [1, 6, 12, 23] {
        let reopened = open_db_at(dir.path());
        let check = base + chrono::Duration::hours(hour);
        assert!(!reopened.subagent_reminder_scan_is_due(check).unwrap());
        let skipped = reopened
            .scan_subagent_reminder_round(3, check, true)
            .unwrap();
        assert!(!skipped.ran);
        assert_eq!(skipped.observed, 0);
        assert_eq!(
            reopened
                .subagent_reminder_scan_state()
                .unwrap()
                .unwrap()
                .next_due_at,
            base + chrono::Duration::hours(24),
            "restarting at +{hour}h must not delay next_due_at"
        );
    }

    // At +24h, start Round 2 and crash/restart mid-round after page 1.
    let day1 = base + chrono::Duration::hours(24);
    {
        let reopened = open_db_at(dir.path());
        assert!(reopened.subagent_reminder_scan_is_due(day1).unwrap());
        let page1 = reopened.scan_subagent_reminder_page(3, day1, true).unwrap();
        assert!(page1.ran);
        assert_eq!(page1.observed, 3);
        assert!(page1.has_more);
        assert_eq!(page1.cursor.as_deref(), Some("child-02"));
    }

    // Reopen 5 minutes later: must resume from child-02 (pages 2 & 3 = 4 remaining children).
    let resumed_at = day1 + chrono::Duration::minutes(5);
    {
        let reopened = open_db_at(dir.path());
        assert!(reopened.subagent_reminder_scan_is_due(resumed_at).unwrap());
        let page2 = reopened
            .scan_subagent_reminder_page(3, resumed_at, true)
            .unwrap();
        assert!(page2.ran);
        assert_eq!(page2.observed, 3);
        assert!(page2.has_more);
        assert_eq!(page2.cursor.as_deref(), Some("child-05"));

        let page3 = reopened
            .scan_subagent_reminder_page(3, resumed_at, true)
            .unwrap();
        assert!(page3.ran);
        assert_eq!(page3.observed, 1);
        assert!(!page3.has_more);
        assert!(page3.cursor.is_none());
        assert_eq!(
            page3.next_due_at,
            Some(resumed_at + chrono::Duration::hours(24))
        );

        // Immediately after completion, round must not re-run.
        assert!(!reopened.subagent_reminder_scan_is_due(resumed_at).unwrap());
    }

    // Multi-day downtime (miss 6 full days): waking at Day 7 runs exactly ONE catch-up round
    // covering all 7 children and scheduling the next round 24h later (no burst catch-up).
    let day7_after_downtime = base + chrono::Duration::days(7) + chrono::Duration::hours(2);
    {
        let reopened = open_db_at(dir.path());
        assert!(reopened
            .subagent_reminder_scan_is_due(day7_after_downtime)
            .unwrap());
        let catchup = reopened
            .scan_subagent_reminder_round(3, day7_after_downtime, true)
            .unwrap();
        assert!(catchup.ran);
        assert_eq!(catchup.observed, 7);
        assert_eq!(catchup.staged_outbox, 1);
        assert_eq!(
            catchup.next_due_at,
            Some(day7_after_downtime + chrono::Duration::hours(24))
        );

        // Immediate follow-up tick does NOT trigger a second catch-up round.
        let one_minute_later = day7_after_downtime + chrono::Duration::minutes(1);
        assert!(!reopened
            .subagent_reminder_scan_is_due(one_minute_later)
            .unwrap());
        let no_burst = reopened
            .scan_subagent_reminder_round(3, one_minute_later, true)
            .unwrap();
        assert!(!no_burst.ran);
    }
}
