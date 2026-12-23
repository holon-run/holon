use super::*;
use crate::types::{
    AuthorityClass, ToolExecutionRecord, ToolExecutionStatus, TranscriptEntry, TranscriptEntryKind,
    TurnRecord,
};
use tempfile::TempDir;

fn runtime_db() -> Result<(TempDir, RuntimeDb)> {
    let directory = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        directory.path().join("state/runtime.sqlite"),
        directory.path().join("state/runtime.lock"),
    )?;
    Ok((directory, db))
}

fn policy() -> RuntimeDbRetentionPolicy {
    RuntimeDbRetentionPolicy {
        enabled: true,
        audit_events_days: 30,
        transcript_entries_days: 30,
        tool_executions_days: 30,
        audit_events_min_rows_per_scope: holon_domain::MAX_EVENT_STREAM_WINDOW,
        transcript_entries_min_rows: 1,
        tool_executions_min_rows: 1,
        usage_attempts_days: 30,
        usage_attempts_min_rows: 1,
        interval_hours: 1,
        incremental_vacuum_pages: 1,
    }
}

fn tool(id: &str, turn_id: Option<&str>, created_at: DateTime<Utc>) -> ToolExecutionRecord {
    ToolExecutionRecord {
        id: id.into(),
        agent_id: "agent-a".into(),
        work_item_id: None,
        turn_index: 1,
        turn_id: turn_id.map(ToString::to_string),
        tool_name: "test_tool".into(),
        created_at,
        completed_at: Some(created_at),
        duration_ms: 1,
        authority_class: AuthorityClass::RuntimeInstruction,
        status: ToolExecutionStatus::Success,
        input: serde_json::json!({}),
        output: serde_json::json!({"ok": true}),
        summary: id.into(),
        call_binding: None,
        invocation_surface: None,
    }
}

fn usage_attempt(
    id: &str,
    started_at: DateTime<Utc>,
    uncached_input_tokens: Option<u64>,
) -> crate::runtime_db::usage::UsageAttemptRecord {
    crate::runtime_db::usage::UsageAttemptRecord {
        attempt_id: id.into(),
        agent_id: "agent-a".into(),
        turn_id: Some("turn-a".into()),
        work_item_id: None,
        task_id: None,
        round_index: Some(0),
        attempt_index: 1,
        started_at,
        provider: "opencode-go".into(),
        endpoint: "default".into(),
        model_id: "kimi-k2".into(),
        model_ref: "opencode-go@default/kimi-k2".into(),
        transport: Some("openai_chat".into()),
        service_tier: None,
        outcome: crate::runtime_db::usage::UsageAttemptOutcome::Success,
        failure_category: None,
        token_usage: uncached_input_tokens.map(|tokens| {
            crate::runtime_db::usage::UsageTokenCounts {
                uncached_input_tokens: tokens,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                output_tokens: 1,
                reasoning_tokens: None,
            }
        }),
        trace_id: None,
        span_id: None,
    }
}

#[test]
fn usage_attempt_retention_honors_age_window_and_row_floor() -> Result<()> {
    let (_directory, db) = runtime_db()?;
    let now = Utc::now();
    db.append_usage_attempts(&[
        usage_attempt("old-a", now - Duration::days(60), Some(10)),
        usage_attempt("old-b", now - Duration::days(60), None),
        usage_attempt("new-a", now - Duration::days(1), Some(5)),
    ])?;

    let mut disabled = policy();
    disabled.enabled = false;
    let report = db.run_retention_pass(disabled, now)?;
    assert_eq!(report.usage_attempts.observed_rows, 3);
    assert_eq!(report.usage_attempts.deleted_rows, 0);
    assert_eq!(db.usage_attempt_count(None)?, 3);

    let enabled = policy();
    let report = db.run_retention_pass(enabled.clone(), now)?;
    assert_eq!(report.usage_attempts.candidate_rows, 2);
    assert_eq!(report.usage_attempts.deleted_rows, 2);
    assert_eq!(db.usage_attempt_count(None)?, 1);

    // The row floor keeps older rows even when the age window would delete
    // them, so a configured minimum cannot be eaten by one long window.
    db.append_usage_attempts(&[
        usage_attempt("old-c", now - Duration::days(60), None),
        usage_attempt("old-d", now - Duration::days(60), None),
    ])?;
    let mut floored = enabled;
    floored.usage_attempts_min_rows = 3;
    let report = db.run_retention_pass(floored, now)?;
    assert!(report.usage_attempts.skipped_below_minimum_rows);
    assert_eq!(report.usage_attempts.deleted_rows, 0);
    assert_eq!(db.usage_attempt_count(None)?, 3);
    Ok(())
}

#[test]
fn disabled_retention_reports_candidates_without_deleting() -> Result<()> {
    let (_directory, db) = runtime_db()?;
    let now = Utc::now();
    for id in ["transcript-old-a", "transcript-old-b"] {
        let mut entry = TranscriptEntry::new(
            "agent-a",
            TranscriptEntryKind::IncomingMessage,
            None,
            None,
            serde_json::json!({"text": id}),
        );
        entry.id = id.into();
        entry.created_at = now - Duration::days(60);
        db.transcript_entries().append(&entry)?;
    }
    let mut disabled = policy();
    disabled.enabled = false;

    let report = db.run_retention_pass(disabled, now)?;

    assert!(report.dry_run);
    assert!(!report.enabled);
    assert_eq!(report.transcript_entries.candidate_rows, 2);
    assert_eq!(report.transcript_entries.planned_delete_rows, 1);
    assert_eq!(report.transcript_entries.deleted_rows, 0);
    assert!(db
        .transcript_entries()
        .by_id(None, "transcript-old-a")?
        .is_some());
    assert!(db
        .transcript_entries()
        .by_id(None, "transcript-old-b")?
        .is_some());
    Ok(())
}

#[test]
fn transcript_retention_requires_age_and_excess_rows() -> Result<()> {
    let (_directory, db) = runtime_db()?;
    let now = Utc::now();
    let mut old = TranscriptEntry::new(
        "agent-a",
        TranscriptEntryKind::IncomingMessage,
        None,
        None,
        serde_json::json!({"text": "old"}),
    );
    old.id = "transcript-old".into();
    old.created_at = now - Duration::days(60);
    let mut recent = TranscriptEntry::new(
        "agent-a",
        TranscriptEntryKind::IncomingMessage,
        None,
        None,
        serde_json::json!({"text": "recent"}),
    );
    recent.id = "transcript-recent".into();
    recent.created_at = now;
    db.transcript_entries().append(&old)?;
    db.transcript_entries().append(&recent)?;

    let report = db.run_retention_pass(policy(), now)?;
    assert_eq!(report.transcript_entries.candidate_rows, 1);
    assert_eq!(report.transcript_entries.deleted_rows, 1);
    assert!(db
        .transcript_entries()
        .by_id(None, "transcript-old")?
        .is_none());
    assert!(db
        .transcript_entries()
        .by_id(None, "transcript-recent")?
        .is_some());

    let second = db.run_retention_pass(policy(), now)?;
    assert!(second.transcript_entries.skipped_below_minimum_rows);
    Ok(())
}

#[test]
fn transcript_retention_preserves_the_original_optional_turn_relation() -> Result<()> {
    let (_directory, db) = runtime_db()?;
    let now = Utc::now();
    for (id, turn, old) in [
        ("related", Some("historical-turn"), true),
        ("unrelated", None, true),
        ("recent", None, false),
    ] {
        let mut entry = TranscriptEntry::new(
            "agent-a",
            TranscriptEntryKind::AssistantRound,
            None,
            None,
            serde_json::json!({"text":"not retained in the tombstone"}),
        );
        entry.id = id.into();
        entry.created_at = if old { now - Duration::days(60) } else { now };
        db.transcript_entries().append(&entry)?;
        db.connection()?.execute(
            "UPDATE transcript_entries SET turn_id=?2,identity_incarnation=1,
                 input_evidence_revision=3 WHERE evidence_id=?1",
            params![id, turn],
        )?;
    }

    assert_eq!(
        db.commit_retention_pass(policy(), now)?
            .report
            .transcript_entries
            .deleted_rows,
        2
    );
    db.with_read(|connection| {
        let tombstones = connection
            .prepare(
                "SELECT record_id,prune_revision,related_turn_id
                 FROM input_evidence_prune_tombstones
                 WHERE agent_id='agent-a' AND identity_incarnation=1 AND family='transcript'
                 ORDER BY record_id",
            )?
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, u64>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(
            tombstones,
            [
                ("related".into(), 4, Some("historical-turn".into())),
                ("unrelated".into(), 4, None),
            ]
        );
        Ok(())
    })
}

#[test]
fn audit_retention_deletes_only_the_prefix_outside_floor() -> Result<()> {
    let (_directory, db) = runtime_db()?;
    let now = Utc::now();
    let old = timestamp(now - Duration::days(60));
    db.transaction(|tx| {
        use crate::types::{
            AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility,
        };
        let owner = AgentIdentityRecord::new(
            "agent-a",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        crate::runtime_db::evidence::upsert_agent_identity_tx(tx, &owner)?;
        tx.execute_batch(
            "DROP TABLE IF EXISTS current_read_qualification; DROP TABLE IF EXISTS current_read_revisions;",
        )?;
        for sequence in 1..=515_i64 {
            tx.execute(
                "INSERT INTO audit_events (
                   audit_event_id, event_seq, agent_id, kind, created_at, data_json,
                   identity_incarnation, current_read_revision
                 ) VALUES (?1, ?2, 'agent-a', 'test', ?3, '{}', 1, ?2)",
                params![format!("audit-{sequence}"), sequence, old],
            )?;
        }
        tx.execute(
            "INSERT INTO runtime_sequences (domain, scope_key, last_value)
             VALUES ('audit_event', 'agent:agent-a', 515)",
            [],
        )?;
        tx.execute("UPDATE audit_events SET identity_incarnation=2 WHERE event_seq=1", [])?;
        assert!(delete_audit_prefix(tx, Some("agent-a"), 4, 3).is_err());
        assert!(crate::runtime_db::current_read_writes::record_queue_entry_pruning(
            tx, "agent-a", 2, "foreign",
        ).is_err());
        assert_eq!(
            tx.query_row("SELECT COUNT(*) FROM current_read_prune_tombstones", [], |row| row.get::<_, i64>(0))?,
            0
        );
        tx.execute("UPDATE audit_events SET identity_incarnation=1 WHERE event_seq=1", [])?;
        Ok(())
    })?;

    let committed = db.commit_retention_pass(policy(), now)?;
    assert_eq!(
        committed.audit_watermarks,
        vec![CommittedAuditRetentionWatermark {
            scope_key: "agent:agent-a".into(),
            oldest_retained_seq: 4,
        }]
    );
    assert!(committed.removed_transcript_entries.is_empty());
    assert!(committed.removed_tool_executions.is_empty());
    let report = db.complete_retention_maintenance(committed.report)?;
    assert_eq!(report.audit_events.candidate_rows, 3);
    assert_eq!(report.audit_events.deleted_rows, 3);
    let connection = db.connection()?;
    let sequences = connection
        .prepare(
            "SELECT event_seq FROM audit_events
             WHERE agent_id = 'agent-a' ORDER BY event_seq",
        )?
        .query_map([], |row| row.get::<_, i64>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    assert_eq!(sequences.len(), holon_domain::MAX_EVENT_STREAM_WINDOW);
    assert_eq!(sequences.first().copied(), Some(4));
    assert_eq!(sequences.last().copied(), Some(515));
    let window = db.agent_event_recovery_window(Some("agent-a"))?;
    assert_eq!(window.event_head_seq, 515);
    assert_eq!(window.oldest_retained_seq, 4);
    let scope = InputEvidenceScope {
        agent_id: "agent-a".into(),
        identity_incarnation: 1,
    };
    db.transaction(|tx| {
        assert_eq!(
            super::super::current_read_writes::current_revision(tx, &scope)?,
            516
        );
        assert_eq!(
            tx.query_row(
                "SELECT COUNT(*) FROM current_read_prune_tombstones
                 WHERE agent_id='agent-a'
                   AND family='event' AND prune_revision=516",
                [],
                |row| row.get::<_, usize>(0),
            )?,
            3
        );
        let mut replay = crate::types::AuditEvent::legacy("test", serde_json::json!({}));
        replay.id = "audit-1".into();
        let error = super::super::evidence::append_audit_event_tx(tx, Some("agent-a"), &replay)
            .unwrap_err();
        assert!(error
            .to_string()
            .contains("Current Event address was pruned"));
        Ok(())
    })?;
    Ok(())
}

#[test]
fn audit_retention_watermark_stays_monotonic_after_full_prefix_and_stale_row_deletion() -> Result<()>
{
    let (_directory, db) = runtime_db()?;
    db.transaction(|tx| {
        for sequence in 1..=6_i64 {
            tx.execute(
                "INSERT INTO audit_events (
                   audit_event_id, event_seq, agent_id, kind, created_at, data_json
                 ) VALUES (?1, ?2, 'agent-a', 'test', ?3, '{}')",
                params![format!("audit-{sequence}"), sequence, timestamp(Utc::now())],
            )?;
        }
        tx.execute(
            "INSERT INTO runtime_sequences (domain, scope_key, last_value)
             VALUES ('audit_event', 'agent:agent-a', 6)",
            [],
        )?;

        assert_eq!(delete_audit_prefix(tx, Some("agent-a"), 7, 2)?, 2);
        let first_floor: i64 = tx.query_row(
            "SELECT oldest_retained_seq FROM audit_event_retention_watermarks
             WHERE scope_key = 'agent:agent-a'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(first_floor, 3);

        assert_eq!(delete_audit_prefix(tx, Some("agent-a"), 7, 100)?, 4);
        tx.execute(
            "INSERT INTO audit_events (
               audit_event_id, event_seq, agent_id, kind, created_at, data_json
             ) VALUES ('audit-old-out-of-band', 2, 'agent-a', 'test', ?1, '{}')",
            [timestamp(Utc::now())],
        )?;
        assert_eq!(delete_audit_prefix(tx, Some("agent-a"), 7, 100)?, 1);
        Ok(())
    })?;

    let connection = db.connection()?;
    let remaining: i64 = connection.query_row(
        "SELECT COUNT(*) FROM audit_events WHERE agent_id = 'agent-a'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(remaining, 0);
    let window = db.agent_event_recovery_window(Some("agent-a"))?;
    assert_eq!(window.event_head_seq, 6);
    assert_eq!(window.oldest_retained_seq, 7);
    Ok(())
}

#[test]
fn new_database_uses_incremental_auto_vacuum() -> Result<()> {
    let (_directory, db) = runtime_db()?;
    assert_eq!(
        db.connection()?
            .pragma_query_value(None, "auto_vacuum", |row| row.get::<_, u32>(0))?,
        2
    );
    Ok(())
}

#[test]
fn offline_compact_fails_while_maintenance_lock_is_held() -> Result<()> {
    let (directory, _db) = runtime_db()?;
    let db_path = directory.path().join("state/runtime.sqlite");
    let migration_lock = directory.path().join("state/runtime.lock");
    let maintenance_lock = directory.path().join("state/runtime-maintenance.lock");
    let _held = RuntimeDbLock::lock(&maintenance_lock)?;
    let error = RuntimeDb::compact_offline(&db_path, &migration_lock, &maintenance_lock)
        .expect_err("compact must fail while daemon maintenance lock is held");
    assert!(error.to_string().contains("daemon to be stopped"));
    Ok(())
}

#[test]
fn retention_commit_returns_scoped_removals_before_maintenance() -> Result<()> {
    let (_directory, db) = runtime_db()?;
    let now = Utc::now();
    for (id, agent_id, old) in [
        ("old-a", "agent-a", true),
        ("old-b", "agent-b", true),
        ("recent-b", "agent-b", false),
    ] {
        let mut entry = TranscriptEntry::new(
            agent_id,
            TranscriptEntryKind::IncomingMessage,
            None,
            None,
            serde_json::json!({}),
        );
        entry.id = id.into();
        entry.created_at = if old { now - Duration::days(60) } else { now };
        db.transcript_entries().append(&entry)?;
    }
    let active_turn = TurnRecord::new("agent-a", "turn-active", 1);
    db.turn_records().upsert(&active_turn)?;
    let old = now - Duration::days(60);
    db.evidence()
        .append_tool_execution(&tool("protected", Some("turn-active"), old))?;
    db.evidence()
        .append_tool_execution(&tool("removed", None, old))?;
    let committed = db.commit_retention_pass(policy(), now)?;
    assert_eq!(
        committed.removed_transcript_entries,
        vec![
            RetainedEvidenceRemoval {
                agent_id: "agent-a".into(),
                evidence_id: "old-a".into(),
                turn_id: None
            },
            RetainedEvidenceRemoval {
                agent_id: "agent-b".into(),
                evidence_id: "old-b".into(),
                turn_id: None
            },
        ]
    );
    assert_eq!(
        committed.removed_tool_executions,
        vec![RetainedEvidenceRemoval {
            agent_id: "agent-a".into(),
            evidence_id: "removed".into(),
            turn_id: None,
        }]
    );
    assert_eq!(committed.report.transcript_entries.deleted_rows, 2);
    assert_eq!(committed.report.tool_executions.deleted_rows, 1);
    assert!(!committed.report.incremental_vacuum_ran);
    assert!(db
        .transcript_entries()
        .by_id(Some("agent-a"), "old-a")?
        .is_none());
    assert!(db
        .evidence()
        .tool_execution_by_id("agent-a", "protected")?
        .is_some());
    // The SQL result already exists even when later diagnostic persistence fails.
    db.connection()?.execute_batch(
        "CREATE TRIGGER fail_retention_report BEFORE INSERT ON runtime_metadata
         BEGIN SELECT RAISE(ABORT, 'diagnostic failure'); END;",
    )?;
    assert!(db.complete_retention_maintenance(committed.report).is_err());
    assert!(db
        .transcript_entries()
        .by_id(Some("agent-b"), "old-b")?
        .is_none());
    Ok(())
}

#[test]
fn retention_commit_reports_no_removal_or_tombstone_when_sql_retains_tool() -> Result<()> {
    let (_directory, db) = runtime_db()?;
    let now = Utc::now();
    db.evidence()
        .append_tool_execution(&tool("old", None, now - Duration::days(60)))?;
    db.evidence()
        .append_tool_execution(&tool("recent", None, now))?;
    db.connection()?.execute_batch(
        "CREATE TRIGGER retain_tool BEFORE DELETE ON tool_executions
         BEGIN SELECT RAISE(IGNORE); END;",
    )?;
    let committed = db.commit_retention_pass(policy(), now)?;
    assert_eq!(committed.report.tool_executions.planned_delete_rows, 1);
    assert_eq!(committed.report.tool_executions.deleted_rows, 0);
    assert!(committed.removed_tool_executions.is_empty());
    assert!(db
        .evidence()
        .tool_execution_by_id("agent-a", "old")?
        .is_some());
    let tombstones: u64 = db.connection()?.query_row(
        "SELECT COUNT(*) FROM runtime_index_outbox WHERE operation = 'delete'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(tombstones, 0);
    let mut disabled = policy();
    disabled.enabled = false;
    let dry = db.commit_retention_pass(disabled, now)?;
    assert!(dry.report.dry_run);
    assert!(dry.removed_tool_executions.is_empty());
    assert!(dry.audit_watermarks.is_empty());
    Ok(())
}
