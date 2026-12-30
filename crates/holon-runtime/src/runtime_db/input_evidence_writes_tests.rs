use super::*;
#[cfg(holon_lib_test_shard = "b")]
use crate::runtime_db::tracing_test_support::run_tracing_test_in_child;
use crate::{
    runtime::resident_input_evidence::{InputEvidenceFamily as Family, InputEvidenceKey as Key},
    runtime_db::{
        evidence::{upsert_agent_identity_tx, upsert_agent_state_tx},
        input_evidence_snapshot::{capture_input_evidence_upgrade_tx, INPUT_EVIDENCE_SCHEMA},
        RuntimeDb, RuntimeDbRetentionPolicy,
    },
    types::{
        AgentKind, AgentOwnership, AgentProfilePreset, AgentState, AgentVisibility, AuthorityClass,
        MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority, TranscriptEntry,
        TranscriptEntryKind, TurnRecord,
    },
};
use chrono::{Duration, Utc};

struct Fixture {
    _dir: tempfile::TempDir,
    db: RuntimeDb,
    scope: InputEvidenceScope,
}
impl Fixture {
    fn new() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            dir.path().join("runtime.sqlite"),
            dir.path().join("runtime.lock"),
        )?;
        let scope = InputEvidenceScope {
            agent_id: "agent-a".into(),
            identity_incarnation: 1,
        };
        db.transaction(|tx| {
            tx.execute_batch(INPUT_EVIDENCE_SCHEMA)?;
            capture_input_evidence_upgrade_tx(tx, Utc::now())?;
            upsert_agent_identity_tx(
                tx,
                &crate::types::AgentIdentityRecord::new(
                    "agent-a",
                    AgentKind::Named,
                    AgentVisibility::Public,
                    AgentOwnership::SelfOwned,
                    AgentProfilePreset::PublicNamed,
                    None,
                    None,
                ),
            )?;
            upsert_agent_state_tx(tx, &AgentState::new("agent-a"))
        })?;
        Ok(Self {
            _dir: dir,
            db,
            scope,
        })
    }
    fn message(&self, id: &str) -> MessageEnvelope {
        let mut m = MessageEnvelope::new(
            "agent-a",
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text { text: id.into() },
        );
        m.id = id.into();
        m
    }
    fn qualified_rows(&self, incarnation: u64) -> Result<i64> {
        let connection = self.db.connection()?;
        [
            "messages",
            "turn_records",
            "tool_executions",
            "briefs",
            "transcript_entries",
        ]
        .into_iter()
        .try_fold(0, |count, table| {
            let rows: i64 = connection.query_row(
                &format!(
                    "SELECT COUNT(*) FROM {table}
                     WHERE agent_id=?1 AND identity_incarnation=?2 AND input_evidence_revision>0"
                ),
                rusqlite::params![self.scope.agent_id, incarnation],
                |row| row.get(0),
            )?;
            Ok(count + rows)
        })
    }

    fn revision(&self, key: &Key) -> Result<Option<u64>> {
        super::super::input_evidence_snapshot::canonical_input::revision_on(
            &self.db.connection()?,
            &self.scope,
            key,
        )
    }

    fn prune_revision(&self, key: &Key) -> Result<Option<u64>> {
        super::super::input_evidence_snapshot::canonical_input::prune_revision_on(
            &self.db.connection()?,
            &self.scope,
            key,
        )
    }
}

#[cfg(holon_lib_test_shard = "b")]
fn assert_context(operation: &str, table: &str, write: impl FnOnce() -> Result<()>) -> Result<()> {
    let log = tempfile::NamedTempFile::new()?;
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(log.reopen()?)
        .finish();
    tracing::subscriber::with_default(subscriber, write)?;
    let logs = std::fs::read_to_string(log.path())?;
    // Emitted by the storage writer after queue admission and a successful commit.
    let commits: Vec<_> = logs
        .lines()
        .filter(|line| line.contains("runtime db write committed"))
        .collect();
    assert_eq!(commits.len(), 1, "{operation}: {logs}");
    assert!(
        commits[0].contains(&format!("operation=\"{operation}\""))
            && commits[0].contains(&format!("table=\"{table}\"")),
        "expected {operation} on {table}: {}",
        commits[0]
    );
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn repository_writes_submit_explicit_queue_context() -> Result<()> {
    use crate::{
        runtime_db::{RuntimeIndexChange, RuntimeIndexOperation},
        types::{
            TaskKind, TaskRecord, TaskStatus, ToolExecutionRecord, ToolExecutionStatus,
            WorkItemRecord, WorkItemState,
        },
    };

    if run_tracing_test_in_child()? {
        return Ok(());
    }

    let f = Fixture::new()?;
    let db = &f.db;
    let agent_id = &f.scope.agent_id;
    let now = Utc::now();
    let change = |kind: &str, id: &str| RuntimeIndexChange {
        agent_id: agent_id.clone(),
        source_kind: kind.into(),
        source_id: id.into(),
        source_ref: format!("{kind}:{id}"),
        operation: RuntimeIndexOperation::Upsert,
        source_updated_at: Some(now),
        reason: "fixture".into(),
    };

    let mut work = WorkItemRecord::new(agent_id, "ordinary", WorkItemState::Open);
    let mut indexed_work = WorkItemRecord::new(agent_id, "indexed", WorkItemState::Open);
    let work_change = change("work_item", &indexed_work.id);
    assert_context("work_items.insert_new", "work_items", || {
        assert!(db.work_items().insert_new(&work)?);
        Ok(())
    })?;
    assert_context("work_items.insert_new", "work_items", || {
        assert!(db
            .work_items()
            .insert_new_with_index_changes(&indexed_work, std::slice::from_ref(&work_change),)?);
        Ok(())
    })?;
    for record in [&mut work, &mut indexed_work] {
        record.revision += 1;
        record.updated_at += Duration::seconds(1);
    }
    assert_context("work_items.update_expected", "work_items", || {
        assert!(db.work_items().update_expected(&work, 1)?);
        Ok(())
    })?;
    assert_context("work_items.update_expected", "work_items", || {
        assert!(db.work_items().update_expected_with_index_changes(
            &indexed_work,
            1,
            &[work_change],
        )?);
        Ok(())
    })?;

    let mut task = TaskRecord {
        id: "ordinary-task".into(),
        agent_id: agent_id.clone(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: None,
        recovery: None,
    };
    assert_context("tasks.upsert", "tasks", || db.tasks().upsert(&task))?;
    task.id = "indexed-task".into();
    assert_context("tasks.upsert", "tasks", || {
        db.tasks()
            .upsert_with_index_changes(&task, &[RuntimeIndexChange::for_task(&task)])
    })?;

    let timer = timer_fire_fixture(&f, "ordinary-wake")?;
    assert_context("timers.fire_with_wait", "timers", || {
        let fired = db.timers().fire(&timer)?;
        assert!(fired.advanced && fired.wake_created);
        Ok(())
    })?;
    let scoped_timer = timer_fire_fixture(&f, "scoped-wake")?;
    assert_context("timers.fire_with_wait", "timers", || {
        let ack = db.timers().fire_with_wait_in_scope(
            &f.scope,
            &scoped_timer,
            &timer_work_tests::work_request(),
            &timer_work_tests::budget_ledger()?,
            None,
        )?;
        assert!(ack.record.advanced && ack.record.wake_created);
        Ok(())
    })?;

    let mut tool = ToolExecutionRecord {
        id: "ordinary-tool".into(),
        agent_id: agent_id.clone(),
        work_item_id: None,
        turn_index: 0,
        turn_id: None,
        tool_name: "fixture".into(),
        created_at: now,
        completed_at: Some(now),
        duration_ms: 0,
        authority_class: AuthorityClass::RuntimeInstruction,
        status: ToolExecutionStatus::Success,
        input: serde_json::json!({}),
        output: serde_json::json!({}),
        summary: "done".into(),
        call_binding: None,
        invocation_surface: None,
    };
    assert_context("tool_executions.append", "tool_executions", || {
        db.evidence().append_tool_execution(&tool)
    })?;
    tool.id = "indexed-tool".into();
    assert_context("tool_executions.append", "tool_executions", || {
        db.evidence()
            .append_tool_execution_with_index_changes(&tool, &[change("tool_execution", &tool.id)])
    })?;
    tool.id = "scoped-tool".into();
    assert_context("tool_executions.append", "tool_executions", || {
        db.evidence()
            .append_tool_execution_in_scope(&f.scope, &tool, &[change("tool_execution", &tool.id)])
            .map(|_| ())
    })
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn evidence_and_scheduling_repository_writes_submit_explicit_queue_context() -> Result<()> {
    use crate::types::{
        brief_created_event_for, BriefKind, BriefRecord, QueueEntryRecord, QueueEntryStatus,
    };

    if run_tracing_test_in_child()? {
        return Ok(());
    }

    let f = Fixture::new()?;
    let db = &f.db;
    let agent_id = &f.scope.agent_id;

    let message = f.message("ordinary-message");
    let scoped_message = f.message("scoped-message");
    assert_context("messages.append", "messages", || {
        db.messages().append_with_index_changes(&message, &[])?;
        Ok(())
    })?;
    assert_context("messages.append", "messages", || {
        db.messages()
            .append_with_index_changes_in_scope(&f.scope, &scoped_message, &[])?;
        Ok(())
    })?;

    let transcript = || {
        TranscriptEntry::new(
            agent_id,
            TranscriptEntryKind::IncomingMessage,
            None,
            None,
            serde_json::json!({}),
        )
    };
    assert_context("transcripts.append", "transcript_entries", || {
        db.transcript_entries().append(&transcript())?;
        Ok(())
    })?;
    assert_context("transcripts.append", "transcript_entries", || {
        db.transcript_entries()
            .append_in_scope(&f.scope, &transcript())?;
        Ok(())
    })?;

    let turn = TurnRecord::new(agent_id, "ordinary-turn", 1);
    let scoped_turn = TurnRecord::new(agent_id, "scoped-turn", 2);
    assert_context("turn_records.upsert", "turn_records", || {
        db.turn_records().upsert_committed(&turn)?;
        Ok(())
    })?;
    assert_context("turn_records.upsert", "turn_records", || {
        db.turn_records().upsert_in_scope(&f.scope, &scoped_turn)?;
        Ok(())
    })?;

    let brief = BriefRecord::new(agent_id, BriefKind::Result, "ordinary brief", None, None);
    let scoped_brief = BriefRecord::new(agent_id, BriefKind::Result, "scoped brief", None, None);
    let event = brief_created_event_for(&brief)?;
    let scoped_event = brief_created_event_for(&scoped_brief)?;
    assert_context("briefs.append", "briefs", || {
        db.evidence()
            .append_brief_with_created_event(Some(agent_id), &brief, &event, &[])?;
        Ok(())
    })?;
    assert_context("briefs.append", "briefs", || {
        db.evidence().append_brief_with_created_event_in_scope(
            &f.scope,
            Some(agent_id),
            &scoped_brief,
            &scoped_event,
            &[],
        )?;
        Ok(())
    })?;

    let mut entry = QueueEntryRecord {
        message_id: message.id,
        agent_id: agent_id.clone(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Queued,
        created_at: message.created_at,
        updated_at: message.created_at,
    };
    assert_context("queue_entries.upsert", "queue_entries", || {
        db.queue_entries().upsert(&entry)
    })?;
    entry.status = QueueEntryStatus::Dequeued;
    entry.updated_at += Duration::seconds(1);
    assert_context("queue_entries.claim", "queue_entries", || {
        assert!(db.queue_entries().try_claim_queued_message(&entry)?);
        Ok(())
    })
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn scoped_message_ack_uses_actual_sequence_and_replay_row() -> Result<()> {
    let f = Fixture::new()?;
    let m = f.message("message-a");
    let first =
        f.db.messages()
            .append_with_index_changes_in_scope(&f.scope, &m, &[])?;
    assert!(first.record.message_seq.unwrap_or_default() > 0);
    let second =
        f.db.messages()
            .append_with_index_changes_in_scope(&f.scope, &m, &[])?;
    assert_eq!(first.record, second.record);
    assert_eq!(first.input_delta.revisions, second.input_delta.revisions);
    assert_eq!(f.qualified_rows(1)?, 1);
    Ok(())
}
#[cfg(holon_lib_test_shard = "b")]
#[test]
fn wrong_original_incarnation_rejects_before_any_evidence_write() -> Result<()> {
    let f = Fixture::new()?;
    let mut wrong = f.scope.clone();
    wrong.identity_incarnation = 2;
    assert!(f
        .db
        .messages()
        .upsert_in_scope(&wrong, &f.message("message-a"))
        .is_err());
    assert!(f
        .db
        .messages()
        .by_id(Some("agent-a"), "message-a")?
        .is_none());
    assert_eq!(f.qualified_rows(1)?, 0);
    Ok(())
}
#[cfg(holon_lib_test_shard = "b")]
#[test]
fn qualification_failure_rolls_back_canonical_sequence_and_row() -> Result<()> {
    let f = Fixture::new()?;
    f.db.connection()?.execute_batch(
        "CREATE TRIGGER reject_qualification BEFORE UPDATE OF input_evidence_revision ON messages
         WHEN NEW.evidence_id='message-a'
         BEGIN SELECT RAISE(ABORT,'fixture qualification failure'); END;",
    )?;
    let error =
        f.db.messages()
            .append_with_index_changes_in_scope(&f.scope, &f.message("message-a"), &[])
            .expect_err("canonical qualification must roll back the Message");
    assert!(format!("{error:#}").contains("fixture qualification failure"));
    assert!(f
        .db
        .messages()
        .by_id(Some("agent-a"), "message-a")?
        .is_none());
    assert_eq!(f.qualified_rows(1)?, 0);
    f.db.connection()?
        .execute_batch("DROP TRIGGER reject_qualification")?;
    let ack = f.db.messages().append_with_index_changes_in_scope(
        &f.scope,
        &f.message("message-b"),
        &[],
    )?;
    assert_eq!(ack.record.message_seq, Some(1));
    Ok(())
}
#[cfg(holon_lib_test_shard = "b")]
#[test]
fn compound_scope_mismatch_cannot_write_another_agent() -> Result<()> {
    let f = Fixture::new()?;
    let command = crate::runtime_db::transitions::AgentPostureTransitionCommand {
        agent_id: "agent-b".into(),
        expected_incarnation: None,
        agent_state: crate::runtime_db::transitions::AgentStateMutation {
            expected: None,
            record: Box::new(AgentState::new("agent-b")),
        },
        audit_events: vec![],
        fault: None,
    };
    assert!(f
        .db
        .transitions_in_scope(&f.scope)
        .commit_agent_posture(&command)
        .is_err());
    assert!(f.db.agent_states().latest("agent-b")?.is_none());
    Ok(())
}
fn retention_policy() -> RuntimeDbRetentionPolicy {
    RuntimeDbRetentionPolicy {
        enabled: true,
        transcript_entries_days: 1,
        transcript_entries_min_rows: 1,
        ..RuntimeDbRetentionPolicy::default()
    }
}
fn seed_retention(f: &Fixture) -> Result<()> {
    for (id, age) in [("old", 3), ("new", 0)] {
        let mut entry = TranscriptEntry::new(
            "agent-a",
            TranscriptEntryKind::IncomingMessage,
            None,
            None,
            serde_json::json!({}),
        );
        entry.id = id.into();
        entry.created_at = Utc::now() - Duration::days(age);
        f.db.transcript_entries()
            .append_in_scope(&f.scope, &entry)?;
    }
    Ok(())
}
#[cfg(holon_lib_test_shard = "b")]
#[test]
fn retention_same_tx_prunes_only_actual_deleted_current_evidence() -> Result<()> {
    let f = Fixture::new()?;
    seed_retention(&f)?;
    let old = Key::new(Family::Transcript, "old");
    let new = Key::new(Family::Transcript, "new");
    let old_revision = f.revision(&old)?.unwrap();
    let new_revision = f.revision(&new)?.unwrap();
    let scopes =
        f.db.retention_input_scopes(retention_policy(), Utc::now())?;
    let ack =
        f.db.commit_retention_pass_in_scopes(retention_policy(), Utc::now(), &scopes)?;
    assert_eq!(ack.committed.removed_transcript_entries.len(), 1);
    assert_eq!(ack.input_deltas.len(), 1);
    let (scope, delta) = &ack.input_deltas[0];
    assert_eq!(scope, &f.scope);
    assert_eq!(delta.pruned_keys, vec![old.clone()]);
    assert_eq!(f.revision(&old)?, None);
    assert_eq!(f.prune_revision(&old)?, Some(old_revision + 1));
    assert_eq!(f.revision(&new)?, Some(new_revision));
    assert_eq!(f.prune_revision(&new)?, None);
    Ok(())
}
#[cfg(holon_lib_test_shard = "b")]
#[test]
fn retention_missing_reservation_rolls_back_all_deletes() -> Result<()> {
    let f = Fixture::new()?;
    seed_retention(&f)?;
    assert!(f
        .db
        .commit_retention_pass_in_scopes(retention_policy(), Utc::now(), &[])
        .is_err());
    let n: i64 =
        f.db.connection()?
            .query_row("SELECT COUNT(*) FROM transcript_entries", [], |r| r.get(0))?;
    assert_eq!(n, 2);
    Ok(())
}
#[cfg(holon_lib_test_shard = "b")]
#[test]
fn retention_ignored_delete_does_not_publish_pruned_delta() -> Result<()> {
    let f = Fixture::new()?;
    seed_retention(&f)?;
    let old = Key::new(Family::Transcript, "old");
    let revision = f.revision(&old)?.unwrap();
    f.db.connection()?.execute_batch("CREATE TRIGGER keep_old BEFORE DELETE ON transcript_entries WHEN OLD.evidence_id='old' BEGIN SELECT RAISE(IGNORE); END;")?;
    let ack = f.db.commit_retention_pass_in_scopes(
        retention_policy(),
        Utc::now(),
        &f.db
            .retention_input_scopes(retention_policy(), Utc::now())?,
    )?;
    assert!(ack.committed.removed_transcript_entries.is_empty());
    assert!(ack.input_deltas.is_empty());
    assert_eq!(f.revision(&old)?, Some(revision));
    assert_eq!(f.prune_revision(&old)?, None);
    Ok(())
}

fn retention_identity_status(f: &Fixture, status: AgentRegistryStatus) -> Result<()> {
    let mut identity = f.db.agent_identities().latest(&f.scope.agent_id)?.unwrap();
    identity.status = status;
    identity.updated_at += Duration::milliseconds(1);
    if status == AgentRegistryStatus::Deleted {
        identity.deleted_at = Some(identity.updated_at);
    }
    f.db.agent_identities().upsert(&identity)
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn retention_protects_deleting_evidence_without_granting_or_pruning_qualification() -> Result<()> {
    let f = Fixture::new()?;
    seed_retention(&f)?;
    let now = Utc::now();
    for (id, age) in [("old-tool", 3), ("new-tool", 0)] {
        let tool = crate::types::ToolExecutionRecord {
            id: id.into(),
            agent_id: f.scope.agent_id.clone(),
            work_item_id: None,
            turn_index: 0,
            turn_id: None,
            tool_name: "fixture".into(),
            created_at: now - Duration::days(age),
            completed_at: Some(now - Duration::days(age)),
            duration_ms: 1,
            authority_class: AuthorityClass::RuntimeInstruction,
            status: crate::types::ToolExecutionStatus::Success,
            input: serde_json::json!({}),
            output: serde_json::json!({}),
            summary: id.into(),
            call_binding: None,
            invocation_surface: None,
        };
        f.db.evidence()
            .append_tool_execution_in_scope(&f.scope, &tool, &[])?;
    }
    // Unqualified historical evidence is protected too, but never adopted.
    let mut legacy = TranscriptEntry::new(
        &f.scope.agent_id,
        TranscriptEntryKind::IncomingMessage,
        None,
        None,
        serde_json::json!({}),
    );
    legacy.id = "legacy-unqualified".into();
    legacy.created_at = now - Duration::days(3);
    f.db.transcript_entries().upsert(&legacy)?;
    let old = Key::new(Family::Transcript, "old");
    let old_tool = Key::new(Family::ToolExecution, "old-tool");
    let legacy_key = Key::new(Family::Transcript, &legacy.id);
    let old_revision = f.revision(&old)?.unwrap();
    let tool_revision = f.revision(&old_tool)?.unwrap();
    assert_eq!(f.qualified_rows(1)?, 4);
    retention_identity_status(&f, AgentRegistryStatus::Deleting)?;
    let policy = RuntimeDbRetentionPolicy {
        tool_executions_days: 1,
        tool_executions_min_rows: 1,
        ..retention_policy()
    };

    let dry = f.db.plan_retention(policy.clone(), now)?;
    assert_eq!(
        dry.transcript_entries
            .protection_reasons
            .get("identity_deleting"),
        Some(&2)
    );
    assert_eq!(
        dry.tool_executions
            .protection_reasons
            .get("identity_deleting"),
        Some(&1)
    );
    assert_eq!(dry.transcript_entries.planned_delete_rows, 0);
    assert_eq!(dry.tool_executions.planned_delete_rows, 0);
    assert!(f.db.retention_input_scopes(policy.clone(), now)?.is_empty());
    let scoped =
        f.db.commit_retention_pass_in_scopes(policy.clone(), now, &[])?;
    assert!(scoped.input_deltas.is_empty());
    assert!(scoped.committed.removed_transcript_entries.is_empty());
    assert!(scoped.committed.removed_tool_executions.is_empty());
    assert_eq!(
        scoped
            .committed
            .report
            .transcript_entries
            .protection_reasons
            .get("identity_deleting"),
        Some(&2)
    );
    // The unscoped/offline wrapper uses the same protected candidate planner.
    let unscoped = f.db.commit_retention_pass(policy.clone(), now)?;
    assert!(unscoped.removed_transcript_entries.is_empty());
    assert!(unscoped.removed_tool_executions.is_empty());
    assert_eq!(f.qualified_rows(1)?, 4);
    assert_eq!(f.revision(&old)?, Some(old_revision));
    assert_eq!(f.revision(&old_tool)?, Some(tool_revision));
    for key in [&old, &old_tool, &legacy_key] {
        assert_eq!(f.prune_revision(key)?, None);
    }
    assert_eq!(f.revision(&legacy_key)?, None);
    assert!(f.db.transcript_entries().by_id(None, &legacy.id)?.is_some());

    // Retirement completion restores the original historical retention policy.
    retention_identity_status(&f, AgentRegistryStatus::Deleted)?;
    let retired = f.db.commit_retention_pass_in_scopes(policy, now, &[])?;
    assert_eq!(retired.committed.removed_transcript_entries.len(), 2);
    assert_eq!(retired.committed.removed_tool_executions.len(), 1);
    assert!(
        retired.input_deltas.is_empty(),
        "retired evidence is never installed as a current fact"
    );
    assert!(f.db.transcript_entries().by_id(None, "old")?.is_none());
    assert!(f.db.transcript_entries().by_id(None, &legacy.id)?.is_none());
    assert!(f.db.transcript_entries().by_id(None, "new")?.is_some());
    assert_eq!(f.qualified_rows(1)?, 2);
    assert_eq!(f.prune_revision(&old)?, Some(old_revision + 1));
    assert_eq!(f.prune_revision(&old_tool)?, Some(tool_revision + 1));
    assert_eq!(f.prune_revision(&legacy_key)?, None);
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn retention_revalidates_identity_projection_and_original_incarnation_before_deletion() -> Result<()>
{
    for corruption in ["status", "agent", "incarnation"] {
        let f = Fixture::new()?;
        seed_retention(&f)?;
        let mut identity = f.db.agent_identities().latest(&f.scope.agent_id)?.unwrap();
        match corruption {
            "status" => identity.status = AgentRegistryStatus::Deleting,
            "agent" => identity.agent_id = "foreign-agent".into(),
            "incarnation" => identity.incarnation = 0,
            _ => unreachable!(),
        }
        f.db.connection()?.execute(
            "UPDATE agent_identities SET payload_json=?1 WHERE agent_id=?2",
            rusqlite::params![serde_json::to_string(&identity)?, f.scope.agent_id],
        )?;
        let error =
            f.db.commit_retention_pass_in_scopes(retention_policy(), Utc::now(), &[])
                .expect_err("mismatched normalized/payload identity cannot authorize deletion");
        assert!(error
            .to_string()
            .contains("retention identity projection mismatch"));
        assert!(f.db.transcript_entries().by_id(None, "old")?.is_some());
        assert_eq!(f.qualified_rows(1)?, 2);
    }

    let f = Fixture::new()?;
    seed_retention(&f)?;
    let original =
        f.db.retention_input_scopes(retention_policy(), Utc::now())?;
    assert_eq!(original, vec![f.scope.clone()]);
    retention_identity_status(&f, AgentRegistryStatus::Deleting)?;
    let error =
        f.db.commit_retention_pass_in_scopes(retention_policy(), Utc::now(), &original)
            .expect_err("actual transaction must replan a changed identity status");
    assert!(error
        .to_string()
        .contains("retention reservation inventory changed before SQL"));
    assert!(f.db.transcript_entries().by_id(None, "old")?.is_some());
    assert_eq!(f.qualified_rows(1)?, 2);

    let f = Fixture::new()?;
    seed_retention(&f)?;
    let mut wrong = f.scope.clone();
    wrong.identity_incarnation += 1;
    let error =
        f.db.commit_retention_pass_in_scopes(retention_policy(), Utc::now(), &[wrong])
            .expect_err("reservation of a successor incarnation cannot prune the original scope");
    assert!(error
        .to_string()
        .contains("retention reservation inventory changed before SQL"));
    assert!(f.db.transcript_entries().by_id(None, "old")?.is_some());
    assert_eq!(f.qualified_rows(1)?, 2);
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn fresh_scope_cannot_qualify_old_append_or_equal_upsert_replays() -> Result<()> {
    let f = Fixture::new()?;
    let message = f.message("old-message");
    let mut transcript = TranscriptEntry::new(
        "agent-a",
        TranscriptEntryKind::IncomingMessage,
        None,
        None,
        serde_json::json!({}),
    );
    transcript.id = "old-transcript".into();
    let turn = TurnRecord::new("agent-a", "old-turn", 1);
    // Unscoped fixtures model history left by an old incarnation, not a current
    // scoped acknowledgement. FreshEmpty must not adopt any of these rows.
    f.db.messages().upsert(&message)?;
    f.db.transcript_entries().upsert(&transcript)?;
    f.db.turn_records().upsert(&turn)?;
    assert!(f
        .db
        .messages()
        .append_with_index_changes_in_scope(&f.scope, &message, &[])
        .is_err());
    assert!(f.db.messages().upsert_in_scope(&f.scope, &message).is_err());
    assert!(f
        .db
        .evidence()
        .append_message_in_scope(&f.scope, &message)
        .is_err());
    assert!(f
        .db
        .transcript_entries()
        .append_in_scope(&f.scope, &transcript)
        .is_err());
    assert!(f
        .db
        .transcript_entries()
        .upsert_in_scope(&f.scope, &transcript)
        .is_err());
    assert!(f
        .db
        .evidence()
        .append_transcript_entry_in_scope(&f.scope, &transcript)
        .is_err());
    assert!(f
        .db
        .turn_records()
        .upsert_in_scope(&f.scope, &turn)
        .is_err());
    assert_eq!(f.qualified_rows(1)?, 0);
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn scoped_transcript_append_retry_keeps_original_qualification() -> Result<()> {
    let f = Fixture::new()?;
    let mut transcript = TranscriptEntry::new(
        "agent-a",
        TranscriptEntryKind::IncomingMessage,
        None,
        None,
        serde_json::json!({}),
    );
    transcript.id = "current-transcript".into();
    let first =
        f.db.transcript_entries()
            .append_in_scope(&f.scope, &transcript)?;
    let replay =
        f.db.transcript_entries()
            .append_in_scope(&f.scope, &transcript)?;
    assert_eq!(first.record, replay.record);
    assert_eq!(first.input_delta.revisions, replay.input_delta.revisions);
    assert_eq!(f.qualified_rows(1)?, 1);
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn reincarnated_scope_cannot_reuse_original_scope_message_ack() -> Result<()> {
    let f = Fixture::new()?;
    let original =
        f.db.messages()
            .append_with_index_changes_in_scope(&f.scope, &f.message("same-id"), &[])?;
    let mut successor = f.db.agent_identities().latest("agent-a")?.unwrap();
    successor.incarnation = 2;
    successor.updated_at = Utc::now() + Duration::seconds(1);
    f.db.transaction(|tx| upsert_agent_identity_tx(tx, &successor))?;
    let next = InputEvidenceScope {
        agent_id: "agent-a".into(),
        identity_incarnation: 2,
    };
    assert!(f
        .db
        .messages()
        .append_with_index_changes_in_scope(&next, &original.record, &[])
        .is_err());
    assert_eq!(f.qualified_rows(2)?, 0);
    assert_eq!(
        f.db.messages().by_id(Some("agent-a"), "same-id")?,
        Some(original.record)
    );
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn fresh_scope_cannot_requalify_equal_tool_or_brief() -> Result<()> {
    let f = Fixture::new()?;
    let tool = crate::types::ToolExecutionRecord {
        id: "old-tool".into(),
        agent_id: "agent-a".into(),
        work_item_id: None,
        turn_index: 0,
        turn_id: None,
        tool_name: "test".into(),
        created_at: Utc::now(),
        completed_at: None,
        duration_ms: 0,
        authority_class: AuthorityClass::RuntimeInstruction,
        status: crate::types::ToolExecutionStatus::Success,
        input: serde_json::json!({}),
        output: serde_json::json!({}),
        summary: "test".into(),
        call_binding: None,
        invocation_surface: None,
    };
    let brief = crate::types::BriefRecord::new(
        "agent-a",
        crate::types::BriefKind::Result,
        "test",
        None,
        None,
    );
    f.db.transaction(|tx| {
        crate::runtime_db::evidence::insert_tool_evidence_tx(tx, &tool)?;
        crate::runtime_db::evidence::insert_brief_evidence_tx(tx, &brief)
    })?;
    assert!(f
        .db
        .evidence()
        .append_tool_execution_in_scope(&f.scope, &tool, &[])
        .is_err());
    assert!(f
        .db
        .evidence()
        .append_brief_in_scope(&f.scope, &brief, &[])
        .is_err());
    assert!(f
        .db
        .evidence()
        .append_brief_with_created_event_in_scope(
            &f.scope,
            Some("agent-a"),
            &brief,
            &crate::types::brief_created_event_for(&brief)?,
            &[]
        )
        .is_err());
    assert_eq!(f.qualified_rows(1)?, 0);
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn started_posture_turn_and_assignment_commit_together_and_roll_back_together() -> Result<()> {
    use crate::runtime_db::transitions::{
        AgentPostureTransitionCommand, AgentStateMutation, TransitionFaultPoint,
    };
    let f = Fixture::new()?;
    let message = f.message("started-input");
    f.db.messages().upsert_in_scope(&f.scope, &message)?;
    let previous = f.db.agent_states().latest("agent-a")?.unwrap();
    let mut next = previous.clone();
    next.turn_index = 1;
    next.current_turn_id = Some("started-turn".into());
    let mut turn = TurnRecord::new("agent-a", "started-turn", 1);
    turn.input_message_ids.push(message.id.clone());
    let mut command = AgentPostureTransitionCommand {
        agent_id: "agent-a".into(),
        expected_incarnation: Some(1),
        agent_state: AgentStateMutation {
            expected: Some(Box::new(previous.clone())),
            record: Box::new(next.clone()),
        },
        audit_events: Vec::new(),
        fault: Some(TransitionFaultPoint::AfterCanonicalWrites),
    };
    assert!(f
        .db
        .transitions_in_scope(&f.scope)
        .commit_agent_posture_with_started_turn(&command, Some(&turn))
        .is_err());
    assert_eq!(f.db.agent_states().latest("agent-a")?, Some(previous));
    assert!(f
        .db
        .turn_records()
        .by_id(Some("agent-a"), "started-turn")?
        .is_none());
    assert_eq!(
        f.db.connection()?.query_row(
            "SELECT COUNT(*) FROM conversation_input_assignments WHERE message_id=?1",
            [&message.id],
            |row| row.get::<_, i64>(0)
        )?,
        0
    );
    command.fault = None;
    let committed =
        f.db.transitions_in_scope(&f.scope)
            .commit_agent_posture_with_started_turn(&command, Some(&turn))?;
    assert!(committed.applied);
    assert_eq!(f.db.agent_states().latest("agent-a")?, Some(next));
    assert_eq!(committed.effects.turns, vec![turn]);
    assert_eq!(
        f.db.connection()?.query_row(
            "SELECT turn_id FROM conversation_input_assignments WHERE message_id=?1",
            [&message.id],
            |row| row.get::<_, String>(0),
        )?,
        "started-turn"
    );
    assert!(committed
        .effects
        .input_evidence_delta
        .revisions
        .iter()
        .any(|(key, _)| *key == Key::new(Family::Turn, "started-turn")));
    Ok(())
}

fn timer_fire_fixture(f: &Fixture, message_id: &str) -> Result<crate::runtime_db::TimerFire> {
    use crate::types::{AdmissionContext, MessageDeliverySurface, TimerRecord, TimerStatus};
    let now = Utc::now();
    let timer = TimerRecord {
        paused_remaining_ms: None,
        schedule_generation: 0,
        calendar: None,
        id: format!("timer-{message_id}"),
        agent_id: f.scope.agent_id.clone(),
        created_at: now,
        duration_ms: 1,
        interval_ms: None,
        repeat: false,
        status: TimerStatus::Active,
        content: holon_domain::TimerContent::default(),
        next_fire_at: Some(now),
        last_fired_at: None,
        fire_count: 0,
    };
    f.db.timers().upsert(&timer)?;
    let mut fired = timer.clone();
    fired.status = TimerStatus::Completed;
    fired.fire_count = 1;
    fired.last_fired_at = Some(now);
    fired.next_fire_at = None;
    let mut message = MessageEnvelope::new(
        &f.scope.agent_id,
        MessageKind::TimerTick,
        MessageOrigin::Timer {
            timer_id: timer.id.clone(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "timer fired".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::TimerScheduler,
        AdmissionContext::RuntimeOwned,
    );
    message.id = message_id.into();
    message.created_at = now;
    message.turn_id = Some(format!("unstarted-{message_id}"));
    message.metadata = Some(serde_json::json!({"timer_id": timer.id, "timer_fire_count": 1}));
    message
        .source_refs
        .insert("timer_id".into(), timer.id.clone());
    message.normalize_admission_fields();
    let before = f.db.agent_states().latest(&f.scope.agent_id)?.unwrap();
    let mut after = before.clone();
    after.pending += 1;
    Ok(crate::runtime_db::TimerFire {
        expected: timer,
        record: fired,
        queue_entry: crate::types::QueueEntryRecord {
            message_id: message.id.clone(),
            agent_id: message.agent_id.clone(),
            priority: message.priority.clone(),
            status: crate::types::QueueEntryStatus::Queued,
            created_at: now,
            updated_at: now,
        },
        message,
        agent_state: (before, after),
    })
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn scoped_timer_fire_returns_qualified_actual_wake_and_rolls_back_the_whole_transaction(
) -> Result<()> {
    use crate::runtime_db::{
        input_evidence_snapshot::{
            load_input_evidence_snapshot_tx, InputEvidenceBootstrapSnapshot,
            InputEvidenceLoadRequest,
        },
        transitions::TransitionFaultPoint,
    };
    let f = Fixture::new()?;
    let command = timer_fire_fixture(&f, "scoped-timer-wake")?;
    assert!(f
        .db
        .timers()
        .fire_with_wait_in_scope(
            &f.scope,
            &command,
            &timer_work_tests::work_request(),
            &timer_work_tests::budget_ledger()?,
            Some(TransitionFaultPoint::AfterCanonicalWrites)
        )
        .is_err());
    assert_eq!(
        f.db.timers().latest(&command.expected.id)?,
        Some(command.expected.clone())
    );
    assert!(f
        .db
        .messages()
        .by_id(Some(&f.scope.agent_id), &command.message.id)?
        .is_none());
    assert!(f.db.queue_entries().latest(&command.message.id)?.is_none());
    assert!(f.db.timers().pending_wake(&command.expected.id)?.is_none());
    assert_eq!(
        f.db.agent_states().latest(&f.scope.agent_id)?,
        Some(command.agent_state.0.clone())
    );
    assert_eq!(f.qualified_rows(1)?, 0);
    let acknowledgement = f.db.timers().fire_with_wait_in_scope(
        &f.scope,
        &command,
        &timer_work_tests::work_request(),
        &timer_work_tests::budget_ledger()?,
        None,
    )?;
    assert!(acknowledgement.work_delta.is_none());
    let actual = acknowledgement.record.message.as_ref().unwrap();
    assert!(actual.message_seq.unwrap_or_default() > 0);
    assert_ne!(actual.message_seq, command.message.message_seq);
    assert_eq!(
        acknowledgement.input_delta.revisions,
        vec![(Key::new(Family::Message, &actual.id), 1)]
    );
    let state = acknowledgement.agent_state.as_ref().unwrap();
    assert_eq!(state.expected.as_deref(), Some(&command.agent_state.0));
    assert_eq!(state.record.pending, 1);
    assert_eq!(
        f.db.agent_states().latest(&f.scope.agent_id)?.as_ref(),
        Some(state.record.as_ref())
    );
    let request = InputEvidenceLoadRequest {
        query: None,
        windows: Vec::new(),
        mandatory_roots: [Key::new(Family::Message, &actual.id)].into(),
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: [actual.id.clone()].into(),
        record_limit: 128,
        byte_limit: 1024 * 1024,
    };
    let snapshot =
        f.db.transaction(|tx| load_input_evidence_snapshot_tx(tx, &f.scope, &request))?;
    let InputEvidenceBootstrapSnapshot::Current(snapshot) = snapshot else {
        panic!("scope retired")
    };
    assert!(snapshot
        .resident
        .capture()?
        .lookup(&Key::new(Family::Message, &actual.id))?
        .is_some());
    let replay = f.db.timers().fire_with_wait_in_scope(
        &f.scope,
        &command,
        &timer_work_tests::work_request(),
        &timer_work_tests::budget_ledger()?,
        None,
    )?;
    assert!(!replay.record.advanced && !replay.record.wake_created);
    assert!(replay.input_delta.revisions.is_empty());
    assert_eq!(f.qualified_rows(1)?, 1);
    assert_eq!(
        f.revision(&Key::new(Family::Message, &actual.id))?,
        Some(acknowledgement.input_delta.revisions[0].1)
    );
    assert_eq!(
        f.db.timers()
            .latest(&command.expected.id)?
            .unwrap()
            .fire_count,
        1
    );
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn scoped_timer_fire_does_not_adopt_an_unqualified_same_name_message() -> Result<()> {
    let mut f = Fixture::new()?;
    let mut command = timer_fire_fixture(&f, "prior-incarnation-timer-wake")?;
    // A preexisting same-name body is not a canonical insertion by this fire.
    f.db.messages().upsert_committed(&command.message)?;
    let mut successor = f.db.agent_identities().latest(&f.scope.agent_id)?.unwrap();
    successor.incarnation = 2;
    f.db.transaction(|tx| upsert_agent_identity_tx(tx, &successor))?;
    f.scope.identity_incarnation = 2;
    command.agent_state.0 = f.db.agent_states().latest(&f.scope.agent_id)?.unwrap();
    command.agent_state.1 = command.agent_state.0.clone();
    command.agent_state.1.pending = 1;
    assert!(f
        .db
        .timers()
        .fire_with_wait_in_scope(
            &f.scope,
            &command,
            &timer_work_tests::work_request(),
            &timer_work_tests::budget_ledger()?,
            None
        )
        .is_err());
    assert_eq!(
        f.db.timers().latest(&command.expected.id)?,
        Some(command.expected.clone())
    );
    assert!(f.db.timers().pending_wake(&command.expected.id)?.is_none());
    assert!(f.db.queue_entries().latest(&command.message.id)?.is_none());
    assert_eq!(
        f.db.agent_states().latest(&f.scope.agent_id)?,
        Some(command.agent_state.0)
    );
    assert_eq!(f.qualified_rows(1)?, 0);
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn same_tx_brief_linkage_and_acp_round_settle_register_once_while_followup_tx_increments_without_rebirth(
) -> Result<()> {
    use crate::{
        runtime_db::{
            input_evidence_snapshot::native_birth::NativeInputWriteProof,
            prepared_input_evidence::PreparedInputEvidence,
            transitions::{QueueMutation, QueueOperation, QueueTransitionCommand},
        },
        types::{
            brief_created_event_for, BriefKind, BriefRecord, QueueEntryRecord, QueueEntryStatus,
        },
    };

    let f = Fixture::new()?;
    let now = Utc::now();

    // 1. Same-transaction Brief insertion + `brief_created` event linkage registers
    // `revision = 1` (`was_present = false`) and assigns `input_evidence_birth_seq` once.
    let msg = f.message("brief-link-msg");
    let queue_entry = QueueEntryRecord {
        message_id: msg.id.clone(),
        agent_id: f.scope.agent_id.clone(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Queued,
        created_at: now,
        updated_at: now,
    };
    let brief = BriefRecord::new(
        &f.scope.agent_id,
        BriefKind::Result,
        "linked brief in one tx",
        None,
        None,
    );
    let brief_event = brief_created_event_for(&brief)?;
    let cmd = QueueTransitionCommand {
        agent_id: f.scope.agent_id.clone(),
        operation: QueueOperation::Admit,
        mutation: QueueMutation::Upsert(queue_entry),
        scheduler_claim_work_item: None,
        agent_state: None,
        message_evidence: vec![msg.clone()],
        transcript_entries: Vec::new(),
        turn_record: None,
        audit_events: vec![brief_event],
        notify_scheduler: false,
        fault: None,
        brief_evidence: vec![brief.clone()],
    };
    let commit = f.db.transaction(|tx| {
        let native = NativeInputWriteProof::prepare_tx(tx, &f.scope, |visit| {
            visit(Family::Message, &msg.id)?;
            visit(Family::Brief, &brief.id)
        })?;
        let commit =
            f.db.transitions_in_scope(&f.scope)
                .commit_queue_tx(tx, &cmd)?;
        if let Some(native) = native {
            native.finish_tx(tx, &commit.effects.input_evidence_delta)?;
        }
        Ok(commit)
    })?;
    assert!(commit.applied);
    let brief_key = Key::new(Family::Brief, &brief.id);
    assert_eq!(f.revision(&brief_key)?, Some(1));
    assert_eq!(
        f.db.transaction(|tx| {
            crate::runtime_db::input_evidence_snapshot::native_birth::cursor_tx(tx, &f.scope)
        })?,
        Some(2)
    );
    let stored_brief =
        f.db.evidence()
            .brief_by_id(&f.scope.agent_id, &brief.id)?
            .unwrap();
    assert!(stored_brief.created_event_seq.is_some());

    // 2. ACP round streamed (`stop_reason = None`) then settled in a follow-up tx:
    // tx 1 -> rev=1, birth advances by 1; tx 2 -> rev=2, birth does NOT advance;
    // tx 3 exact append replay -> rev stays 2.
    let mut acp_round = TranscriptEntry::new(
        &f.scope.agent_id,
        TranscriptEntryKind::AssistantRound,
        Some(1),
        None,
        serde_json::json!({
            "driver": "acp",
            "turn_id": "acp-turn-1",
            "blocks": [],
        }),
    );
    acp_round.id = "acp-round-1".into();
    acp_round.stop_reason = None;

    let p1 = PreparedInputEvidence::transcript(
        f.scope.clone(),
        "acp-stream-1".into(),
        now,
        acp_round.clone(),
    )?;
    match f.db.evidence().commit_prepared_input_evidence(&p1)? {
        crate::runtime_db::transitions::InputMutationExecution::Committed { .. } => {}
        _ => panic!("expected committed stream round"),
    }
    let round_key = Key::new(Family::Transcript, &acp_round.id);
    assert_eq!(f.revision(&round_key)?, Some(1));
    assert_eq!(
        f.db.transaction(|tx| {
            crate::runtime_db::input_evidence_snapshot::native_birth::cursor_tx(tx, &f.scope)
        })?,
        Some(3)
    );

    let mut settled_round = acp_round.clone();
    settled_round.stop_reason = Some("end_turn".into());
    let p2 = PreparedInputEvidence::transcript(
        f.scope.clone(),
        "acp-settle-1".into(),
        now + Duration::seconds(1),
        settled_round.clone(),
    )?;
    match f.db.evidence().commit_prepared_input_evidence(&p2)? {
        crate::runtime_db::transitions::InputMutationExecution::Committed { .. } => {}
        _ => panic!("expected committed settled round"),
    }
    assert_eq!(f.revision(&round_key)?, Some(2));
    assert_eq!(
        f.db.transaction(|tx| {
            crate::runtime_db::input_evidence_snapshot::native_birth::cursor_tx(tx, &f.scope)
        })?,
        Some(3),
        "updating an already-born ACP round must not allocate a duplicate birth seq"
    );

    let replay =
        f.db.transcript_entries()
            .append_in_scope(&f.scope, &settled_round)?;
    assert_eq!(f.revision(&round_key)?, Some(2));
    assert_eq!(replay.input_delta.revisions[0], (round_key, 2));
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn savepoint_rollback_never_adopts_historical_null_and_bodyless_prune_tombstone_preserves_birth_history(
) -> Result<()> {
    use crate::runtime_db::{
        input_evidence_snapshot::{
            native_birth::NativeInputWriteProof, register_committed_input_evidence_tx,
            CanonicalInputEvidence, InputEvidenceSnapshotError,
        },
        scoped_input_writes::ScopedInputWriter,
    };

    let f = Fixture::new()?;
    let mut entry = TranscriptEntry::new(
        &f.scope.agent_id,
        TranscriptEntryKind::IncomingMessage,
        None,
        None,
        serde_json::json!({"text": "savepoint-test"}),
    );
    entry.id = "sp-transcript".into();

    // 1. Savepoint rollback drops the physical row; seeding an unowned `(NULL, NULL)`
    // row afterward must fail closed with `NeedsPreparation` at both the SQL write
    // boundary and canonical registration.
    f.db.transaction(|tx| {
        let mut writer = ScopedInputWriter::new(tx, Some(&f.scope), None);
        tx.execute_batch("SAVEPOINT sp_write")?;
        let (inserted_entry, inserted) = writer.append_transcript_entry(tx, &entry)?;
        assert!(inserted);
        tx.execute_batch("ROLLBACK TO sp_write; RELEASE sp_write")?;

        // Seed an unowned legacy `(NULL, NULL)` row with the exact same ID and payload.
        crate::runtime_db::evidence::upsert_transcript_entry_tx(tx, &inserted_entry)?;

        let err = writer
            .upsert_transcript_entry(tx, &inserted_entry)
            .expect_err("scoped update after savepoint rollback must not adopt legacy NULL row");
        assert!(
            err.downcast_ref::<InputEvidenceSnapshotError>()
                .is_some_and(|e| matches!(e, InputEvidenceSnapshotError::NeedsPreparation { .. })),
            "expected NeedsPreparation on historical NULL row after savepoint rollback, got: {err:#}"
        );
        Ok(())
    })?;
    assert_eq!(f.qualified_rows(1)?, 0);

    // 2. Pruned tombstone with physically deleted body blocks same-scope reuse,
    // and cross-scope NativeInputWriteProof does not count known tombstone/history IDs as newly born.
    let mut pruned_entry = entry.clone();
    pruned_entry.id = "pruned-bodyless".into();
    f.db.transcript_entries()
        .append_in_scope(&f.scope, &pruned_entry)?;
    let pruned_key = Key::new(Family::Transcript, &pruned_entry.id);
    f.db.transaction(|tx| {
        crate::runtime_db::input_evidence_snapshot::prune_input_evidence_for_test_tx(
            tx,
            &f.scope,
            std::slice::from_ref(&pruned_key),
        )?;
        tx.execute(
            "DELETE FROM transcript_entries WHERE evidence_id = ?1",
            [&pruned_entry.id],
        )?;
        Ok(())
    })?;
    assert!(
        f.db.transcript_entries()
            .by_id(None, &pruned_entry.id)?
            .is_none(),
        "body row must be physically absent"
    );
    let reuse_err =
        f.db.transcript_entries()
            .append_in_scope(&f.scope, &pruned_entry)
            .expect_err("bodyless prune tombstone must reject scoped reuse");
    assert!(reuse_err
        .to_string()
        .contains("scoped writer cannot reuse a pruned evidence ID"));

    // Advance to incarnation 2: cross-scope known tombstone ID must not be treated
    // as `original_absent` (newly born) by NativeInputWriteProof.
    let mut successor = f.db.agent_identities().latest("agent-a")?.unwrap();
    successor.incarnation = 2;
    successor.updated_at = Utc::now() + Duration::seconds(2);
    f.db.transaction(|tx| upsert_agent_identity_tx(tx, &successor))?;
    let scope_v2 = InputEvidenceScope {
        agent_id: "agent-a".into(),
        identity_incarnation: 2,
    };
    let cursor_before_v2 = f.db.transaction(|tx| {
        crate::runtime_db::input_evidence_snapshot::native_birth::cursor_tx(tx, &scope_v2)
    })?;
    f.db.transaction(|tx| {
        let native = NativeInputWriteProof::prepare_tx(tx, &scope_v2, |visit| {
            visit(Family::Transcript, &pruned_entry.id)
        })?;
        let mut writer = ScopedInputWriter::new(tx, Some(&scope_v2), None);
        let (actual, inserted) = writer.append_transcript_entry(tx, &pruned_entry)?;
        assert!(inserted);
        let delta = register_committed_input_evidence_tx(
            tx,
            &scope_v2,
            &[CanonicalInputEvidence::Transcript(actual)],
        )?;
        if let Some(native) = native {
            native.finish_tx(tx, &delta)?;
        }
        Ok(())
    })?;
    let cursor_after_v2 = f.db.transaction(|tx| {
        crate::runtime_db::input_evidence_snapshot::native_birth::cursor_tx(tx, &scope_v2)
    })?;
    assert_eq!(
        cursor_after_v2, cursor_before_v2,
        "cross-scope known historical tombstone ID must not be counted as newly born"
    );
    Ok(())
}

#[cfg(holon_lib_test_shard = "b")]
#[test]
fn require_current_scope_skips_agent_state_decode_and_readonly_reference_requires_existence(
) -> Result<()> {
    use crate::runtime_db::input_evidence_snapshot::{
        existing_input_evidence_member_tx, locator_matches_canonical_tx,
        require_existing_owned_input_evidence_tx, InputEvidenceSnapshotError,
    };

    let f = Fixture::new()?;
    let msg = f.message("owned-ref-msg");
    let committed =
        f.db.messages()
            .append_with_index_changes_in_scope(&f.scope, &msg, &[])?;
    let owned_key = Key::new(Family::Message, &msg.id);
    let locator = f.db.transaction(|tx| {
        use crate::runtime_db::input_evidence_snapshot::{
            load_input_evidence_snapshot_tx, InputEvidenceBootstrapSnapshot,
            InputEvidenceLoadRequest,
        };
        let req = InputEvidenceLoadRequest {
            query: None,
            windows: Vec::new(),
            mandatory_roots: [owned_key.clone()].into(),
            selected_completion_brief_ids: Default::default(),
            interrupted_sources: Default::default(),
            record_limit: 16,
            byte_limit: 1024 * 1024,
        };
        let InputEvidenceBootstrapSnapshot::Current(snap) =
            load_input_evidence_snapshot_tx(tx, &f.scope, &req)?
        else {
            anyhow::bail!("scope retired");
        };
        Ok(snap
            .resident
            .capture()?
            .lookup(&owned_key)?
            .unwrap()
            .locator
            .clone())
    })?;
    let _ = committed;

    // Corrupt `agent_states.payload_json` so any accidental `scope_facts()` decode would fail.
    f.db.connection()?.execute(
        "UPDATE agent_states SET payload_json = '{corrupt-state-json' WHERE agent_id = ?1",
        [&f.scope.agent_id],
    )?;

    f.db.transaction(|tx| {
        assert!(existing_input_evidence_member_tx(tx, &f.scope, &owned_key)?);
        assert!(locator_matches_canonical_tx(tx, &locator)?);
        require_existing_owned_input_evidence_tx(tx, &f.scope, &owned_key)?;

        // Absent ID must fail read-only reference check (unlike retired pre-write absence pass).
        let missing_err = require_existing_owned_input_evidence_tx(
            tx,
            &f.scope,
            &Key::new(Family::Message, "missing-ref-id"),
        )
        .expect_err("read-only reference check must prove row existence");
        assert!(missing_err.to_string().contains("is missing"));
        Ok(())
    })?;

    // Retired incarnation still classifies as `RetiredScope`, while normalized/payload
    // projection mismatch on `agent_identities` still raises a projection error.
    let wrong_inc = InputEvidenceScope {
        agent_id: f.scope.agent_id.clone(),
        identity_incarnation: 99,
    };
    let retired_err =
        f.db.transaction(|tx| require_existing_owned_input_evidence_tx(tx, &wrong_inc, &owned_key))
            .expect_err("wrong incarnation must return RetiredScope");
    assert!(matches!(
        retired_err.downcast_ref::<InputEvidenceSnapshotError>(),
        Some(InputEvidenceSnapshotError::RetiredScope)
    ));

    let mut mismatched = f.db.agent_identities().latest(&f.scope.agent_id)?.unwrap();
    mismatched.status = crate::types::AgentRegistryStatus::Deleting;
    f.db.connection()?.execute(
        "UPDATE agent_identities SET payload_json = ?1 WHERE agent_id = ?2",
        rusqlite::params![serde_json::to_string(&mismatched)?, f.scope.agent_id],
    )?;
    let proj_err =
        f.db.transaction(|tx| require_existing_owned_input_evidence_tx(tx, &f.scope, &owned_key))
            .expect_err("status column/payload mismatch must fail");
    assert!(proj_err
        .to_string()
        .contains("identity normalized/payload projection mismatch"));
    Ok(())
}

#[path = "timer_wait_work_tests.rs"]
mod timer_work_tests;
