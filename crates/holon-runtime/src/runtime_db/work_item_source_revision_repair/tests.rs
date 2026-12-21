use super::*;
use crate::domain::execution_protocol::{
    ExecutionProtocolState, WorkItemExecutionRecord, WorkItemExecutionState,
};
use crate::runtime_db::transitions::execution_protocol_repository::persist_state_tx;
use chrono::Utc;

fn runtime_db() -> Result<(tempfile::TempDir, RuntimeDb)> {
    let dir = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        dir.path().join("state/runtime.sqlite"),
        dir.path().join("state/runtime.lock"),
    )?;
    Ok((dir, db))
}

fn drifted_fixture(db: &RuntimeDb, work_item_id: &str, with_evidence: bool) -> Result<()> {
    let mut work = WorkItemRecord::new("agent-a", "drifted", WorkItemState::Open);
    work.id = work_item_id.to_string();
    db.work_items().insert_new(&work)?;
    let mut protocol = ExecutionProtocolState::empty("agent-a");
    protocol.work_items.insert(
        work.id.clone(),
        WorkItemExecutionRecord {
            source_revision: 1,
            state: WorkItemExecutionState::Waiting {
                generation: 1,
                wait: execution_protocol::WaitReference {
                    wait_id: "wait-drift-repair".into(),
                },
            },
        },
    );
    db.transaction(|tx| persist_state_tx(tx, &protocol))?;
    // Strand the durable revision ahead of the registration.
    let mut drifted = work.clone();
    drifted.revision = 2;
    drifted.updated_at = Utc::now();
    db.transaction(|tx| {
        tx.execute(
            "UPDATE work_items SET revision = ?1, payload_json = ?2 WHERE work_item_id = ?3",
            rusqlite::params![2, serde_json::to_string(&drifted)?, work.id],
        )?;
        if with_evidence {
            append_audit_event_tx(
                tx,
                Some("agent-a"),
                &AuditEvent::legacy(
                    "work_item_written",
                    serde_json::json!({
                        "work_item_id": work.id,
                        "revision": 2,
                    }),
                ),
            )?;
        }
        Ok(())
    })?;
    Ok(())
}

#[test]
fn an_open_conversation_attempt_blocks_unrelated_work_item_revision_repair() -> Result<()> {
    use crate::domain::execution_protocol::{
        AdmitExecution, AdmittedFences, ExecutionAttempt, ExecutionAttemptState, ExecutionBinding,
        ExecutionOrigin, ExecutionPriority, ExecutionProvenance, ExecutionSource,
        ExecutionSourceIdentity, ExecutionTrust,
    };

    let (_dir, db) = runtime_db()?;
    drifted_fixture(&db, "work-repairable", true)?;
    db.transaction(|tx| {
        let baseline = load_state_unchecked_tx(tx, "agent-a")?;
        let admitted = execution_protocol::admit_execution(
            &baseline,
            &AdmitExecution {
                attempt: ExecutionAttempt {
                    attempt_id: "attempt-a".into(),
                    agent_id: "agent-a".into(),
                    source_message_id: Some("message-a".into()),
                    input_projection: None,
                    source: ExecutionSource {
                        identity: ExecutionSourceIdentity::QueueMessage {
                            message_id: "message-a".into(),
                        },
                        generation: 1,
                    },
                    binding: ExecutionBinding::Conversation {
                        interaction_id: "interaction-a".into(),
                    },
                    provenance: ExecutionProvenance {
                        origin: ExecutionOrigin::System,
                        trust: ExecutionTrust::RuntimeInstruction,
                        priority: ExecutionPriority::Normal,
                        correlation_id: None,
                        causation_id: None,
                    },
                    admitted_fences: AdmittedFences {
                        source_revision: 1,
                        work_item_source_revision: None,
                        work_item_generation: None,
                        rejoin: None,
                        agent_control_revision: 1,
                        host_registry_revision: 1,
                    },
                    state: ExecutionAttemptState::Open,
                    run_id: None,
                    turn_id: None,
                    recovery_of_attempt_id: None,
                    terminal_outcome_id: None,
                    admitted_at: "2026-08-01T00:00:00Z".into(),
                    terminal_at: None,
                },
            },
        )
        .map_err(anyhow::Error::msg)?;
        persist_state_tx(tx, &admitted.state)
    })?;

    let audit = db.transaction(|tx| audit_tx(tx, Some("agent-a"), Some("work-repairable")))?;
    assert_eq!(audit.entries[0].verdict, "blocked_in_flight");
    let applied = db.apply_work_item_source_revision_repair("agent-a", "work-repairable", None)?;
    assert_eq!(applied.repaired, 0);
    assert_eq!(applied.entries[0].verdict, "blocked_in_flight");
    db.transaction(|tx| {
        let state = load_state_unchecked_tx(tx, "agent-a")?;
        assert_eq!(state.work_items["work-repairable"].source_revision, 1);
        assert_eq!(state.open_attempt().unwrap().attempt_id, "attempt-a");
        Ok(())
    })?;
    Ok(())
}

#[test]
fn audit_reports_evidence_gaps_and_apply_is_fenced_and_idempotent() -> Result<()> {
    let (dir, db) = runtime_db()?;
    drifted_fixture(&db, "work-repairable", true)?;
    drifted_fixture(&db, "work-missing-evidence", false)?;
    let report = db.transaction(|tx| audit_tx(tx, None, None))?;
    assert_eq!(report.entries.len(), 2);
    let repairable = report
        .entries
        .iter()
        .find(|entry| entry.work_item_id == "work-repairable")
        .unwrap();
    assert_eq!(repairable.verdict, "repairable");
    assert!(repairable.missing_revision_evidence.is_empty());
    let blocked = report
        .entries
        .iter()
        .find(|entry| entry.work_item_id == "work-missing-evidence")
        .unwrap();
    assert_eq!(blocked.verdict, "blocked_missing_evidence");
    assert_eq!(blocked.missing_revision_evidence, vec![2]);

    let applied = db.apply_work_item_source_revision_repair("agent-a", "work-repairable", None)?;
    assert_eq!(applied.repaired, 1);
    let state = db
        .transitions()
        .load_execution_protocol_state_if_initialized("agent-a")?
        .unwrap();
    assert_eq!(state.work_items["work-repairable"].source_revision, 2);
    // The waiting registration state and generation are preserved.
    assert!(matches!(
        state.work_items["work-repairable"].state,
        WorkItemExecutionState::Waiting { generation: 1, .. }
    ));
    // Re-applying is a consistent no-op.
    let repeated = db.apply_work_item_source_revision_repair("agent-a", "work-repairable", None)?;
    assert_eq!(repeated.repaired, 0);
    assert!(repeated.entries[0].already_consistent);
    // Evidence-less drift stays blocked.
    let blocked_apply =
        db.apply_work_item_source_revision_repair("agent-a", "work-missing-evidence", None)?;
    assert_eq!(blocked_apply.repaired, 0);
    assert_eq!(blocked_apply.entries[0].verdict, "blocked_missing_evidence");

    // The repair survives a database reopen.
    drop(db);
    let reopened = RuntimeDb::open_and_migrate(
        dir.path().join("state/runtime.sqlite"),
        dir.path().join("state/runtime.lock"),
    )?;
    let state = reopened
        .transitions()
        .load_execution_protocol_state_if_initialized("agent-a")?
        .unwrap();
    assert_eq!(state.work_items["work-repairable"].source_revision, 2);
    Ok(())
}

fn repair_backups(dir: &tempfile::TempDir) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(dir.path().join("state"))
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.path())
                .filter(|path| {
                    path.extension().is_some_and(|ext| ext == "bak")
                        && path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| name.contains("work-item-source-revision"))
                })
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn batch_apply_repairs_all_with_one_shared_backup_and_is_idempotent() -> Result<()> {
    let (dir, db) = runtime_db()?;
    for id in ["batch-1", "batch-2", "batch-3"] {
        drifted_fixture(&db, id, true)?;
    }
    drifted_fixture(&db, "batch-blocked", false)?;
    let report = db.apply_work_item_source_revision_repair_batch(None, false)?;
    assert_eq!(report.repairable, 3);
    assert_eq!(report.repaired, 3);
    let backup = report.backup_path.as_ref().expect("one shared backup");
    assert!(backup.is_file());
    assert_eq!(repair_backups(&dir).len(), 1);
    // The shared backup is a complete, openable database.
    let integrity: String =
        rusqlite::Connection::open(backup)?
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    assert_eq!(integrity, "ok");
    // Evidence gaps stay blocked instead of being forced through.
    assert!(report
        .entries
        .iter()
        .any(|entry| entry.work_item_id == "batch-blocked"
            && entry.verdict == "blocked_missing_evidence"));
    // Re-running re-audits: nothing repairable, so no second backup.
    let repeated = db.apply_work_item_source_revision_repair_batch(None, false)?;
    assert_eq!(repeated.repaired, 0);
    assert!(repeated.backup_path.is_none());
    assert_eq!(repair_backups(&dir).len(), 1);
    Ok(())
}

#[test]
fn batch_apply_without_repairable_entries_creates_no_backup() -> Result<()> {
    let (dir, db) = runtime_db()?;
    drifted_fixture(&db, "batch-blocked", false)?;
    let report = db.apply_work_item_source_revision_repair_batch(None, false)?;
    assert_eq!(report.repairable, 0);
    assert_eq!(report.repaired, 0);
    assert!(report.backup_path.is_none());
    assert_eq!(repair_backups(&dir).len(), 0);
    Ok(())
}

#[test]
fn batch_apply_respects_agent_filter() -> Result<()> {
    let (dir, db) = runtime_db()?;
    drifted_fixture(&db, "batch-1", true)?;
    let report = db.apply_work_item_source_revision_repair_batch(Some("agent-b"), false)?;
    assert_eq!(report.scanned_registrations, 0);
    assert_eq!(report.repairable, 0);
    assert!(report.backup_path.is_none());
    assert_eq!(repair_backups(&dir).len(), 0);
    let report = db.apply_work_item_source_revision_repair_batch(Some("agent-a"), false)?;
    assert_eq!(report.repaired, 1);
    assert_eq!(repair_backups(&dir).len(), 1);
    Ok(())
}

#[test]
fn batch_apply_no_backup_flag_repairs_without_artifact() -> Result<()> {
    let (dir, db) = runtime_db()?;
    drifted_fixture(&db, "batch-1", true)?;
    let report = db.apply_work_item_source_revision_repair_batch(None, true)?;
    assert_eq!(report.repaired, 1);
    assert!(report.backup_path.is_none());
    assert_eq!(repair_backups(&dir).len(), 0);
    Ok(())
}

#[test]
fn batch_apply_backup_failure_leaves_repairs_unapplied() -> Result<()> {
    let (dir, db) = runtime_db()?;
    drifted_fixture(&db, "batch-1", true)?;
    drifted_fixture(&db, "batch-2", true)?;
    let _guard = holon_storage::maintenance::test_hooks::install(
        holon_storage::maintenance::test_hooks::Faults {
            vacuum_failure: Some(std::io::Error::new(
                std::io::ErrorKind::Other,
                "injected vacuum failure",
            )),
            ..Default::default()
        },
    );
    let result = db.apply_work_item_source_revision_repair_batch(None, false);
    drop(_guard);
    assert!(result.is_err());
    // Zero business writes: both entries stay repairable and no backup
    // artifact survives.
    assert_eq!(repair_backups(&dir).len(), 0);
    let audit = db.transaction(|tx| audit_tx(tx, None, None))?;
    assert_eq!(
        audit
            .entries
            .iter()
            .filter(|entry| entry.verdict == "repairable")
            .count(),
        2
    );
    Ok(())
}

#[test]
fn repair_plan_stops_at_first_failure_and_reports_remainder() -> Result<()> {
    let plan = vec![
        ("agent-a".to_string(), "work-1".to_string()),
        ("agent-a".to_string(), "work-2".to_string()),
        ("agent-b".to_string(), "work-3".to_string()),
    ];
    let mut calls = 0;
    let outcome = execute_repair_plan(&plan, |agent, work| {
        calls += 1;
        match calls {
            1 => Ok(1),
            2 => Err(anyhow!("injected apply failure for {agent}/{work}")),
            _ => Ok(1),
        }
    });
    assert_eq!(outcome.repaired, 1);
    let failed = outcome.failed.expect("failure recorded");
    assert_eq!(failed.work_item_id, "work-2");
    assert!(failed.error.contains("injected apply failure"));
    assert_eq!(
        outcome
            .untried
            .iter()
            .map(|entry| entry.work_item_id.as_str())
            .collect::<Vec<_>>(),
        vec!["work-3"]
    );
    Ok(())
}
