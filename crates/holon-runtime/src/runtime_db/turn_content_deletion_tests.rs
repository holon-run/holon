//! Turn-content deletion and input-withdrawal transaction tests against a
//! real migrated runtime database. Never opens production data.

use anyhow::Result;
use chrono::Utc;

use super::turn_content_deletion::{
    delete_turn_content, pending_artifact_archive_exclusions, pending_artifact_deletion_exists,
    pending_artifact_deletions, pending_artifact_unlink_is_current, preview_turn_content_deletion,
    TurnContentDeletionConflict, TurnContentDeletionError,
};
use super::RuntimeDb;
use crate::types::Priority;

fn database() -> Result<(tempfile::TempDir, RuntimeDb)> {
    let directory = tempfile::tempdir()?;
    let db = RuntimeDb::open_and_migrate(
        directory.path().join("runtime.sqlite"),
        directory.path().join("runtime.lock"),
    )?;
    Ok((directory, db))
}

const TIME: &str = "2026-11-22T00:00:00.000Z";

/// The WorkItem whose formal completion report lives in the deleted turn.
const WORK_ITEM_ID: &str = "work-completion-1";
/// The report body carried by both the turn's result Brief and the WorkItem
/// `result_summary` deliverable copy.
const COMPLETION_REPORT: &str = "formal completion report body";

fn turn_payload(input: &str, terminal_reason: &str, turn_index: i64) -> String {
    let record = holon_domain::TurnRecord {
        idle_input_batch: Some(holon_domain::IdleInputBatchRecord {
            anchor_message_id: format!("m-{input}"),
            activation_id: Some(format!("act-{input}")),
            sender_agent_id: "operator".into(),
            cutoff: Utc::now(),
            max_items: 8,
            max_bytes: 65536,
            rendered_bytes: input.len(),
            items: vec![holon_domain::IdleInputBatchItem {
                message_id: format!("m-{input}"),
                source_ref: format!("message:m-{input}"),
                rendered: format!("rendered body {input}"),
            }],
        }),
        terminal: Some(holon_domain::TurnTerminalSummary {
            kind: holon_domain::TurnTerminalKind::Completed,
            reason: Some(terminal_reason.to_owned()),
            no_brief_reason: None,
            completed_at: Utc::now(),
            duration_ms: 10,
        }),
        ..holon_domain::TurnRecord::new(
            "agent-a",
            format!("turn-{input}"),
            u64::try_from(turn_index).unwrap(),
        )
    };
    serde_json::to_string(&record).unwrap()
}

fn seed_turn(db: &RuntimeDb, turn_id: &str, turn_index: i64) -> Result<()> {
    let payload = turn_payload(
        &turn_id.replace("turn-", ""),
        "reducer_only/fixture",
        turn_index,
    );
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO turn_records
               (turn_id, turn_index, agent_id, terminal_kind, created_at, completed_at, payload_json)
             VALUES (?1, ?2, 'agent-a', 'completed', ?3, ?3, ?4)",
            rusqlite::params![turn_id, turn_index, TIME, payload],
        )?;
        tx.execute(
            "INSERT INTO conversation_turn_revisions
               (agent_id, turn_id, summary_revision, detail_revision, result_settled, updated_at)
             VALUES ('agent-a', ?1, 1, 1, 1, ?2)",
            rusqlite::params![turn_id, TIME],
        )?;
        let message_id = format!("m-{turn_id}");
        tx.execute(
            "INSERT INTO messages
               (evidence_id, agent_id, turn_id, message_id, created_at, kind, preview, payload_json)
             VALUES (?1, 'agent-a', ?2, ?1, ?3, 'operator_prompt', 'preview-body', '{}')",
            rusqlite::params![message_id, turn_id, TIME],
        )?;
        tx.execute(
            "INSERT INTO briefs
               (evidence_id, agent_id, turn_id, created_at, kind, payload_json)
             VALUES (?1, 'agent-a', ?2, ?3, 'text', '{}')",
            rusqlite::params![format!("b-{turn_id}"), turn_id, TIME],
        )?;
        tx.execute(
            "INSERT INTO tool_executions
               (evidence_id, agent_id, turn_id, created_at, kind, payload_json)
             VALUES (?1, 'agent-a', ?2, ?3, 'tool', ?4)",
            rusqlite::params![
                format!("t-{turn_id}"),
                turn_id,
                TIME,
                serde_json::json!({
                    "id": format!("t-{turn_id}"),
                    "tool_name": "exec_command",
                    "input": {"cmd": "echo secret", "path": format!("tool-artifacts/{turn_id}.log")}
                })
                .to_string()
            ],
        )?;
        tx.execute(
            "INSERT INTO conversation_source_revisions
               (source_kind, source_id, agent_id, turn_id, activity_seq, revision, updated_at)
             VALUES ('operator', ?1, 'agent-a', ?2, ?3, 1, ?4)",
            rusqlite::params![message_id, turn_id, turn_index * 10, TIME],
        )?;
        tx.execute(
            "INSERT INTO conversation_input_assignments
               (message_id, agent_id, turn_id, revision, assigned_at)
             VALUES (?1, 'agent-a', ?2, 1, ?3)",
            rusqlite::params![message_id, turn_id, TIME],
        )?;
        Ok(())
    })
}

fn seed_agent_state(db: &RuntimeDb) -> Result<()> {
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO agent_states (agent_id, status, updated_at, payload_json)
             VALUES ('agent-a', 'asleep', ?1, ?2)",
            rusqlite::params![
                TIME,
                serde_json::json!({
                    "id": "agent-a",
                    "status": "asleep",
                    "working_memory": {
                        "compression_epoch": 4,
                        "active_episode_id": "ep-builder-1",
                        "active_episode_builder": {
                            "id": "ep-builder-1",
                            "started_at": TIME,
                            "start_turn_index": 1,
                            "latest_turn_index": 3,
                            "source_turn_ids": ["turn-b"]
                        }
                    }
                })
                .to_string()
            ],
        )?;
        Ok(())
    })
}

fn seed_agent_identity(db: &RuntimeDb) -> Result<()> {
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO agent_identities
               (agent_id, kind, visibility, status, created_at, updated_at, payload_json)
             VALUES ('agent-a', 'agent', 'private', 'active', ?1, ?1, '{}')",
            rusqlite::params![TIME],
        )?;
        Ok(())
    })
}

fn fixture_time() -> chrono::DateTime<Utc> {
    TIME.parse().expect("fixture timestamp parses")
}

fn work_item(state: holon_domain::WorkItemState, turn_id: &str) -> holon_domain::WorkItemRecord {
    let mut record = holon_domain::WorkItemRecord::new("agent-a", "fixture objective", state);
    record.id = WORK_ITEM_ID.to_owned();
    record.created_at = fixture_time();
    record.updated_at = fixture_time();
    record.turn_id = Some(turn_id.to_owned());
    record
}

/// Seeds a completed WorkItem whose formal completion report is the result
/// Brief of `turn_id` (RFC conversation-turn-deletion §2.2): the WorkItem's
/// `result_brief_id` points at the Brief, the Brief row points back through
/// `work_item_id`, and `result_summary` carries the report text.
fn seed_completion_report(
    db: &RuntimeDb,
    turn_id: &str,
    turn_index: u64,
) -> Result<holon_domain::WorkItemRecord> {
    let brief_id = format!("b-{turn_id}");
    let mut brief = holon_domain::BriefRecord::new(
        "agent-a",
        holon_domain::BriefKind::Result,
        COMPLETION_REPORT,
        None,
        None,
    );
    brief.id = brief_id.clone();
    brief.work_item_id = Some(WORK_ITEM_ID.to_owned());
    brief.turn_id = Some(turn_id.to_owned());
    brief.turn_index = Some(turn_index);
    brief.created_at = fixture_time();
    db.transaction(|tx| {
        tx.execute(
            "UPDATE briefs
                SET kind = 'result', work_item_id = ?2, payload_json = ?3
              WHERE evidence_id = ?1",
            rusqlite::params![brief_id, WORK_ITEM_ID, serde_json::to_string(&brief)?],
        )?;
        Ok(())
    })?;
    let mut record = work_item(holon_domain::WorkItemState::Completed, turn_id);
    record.result_brief_id = Some(brief_id);
    record.result_summary = Some(COMPLETION_REPORT.to_owned());
    db.work_items().insert_new(&record)?;
    Ok(record)
}

/// Every column of one row, so before/after comparisons are column-complete.
fn row(db: &RuntimeDb, sql: &str, id: &str) -> Vec<rusqlite::types::Value> {
    db.with_read(|connection| {
        let mut statement = connection.prepare(sql)?;
        let columns = statement.column_count();
        let values = statement
            .query_row(rusqlite::params![id], |row| {
                (0..columns).map(|index| row.get(index)).collect()
            })
            .map_err(anyhow::Error::from)?;
        Ok(values)
    })
    .unwrap()
}

/// Direct read of the old Brief reference (`briefs.evidence_id`).
fn report_brief_in(db: &RuntimeDb) -> Result<Option<holon_domain::BriefRecord>> {
    db.transaction(|tx| holon_storage::conversation::brief_in(tx, "agent-a", "b-turn-b"))
}

fn turn_row(db: &RuntimeDb, turn_id: &str) -> (Option<String>, String) {
    db.with_read(|connection| {
        connection
            .query_row(
                "SELECT content_deleted_at, payload_json FROM turn_records WHERE turn_id = ?1",
                rusqlite::params![turn_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .map_err(anyhow::Error::from)
    })
    .unwrap()
}

fn count(db: &RuntimeDb, sql: &str, turn_id: &str) -> i64 {
    db.with_read(|connection| {
        connection
            .query_row(sql, rusqlite::params![turn_id], |row| row.get(0))
            .map_err(anyhow::Error::from)
    })
    .unwrap()
}

fn count_all(db: &RuntimeDb, sql: &str) -> i64 {
    db.with_read(|connection| {
        connection
            .query_row(sql, [], |row| row.get(0))
            .map_err(anyhow::Error::from)
    })
    .unwrap()
}

#[test]
fn delete_turn_removes_exclusive_content_and_is_idempotent() -> Result<()> {
    let (_dir, db) = database()?;
    seed_agent_state(&db)?;
    seed_turn(&db, "turn-a", 1)?;
    seed_turn(&db, "turn-b", 2)?;
    seed_turn(&db, "turn-c", 3)?;

    let preview = preview_turn_content_deletion(&db, "agent-a", "turn-b")?.unwrap();
    assert_eq!(preview.input_count, 1);
    assert_eq!(preview.brief_count, 1);
    assert_eq!(preview.tool_execution_count, 1);
    assert!(!preview.already_deleted);

    let now = Utc::now();
    let deletion =
        delete_turn_content(&db, "agent-a", "turn-b", Some(1), now)?.expect("deletion succeeds");
    assert!(!deletion.already_deleted);
    assert_eq!(deletion.removed_evidence, 3);

    // Exclusive rows are gone; neighbors untouched.
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM messages WHERE turn_id = ?1",
            "turn-b"
        ),
        0
    );
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM briefs WHERE turn_id = ?1",
            "turn-b"
        ),
        0
    );
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM tool_executions WHERE turn_id = ?1",
            "turn-b"
        ),
        0
    );
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM conversation_source_revisions WHERE turn_id = ?1",
            "turn-b"
        ),
        0
    );
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM messages WHERE turn_id = ?1",
            "turn-a"
        ),
        1
    );
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM messages WHERE turn_id = ?1",
            "turn-c"
        ),
        1
    );

    // Marker + erased payload keep identity, activation ids, and timing.
    let (deleted_at, payload) = turn_row(&db, "turn-b");
    let deleted_at = deleted_at.expect("marker set");
    let record: holon_domain::TurnRecord = serde_json::from_str(&payload).unwrap();
    assert!(record.idle_input_batch.as_ref().unwrap().items[0]
        .rendered
        .is_empty());
    assert_eq!(
        record
            .idle_input_batch
            .as_ref()
            .unwrap()
            .activation_id
            .as_deref(),
        Some("act-b")
    );
    assert!(record.terminal.as_ref().unwrap().reason.is_none());
    assert_eq!(record.turn_index, 2);
    // The activation trigger keeps its derived edge for the surviving payload.
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM turn_activation_attachments WHERE turn_id = ?1",
            "turn-b"
        ),
        1
    );

    // Retained-row scrubbing, audit trail, outbox, artifact queue.
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM audit_events WHERE kind = 'turn_content_deleted' \
             AND json_extract(data_json, '$.data.turn_id') = ?1",
            "turn-b"
        ),
        1
    );
    // The Message and the Brief are memory index sources; the tool execution
    // row is removed without an index tombstone.
    assert_eq!(
        count_all(
            &db,
            "SELECT COUNT(*) FROM runtime_index_outbox WHERE operation = 'delete' \
         AND reason = 'turn_content_deleted'",
        ),
        2
    );
    assert_eq!(
        count_all(
            &db,
            "SELECT COUNT(*) FROM runtime_index_outbox WHERE source_ref LIKE 'tool_execution:%'",
        ),
        0
    );
    assert_eq!(
        count_all(
            &db,
            "SELECT COUNT(*) FROM pending_artifact_deletions WHERE relative_path = 'tool-artifacts/turn-b.log'",
        ),
        1
    );
    // Working memory: epoch bumped, builder that named turn-b reset.
    let (epoch, alias, builder): (i64, Option<String>, Option<String>) = db
        .with_read(|connection| {
            connection
                .query_row(
                    "SELECT json_extract(payload_json, '$.working_memory.compression_epoch'), \
                            json_extract(payload_json, '$.working_memory.active_episode_id'), \
                            json_extract(payload_json, '$.working_memory.active_episode_builder') \
                     FROM agent_states WHERE agent_id = 'agent-a'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .map_err(anyhow::Error::from)
        })
        .unwrap();
    assert_eq!(epoch, 5);
    assert!(alias.is_none());
    assert!(builder.is_none());

    // Idempotent retry keeps the first timestamp.
    let retry =
        delete_turn_content(&db, "agent-a", "turn-b", None, Utc::now())?.expect("retry succeeds");
    assert!(retry.already_deleted);
    assert_eq!(retry.content_deleted_at, deleted_at);
    Ok(())
}

#[test]
fn delete_turn_keeps_canonical_message_prune_revision() -> Result<()> {
    let (_dir, db) = database()?;
    seed_agent_state(&db)?;
    seed_turn(&db, "turn-erased", 1)?;
    db.transaction(|tx| {
        tx.execute(
            "UPDATE messages SET identity_incarnation=1, input_evidence_revision=3
             WHERE evidence_id='m-turn-erased'",
            [],
        )?;
        Ok(())
    })?;

    delete_turn_content(&db, "agent-a", "turn-erased", None, Utc::now())?.expect("deletes");

    db.with_read(|connection| {
        assert_eq!(
            connection.query_row(
                "SELECT prune_revision FROM input_evidence_prune_tombstones
                 WHERE agent_id='agent-a' AND identity_incarnation=1
                   AND family='message' AND record_id='m-turn-erased'",
                [],
                |row| row.get::<_, i64>(0),
            )?,
            4
        );
        Ok(())
    })
}

#[test]
fn delete_turn_erases_existing_and_new_transcript_prune_relations() -> Result<()> {
    let (_dir, db) = database()?;
    seed_agent_state(&db)?;
    seed_turn(&db, "turn-erased", 1)?;
    seed_turn(&db, "turn-kept", 2)?;
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO transcript_entries
               (evidence_id,agent_id,turn_id,created_at,kind,payload_json,
                identity_incarnation,input_evidence_revision)
             VALUES ('live','agent-a','turn-erased',?1,'assistant_round','{}',1,3)",
            [TIME],
        )?;
        tx.execute_batch(
            "INSERT INTO input_evidence_prune_tombstones
               (agent_id,identity_incarnation,family,record_id,prune_revision,related_turn_id)
             VALUES ('agent-a',1,'transcript','retained-erased',2,'turn-erased'),
                    ('agent-a',1,'transcript','retained-kept',2,'turn-kept'),
                    ('agent-b',1,'transcript','foreign',2,'turn-erased');",
        )?;
        Ok(())
    })?;

    delete_turn_content(&db, "agent-a", "turn-erased", None, Utc::now())?.expect("deletes");

    db.with_read(|connection| {
        let tombstones = connection
            .prepare(
                "SELECT record_id,prune_revision,related_turn_id FROM input_evidence_prune_tombstones
                 WHERE family='transcript' ORDER BY record_id",
            )?
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, u64>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(
            tombstones,
            [
                ("foreign".into(), 2, Some("turn-erased".into())),
                ("live".into(), 4, None),
                ("retained-erased".into(), 2, None),
                ("retained-kept".into(), 2, Some("turn-kept".into())),
            ]
        );
        assert!(!connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM transcript_entries WHERE evidence_id='live')",
            [],
            |r| r.get::<_, bool>(0),
        )?);
        Ok(())
    })
}

#[test]
fn delete_turn_rejects_active_and_shared_content() -> Result<()> {
    let (_dir, db) = database()?;
    seed_agent_state(&db)?;
    seed_turn(&db, "turn-x", 1)?;

    // Active execution: terminal cleared.
    db.transaction(|tx| {
        tx.execute(
            "UPDATE turn_records SET terminal_kind = NULL, completed_at = NULL \
             WHERE turn_id = 'turn-x'",
            [],
        )?;
        Ok(())
    })?;
    let error = delete_turn_content(&db, "agent-a", "turn-x", None, Utc::now())?.unwrap_err();
    assert_eq!(
        error,
        TurnContentDeletionError::Conflict(TurnContentDeletionConflict::ActiveExecution)
    );
    db.transaction(|tx| {
        tx.execute(
            "UPDATE turn_records SET terminal_kind = 'completed', completed_at = ?1 \
             WHERE turn_id = 'turn-x'",
            rusqlite::params![TIME],
        )?;
        Ok(())
    })?;

    // Shared content: the activity spine attributes our message to another turn.
    seed_turn(&db, "turn-y", 2)?;
    db.transaction(|tx| {
        tx.execute(
            "UPDATE conversation_source_revisions \
             SET turn_id = 'turn-y', activity_seq = 999 \
             WHERE source_kind = 'operator' AND source_id = 'm-turn-x'",
            [],
        )?;
        Ok(())
    })?;
    let error = delete_turn_content(&db, "agent-a", "turn-x", None, Utc::now())?.unwrap_err();
    assert_eq!(
        error,
        TurnContentDeletionError::Conflict(TurnContentDeletionConflict::SharedContent)
    );

    // Rejections deleted nothing.
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM messages WHERE turn_id = ?1",
            "turn-x"
        ),
        1
    );
    assert!(turn_row(&db, "turn-x").0.is_none());

    // Revision mismatch rejects before mutation.
    let error = delete_turn_content(&db, "agent-a", "turn-y", Some(99), Utc::now())?.unwrap_err();
    assert_eq!(
        error,
        TurnContentDeletionError::Conflict(TurnContentDeletionConflict::RevisionConflict)
    );

    // Unknown turn: typed not-found, body-free.
    let error = delete_turn_content(&db, "agent-a", "turn-missing", None, Utc::now())?.unwrap_err();
    assert_eq!(error, TurnContentDeletionError::NotFound);
    Ok(())
}

#[test]
fn delete_turn_invalidates_covering_episodes() -> Result<()> {
    let (_dir, db) = database()?;
    seed_agent_state(&db)?;
    seed_turn(&db, "turn-b", 2)?;
    db.transaction(|tx| {
        // Interval-covering episode without source turn ids (hard-capped shape).
        tx.execute(
            "INSERT INTO context_episode_anchors
               (episode_id, agent_id, workspace_id, boundary_reason,
                start_turn_index, end_turn_index, started_at, ended_at, payload_json)
             VALUES ('ep-1', 'agent-a', 'agent_home:agent-a', 'work_switch',
                     1, 3, ?1, ?1, ?2)",
            rusqlite::params![
                TIME,
                serde_json::json!({
                    "id": "ep-1", "agent_id": "agent-a",
                    "workspace_id": "agent_home:agent-a",
                    "created_at": TIME, "finalized_at": TIME,
                    "start_turn_index": 1, "end_turn_index": 3,
                    "boundary_reason": "work_switch", "source_turn_ids": []
                })
                .to_string()
            ],
        )?;
        // Disjoint episode stays.
        tx.execute(
            "INSERT INTO context_episode_anchors
               (episode_id, agent_id, workspace_id, boundary_reason,
                start_turn_index, end_turn_index, started_at, ended_at, payload_json)
             VALUES ('ep-2', 'agent-a', 'agent_home:agent-a', 'work_switch',
                     5, 6, ?1, ?1, ?2)",
            rusqlite::params![
                TIME,
                serde_json::json!({
                    "id": "ep-2", "agent_id": "agent-a",
                    "workspace_id": "agent_home:agent-a",
                    "created_at": TIME, "finalized_at": TIME,
                    "start_turn_index": 5, "end_turn_index": 6,
                    "boundary_reason": "work_switch", "source_turn_ids": []
                })
                .to_string()
            ],
        )?;
        Ok(())
    })?;
    let deletion =
        delete_turn_content(&db, "agent-a", "turn-b", None, Utc::now())?.expect("deletes");
    assert_eq!(deletion.invalidated_episodes, 1);
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM context_episode_anchors WHERE episode_id = ?1",
            "ep-1"
        ),
        0
    );
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM context_episode_anchors WHERE episode_id = ?1",
            "ep-2"
        ),
        1
    );
    Ok(())
}

fn queue_entry(message_id: &str, status: &str, origin_kind: &str) -> String {
    serde_json::json!({
        "message_id": message_id,
        "agent_id": "agent-a",
        "priority": "normal",
        "status": status,
        "created_at": TIME,
        "updated_at": TIME
    })
    .to_string()
    .replace("__ORIGIN__", origin_kind)
}

fn seed_queue(db: &RuntimeDb, message_id: &str, status: &str, origin_kind: &str) -> Result<()> {
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO queue_entries
               (message_id, agent_id, priority, status, created_at, updated_at, payload_json)
             VALUES (?1, 'agent-a', 'normal', ?2, ?3, ?3, ?4)",
            rusqlite::params![
                message_id,
                status,
                TIME,
                queue_entry(message_id, status, origin_kind)
            ],
        )?;
        tx.execute(
            "INSERT INTO messages
               (evidence_id, agent_id, turn_id, message_id, created_at, kind, payload_json)
             VALUES (?1, 'agent-a', NULL, ?1, ?2, 'operator_prompt', ?3)",
            rusqlite::params![
                message_id,
                TIME,
                serde_json::json!({"id": message_id, "origin": {"kind": origin_kind}}).to_string()
            ],
        )?;
        Ok(())
    })
}

#[test]
fn withdraw_input_cas_idempotency_and_conflicts() -> Result<()> {
    use super::input_withdrawal::{withdraw_input, InputWithdrawalError};

    let (_dir, db) = database()?;
    seed_queue(&db, "m-queued", "queued", "operator")?;
    seed_queue(&db, "m-claimed", "dequeued", "operator")?;
    seed_queue(&db, "m-system", "queued", "system")?;

    // Withdrawal wins the CAS from queued.
    let withdrawal = withdraw_input(&db, "agent-a", "m-queued", Utc::now())?.expect("withdraws");
    assert!(withdrawal.first_withdrawal);
    let status: String = db
        .with_read(|connection| {
            connection
                .query_row(
                    "SELECT status FROM queue_entries WHERE message_id = 'm-queued'",
                    [],
                    |row| row.get(0),
                )
                .map_err(anyhow::Error::from)
        })
        .unwrap();
    assert_eq!(status, "withdrawn");
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM messages WHERE evidence_id = ?1",
            "m-queued"
        ),
        0
    );

    // Retry is idempotent even though the messages row is gone.
    let retry = withdraw_input(&db, "agent-a", "m-queued", Utc::now())?.expect("idempotent");
    assert!(!retry.first_withdrawal);
    assert_eq!(retry.withdrawn_at, withdrawal.withdrawn_at);

    // Claimed input conflicts instead of racing the claim.
    let error = withdraw_input(&db, "agent-a", "m-claimed", Utc::now())?.unwrap_err();
    assert!(matches!(error, InputWithdrawalError::AlreadyClaimed { .. }));

    // Non-operator input is out of scope.
    let error = withdraw_input(&db, "agent-a", "m-system", Utc::now())?.unwrap_err();
    assert_eq!(error, InputWithdrawalError::NotOperatorInput);

    // Unknown message id is a typed not-found.
    let error = withdraw_input(&db, "agent-a", "m-missing", Utc::now())?.unwrap_err();
    assert_eq!(error, InputWithdrawalError::NotFound);
    let _ = Priority::Normal;
    Ok(())
}

#[test]
fn deletion_and_withdrawal_reach_change_stream() -> Result<()> {
    use holon_domain::conversation::ConversationChange;

    let (_dir, db) = database()?;
    seed_agent_identity(&db)?;
    seed_agent_state(&db)?;
    seed_turn(&db, "turn-a", 1)?;
    seed_turn(&db, "turn-b", 2)?;
    seed_queue(&db, "m-w", "queued", "operator")?;

    // Baseline cursor: the head seq before any deletion event exists.
    let before = db
        .conversation()
        .change_batch("agent-a", None, 50, 50, "operator", "operator")?
        .expect("agent identity resolves");
    let cursor = before.checkpoint.clone();

    delete_turn_content(&db, "agent-a", "turn-b", None, Utc::now())?.expect("deletes");
    super::input_withdrawal::withdraw_input(&db, "agent-a", "m-w", Utc::now())?.expect("withdraws");

    // Another client's incremental read from the old cursor must observe
    // both facts: the audit events carry allocated sequence numbers.
    let batch = db
        .conversation()
        .change_batch("agent-a", Some(&cursor), 50, 50, "operator", "operator")?
        .expect("agent identity resolves");
    let placeholder = batch
        .changes
        .iter()
        .find_map(|change| match change {
            ConversationChange::TurnSummaryUpsert { turn } if turn.turn_id == "turn-b" => {
                Some(turn)
            }
            _ => None,
        })
        .expect("deletion reaches the change stream as a placeholder upsert");
    assert!(placeholder.content_deleted);
    assert!(placeholder.inputs.is_empty());
    assert!(
        batch.changes.iter().any(
            |change| matches!(change, ConversationChange::OperatorRemove { message_id, .. }
                if message_id == "m-w")
        ),
        "withdrawal reaches the change stream as an OperatorRemove"
    );
    Ok(())
}

#[test]
fn pending_artifact_fence_is_agent_scoped() -> Result<()> {
    let (_dir, db) = database()?;
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO pending_artifact_deletions (agent_id, relative_path, created_at)
             VALUES ('agent-b', 'tool-artifacts/shared.log', ?1)",
            rusqlite::params![TIME],
        )?;
        Ok(())
    })?;
    // The queue key is (agent_id, relative_path): another agent's pending
    // deletion of the same relative path must not fence this agent's file.
    assert!(!pending_artifact_deletion_exists(
        &db,
        Some("agent-a"),
        "tool-artifacts/shared.log"
    )?);
    assert!(pending_artifact_deletion_exists(
        &db,
        Some("agent-b"),
        "tool-artifacts/shared.log"
    )?);
    // An unattributable legacy alias keeps the fail-closed cross-agent check.
    assert!(pending_artifact_deletion_exists(
        &db,
        None,
        "tool-artifacts/shared.log"
    )?);
    Ok(())
}

#[test]
fn pending_artifact_unlink_is_current_yields_only_to_open_deletion_jobs() -> Result<()> {
    let (_dir, db) = database()?;
    seed_agent_identity(&db)?;
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO pending_artifact_deletions (agent_id, relative_path, created_at)
             VALUES ('agent-a', 'task-output/x.log', ?1)",
            rusqlite::params![TIME],
        )?;
        tx.execute(
            "INSERT INTO agent_deletion_jobs
               (deletion_id, agent_id, status, phase, created_at, updated_at, payload_json)
             VALUES ('del-open', 'agent-a', 'running', 'index', ?1, ?1, '{}')",
            rusqlite::params![TIME],
        )?;
        Ok(())
    })?;
    let listed = pending_artifact_deletions(&db)?;
    let item = listed.first().expect("queued row");

    // An open whole-agent deletion durably owns the queue row.
    assert!(!pending_artifact_unlink_is_current(&db, item)?);

    // A terminal abandoned job releases the row to the per-file worker.
    db.connection()?.execute(
        "UPDATE agent_deletion_jobs SET status = 'abandoned' WHERE deletion_id = 'del-open'",
        [],
    )?;
    assert!(pending_artifact_unlink_is_current(&db, item)?);

    // A generation bump makes the previously listed item stale, even
    // without any deletion job.
    db.connection()?.execute(
        "UPDATE agent_identities SET payload_json = ?1 WHERE agent_id = 'agent-a'",
        rusqlite::params![serde_json::json!({"incarnation": 2}).to_string()],
    )?;
    assert!(!pending_artifact_unlink_is_current(&db, item)?);

    // Back on the current generation with no open job, the row is actionable.
    db.connection()?.execute(
        "UPDATE agent_identities SET payload_json = ?1 WHERE agent_id = 'agent-a'",
        rusqlite::params![serde_json::json!({"incarnation": 1}).to_string()],
    )?;
    db.connection()?.execute(
        "DELETE FROM agent_deletion_jobs WHERE deletion_id = 'del-open'",
        [],
    )?;
    assert!(pending_artifact_unlink_is_current(&db, item)?);
    Ok(())
}

#[test]
fn archive_admission_preserves_turn_deletion_snapshot() -> Result<()> {
    use super::evidence::upsert_agent_identity_tx;
    use crate::types::{
        AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility,
    };

    for archive in [true, false] {
        let (dir, db) = database()?;
        let identity = AgentIdentityRecord::new(
            "agent-a",
            AgentKind::Named,
            AgentVisibility::Public,
            AgentOwnership::SelfOwned,
            AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        db.transaction(|tx| upsert_agent_identity_tx(tx, &identity))?;
        seed_agent_state(&db)?;
        seed_turn(&db, "turn-before", 1)?;
        seed_turn(&db, "turn-after", 2)?;

        let now = Utc::now();
        let before = delete_turn_content(&db, "agent-a", "turn-before", None, now)?
            .expect("deletion before admission succeeds");
        let (_, _, created) = db.agent_deletions().begin_with_archive(
            "agent-a",
            identity.revision,
            "operator",
            false,
            archive.then_some(dir.path()),
        )?;
        assert!(created);

        let retry = delete_turn_content(&db, "agent-a", "turn-before", None, now)?
            .expect("retry of a committed deletion remains idempotent");
        assert!(retry.already_deleted);
        assert_eq!(retry.content_deleted_at, before.content_deleted_at);
        assert_eq!(retry.revision, before.revision);

        let exclusions = pending_artifact_archive_exclusions(&db, "agent-a")?;
        assert!(exclusions.contains(std::path::Path::new("tool-artifacts/turn-before.log")));
        let late = delete_turn_content(&db, "agent-a", "turn-after", None, now)?;
        if archive {
            assert!(matches!(
                late,
                Err(TurnContentDeletionError::Conflict(
                    TurnContentDeletionConflict::AgentArchiveInProgress
                ))
            ));
            assert!(turn_row(&db, "turn-after").0.is_none());
            assert_eq!(
                pending_artifact_archive_exclusions(&db, "agent-a")?,
                exclusions
            );
        } else {
            assert!(
                !late
                    .expect("purge-only job has no archive to fence")
                    .already_deleted
            );
        }
    }
    Ok(())
}

#[test]
fn shared_artifact_paths_stay_until_last_referencing_turn() -> Result<()> {
    let (_dir, db) = database()?;
    seed_agent_state(&db)?;
    seed_turn(&db, "turn-a", 1)?;
    seed_turn(&db, "turn-b", 2)?;
    // turn-a's tool payload references the artifact produced by turn-b.
    // Keep turn-a's own artifact as its output so both paths stay referenced
    // by this payload: a replaced reference would orphan turn-a's own file.
    db.transaction(|tx| {
        tx.execute(
            "UPDATE tool_executions
                SET payload_json = json_set(payload_json,
                                            '$.input.path', 'tool-artifacts/turn-b.log',
                                            '$.output.path', 'tool-artifacts/turn-a.log')
              WHERE turn_id = 'turn-a'",
            [],
        )?;
        Ok(())
    })?;

    delete_turn_content(&db, "agent-a", "turn-b", None, Utc::now())?.expect("deletes");
    assert_eq!(
        count_all(
            &db,
            "SELECT COUNT(*) FROM pending_artifact_deletions
              WHERE relative_path = 'tool-artifacts/turn-b.log'"
        ),
        0,
        "a path still referenced by a surviving turn is not enqueued"
    );

    // Deleting the last referencing turn unlinks the shared file.
    delete_turn_content(&db, "agent-a", "turn-a", None, Utc::now())?.expect("deletes");
    assert_eq!(
        count_all(
            &db,
            "SELECT COUNT(*) FROM pending_artifact_deletions
              WHERE relative_path = 'tool-artifacts/turn-b.log'"
        ),
        1
    );
    assert_eq!(
        count_all(
            &db,
            "SELECT COUNT(*) FROM pending_artifact_deletions
              WHERE relative_path = 'tool-artifacts/turn-a.log'"
        ),
        1
    );
    Ok(())
}

/// RFC test-matrix item 5: deleting the turn that produced a WorkItem's
/// formal completion report succeeds; the WorkItem stays `Completed`, keeps
/// its provenance markers, and still re-renders the report after a restart.
#[test]
fn delete_turn_of_completion_report_keeps_work_item_deliverable() -> Result<()> {
    use holon_domain::WorkItemState;

    let (directory, db) = database()?;
    seed_agent_state(&db)?;
    seed_turn(&db, "turn-a", 1)?;
    seed_turn(&db, "turn-b", 2)?;
    seed_turn(&db, "turn-c", 3)?;
    let work_item = seed_completion_report(&db, "turn-b", 2)?;

    let before = row(
        &db,
        "SELECT * FROM work_items WHERE work_item_id = ?1",
        WORK_ITEM_ID,
    );
    let report = report_brief_in(&db)?.expect("result Brief readable before deletion");
    assert_eq!(report.text, COMPLETION_REPORT);

    let preview = preview_turn_content_deletion(&db, "agent-a", "turn-b")?.unwrap();
    assert_eq!(preview.brief_count, 1);
    let now = Utc::now();
    let deletion = delete_turn_content(&db, "agent-a", "turn-b", Some(1), now)?
        .expect("a completion-report turn is deletable");
    assert_eq!(deletion.removed_evidence, 3);

    // The original Brief is pruned as turn content; the old reference must
    // not return a report copy.
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM briefs WHERE turn_id = ?1",
            "turn-b"
        ),
        0
    );
    assert!(report_brief_in(&db)?.is_none());

    // The deliverable is untouched column by column: `Completed`, the
    // `result_brief_id` provenance marker, and `result_summary` all stay.
    assert_eq!(
        row(
            &db,
            "SELECT * FROM work_items WHERE work_item_id = ?1",
            WORK_ITEM_ID
        ),
        before
    );
    assert_eq!(
        db.work_items().latest(WORK_ITEM_ID)?,
        Some(work_item.clone())
    );

    // Restart: the WorkItem still renders its report from `result_summary`
    // without re-reading the pruned Brief.
    drop(db);
    let path = directory.path().join("runtime.sqlite");
    let lock = directory.path().join("runtime.lock");
    let db = RuntimeDb::open_and_migrate(&path, &lock)?;
    let reopened = db
        .work_items()
        .latest(WORK_ITEM_ID)?
        .expect("completed WorkItem survives restart");
    assert_eq!(reopened, work_item);
    assert_eq!(reopened.state, WorkItemState::Completed);
    assert_eq!(reopened.result_summary.as_deref(), Some(COMPLETION_REPORT));
    assert_eq!(reopened.result_brief_id.as_deref(), Some("b-turn-b"));
    assert!(report_brief_in(&db)?.is_none());

    // Idempotent retry keeps the first timestamp and leaves the row alone.
    let retry =
        delete_turn_content(&db, "agent-a", "turn-b", None, Utc::now())?.expect("retry succeeds");
    assert!(retry.already_deleted);
    assert_eq!(retry.content_deleted_at, deletion.content_deleted_at);
    assert_eq!(
        row(
            &db,
            "SELECT * FROM work_items WHERE work_item_id = ?1",
            WORK_ITEM_ID
        ),
        before
    );
    Ok(())
}

/// RFC test-matrix item 4 (WorkItem activity side): the same WorkItem ran
/// tool calls in A/B/C; deleting B removes only B's calls from the WorkItem's
/// activity history, while A/C's calls and the WorkItem's business state stay.
#[test]
fn delete_turn_keeps_sibling_tool_calls_of_same_work_item() -> Result<()> {
    use holon_domain::WorkItemState;

    let (_dir, db) = database()?;
    seed_agent_state(&db)?;
    seed_turn(&db, "turn-a", 1)?;
    seed_turn(&db, "turn-b", 2)?;
    seed_turn(&db, "turn-c", 3)?;
    db.work_items()
        .insert_new(&work_item(WorkItemState::Open, "turn-b"))?;
    db.transaction(|tx| {
        tx.execute(
            "UPDATE tool_executions SET work_item_id = ?1
              WHERE turn_id IN ('turn-a', 'turn-b', 'turn-c')",
            rusqlite::params![WORK_ITEM_ID],
        )?;
        Ok(())
    })?;
    let before = row(
        &db,
        "SELECT * FROM work_items WHERE work_item_id = ?1",
        WORK_ITEM_ID,
    );

    delete_turn_content(&db, "agent-a", "turn-b", None, Utc::now())?.expect("deletes");

    // Only turn-b's call left the WorkItem's activity history.
    assert_eq!(
        count(
            &db,
            "SELECT COUNT(*) FROM tool_executions WHERE turn_id = ?1",
            "turn-b"
        ),
        0
    );
    let remaining: Vec<String> = db.with_read(|connection| {
        let mut statement = connection.prepare(
            "SELECT evidence_id FROM tool_executions
              WHERE work_item_id = ?1 ORDER BY evidence_id",
        )?;
        let rows = statement
            .query_map(rusqlite::params![WORK_ITEM_ID], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows)
    })?;
    assert_eq!(remaining, ["t-turn-a", "t-turn-c"]);
    // A/C keep their association with the WorkItem.
    assert_eq!(
        count_all(
            &db,
            "SELECT COUNT(*) FROM tool_executions WHERE work_item_id IS NULL"
        ),
        0
    );
    assert_eq!(
        row(
            &db,
            "SELECT * FROM work_items WHERE work_item_id = ?1",
            WORK_ITEM_ID
        ),
        before
    );
    assert_eq!(
        db.work_items().latest(WORK_ITEM_ID)?.unwrap().state,
        WorkItemState::Open
    );
    Ok(())
}

/// RFC test-matrix item 12: deleting a turn never cancels timers or any
/// other background-task lifecycle state; timers keep their own lifecycle.
#[test]
fn delete_turn_leaves_timers_untouched() -> Result<()> {
    let (_dir, db) = database()?;
    seed_agent_state(&db)?;
    seed_turn(&db, "turn-a", 1)?;
    seed_turn(&db, "turn-b", 2)?;
    let timer = holon_domain::TimerRecord {
        id: "timer-1".to_owned(),
        agent_id: "agent-a".to_owned(),
        created_at: fixture_time(),
        duration_ms: 60_000,
        interval_ms: None,
        repeat: false,
        status: holon_domain::TimerStatus::Active,
        content: holon_domain::TimerContent {
            title: None,
            instruction: Some("recheck the merge".to_owned()),
        },
        next_fire_at: Some(fixture_time() + chrono::Duration::milliseconds(60_000)),
        last_fired_at: None,
        fire_count: 0,
        paused_remaining_ms: None,
        schedule_generation: 0,
        calendar: None,
    };
    db.transaction(|tx| super::repositories::upsert_timer_tx(tx, &timer))?;
    let before = row(&db, "SELECT * FROM timers WHERE timer_id = ?1", "timer-1");

    delete_turn_content(&db, "agent-a", "turn-b", None, Utc::now())?.expect("deletes");

    // Column-complete: status, next_fire_at, and payload stay exactly as
    // seeded; the timer was not cancelled, paused, or consumed.
    assert_eq!(
        row(&db, "SELECT * FROM timers WHERE timer_id = ?1", "timer-1"),
        before
    );
    let after = db
        .transaction(|tx| super::repositories::timer_tx(tx, "timer-1"))?
        .expect("timer stays readable");
    assert_eq!(after.status, holon_domain::TimerStatus::Active);
    assert_eq!(after.next_fire_at, timer.next_fire_at);
    Ok(())
}

#[test]
fn deleted_turn_reads_keep_placeholder_without_bodies() -> Result<()> {
    let (_dir, db) = database()?;
    seed_agent_state(&db)?;
    seed_turn(&db, "turn-a", 1)?;
    seed_turn(&db, "turn-b", 2)?;
    let attribution = holon_domain::execution_protocol::TurnAttribution {
        work_item_id: None,
        interaction_id: Some("interaction-b".into()),
    };
    db.transaction(|tx| {
        let payload: String = tx.query_row(
            "SELECT payload_json FROM turn_records WHERE turn_id = 'turn-b'",
            [],
            |row| row.get(0),
        )?;
        let mut record: holon_domain::TurnRecord = serde_json::from_str(&payload)?;
        record.owner = Some(holon_domain::TurnOwner::Conversation {
            interaction_id: "interaction-b".into(),
        });
        record.attribution = Some(attribution.clone());
        tx.execute(
            "UPDATE turn_records SET payload_json = ?1, owner_kind = 'conversation',
                 owner_id = 'interaction-b' WHERE turn_id = 'turn-b'",
            [serde_json::to_string(&record)?],
        )?;
        Ok(())
    })?;

    let before = db.with_read(|connection| {
        holon_storage::conversation::summary_page_in(connection, "agent-a", 10, None, None)
    })?;
    let before_turn_b = before
        .turns
        .iter()
        .find(|turn| turn.turn_id == "turn-b")
        .expect("turn-b present before deletion");
    assert!(!before_turn_b.content_deleted);
    assert_eq!(before_turn_b.inputs.len(), 1);
    assert_eq!(before_turn_b.brief_ids.len(), 1);

    delete_turn_content(&db, "agent-a", "turn-b", None, Utc::now())?.expect("deletes");

    let erased = db.with_read(|connection| {
        let payload: String = connection.query_row(
            "SELECT payload_json FROM turn_records WHERE turn_id = 'turn-b'",
            [],
            |row| row.get(0),
        )?;
        Ok(serde_json::from_str::<holon_domain::TurnRecord>(&payload)?)
    })?;
    assert_eq!(erased.attribution, Some(attribution));
    assert!(erased.idle_input_batch.unwrap().items[0]
        .rendered
        .is_empty());

    let after = db.with_read(|connection| {
        holon_storage::conversation::summary_page_in(connection, "agent-a", 10, None, None)
    })?;
    let placeholder = after
        .turns
        .iter()
        .find(|turn| turn.turn_id == "turn-b")
        .expect("deleted turn keeps its summary slot");
    assert!(placeholder.content_deleted);
    assert!(placeholder.inputs.is_empty());
    assert!(placeholder.brief_ids.is_empty());
    assert_eq!(
        placeholder.result,
        holon_domain::conversation::ResultState::Deleted
    );
    assert_eq!(
        placeholder.detail_coverage,
        holon_domain::conversation::DetailCoverage::Unavailable {
            reason: holon_domain::conversation::DetailCoverageReason::ContentDeleted
        }
    );
    assert!(placeholder.settled);
    // The neighbor keeps hydrated bodies.
    let neighbor = after
        .turns
        .iter()
        .find(|turn| turn.turn_id == "turn-a")
        .expect("turn-a present");
    assert!(!neighbor.content_deleted);
    assert_eq!(neighbor.inputs.len(), 1);

    // Activity reads for the deleted turn return an empty body-free page.
    let activities = db.with_read(|connection| {
        holon_storage::conversation::activities_in(connection, "agent-a", "turn-b", 10, None, None)
    })?;
    let activities = activities.expect("activity page resolves");
    assert!(activities.activities.is_empty());
    assert_eq!(
        activities.coverage,
        holon_domain::conversation::DetailCoverage::Unavailable {
            reason: holon_domain::conversation::DetailCoverageReason::ContentDeleted
        }
    );
    Ok(())
}

#[test]
fn delete_turn_ignores_external_absolute_paths_with_managed_suffix_collision() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&state_dir)?;
    let db = RuntimeDb::open_and_migrate(
        state_dir.join("runtime.sqlite"),
        state_dir.join("runtime.lock"),
    )?;

    let agent_a_artifacts = dir
        .path()
        .join("agents")
        .join("agent-a")
        .join("tool-artifacts");
    let agent_b_artifacts = dir
        .path()
        .join("agents")
        .join("agent-b")
        .join("tool-artifacts");
    std::fs::create_dir_all(&agent_a_artifacts)?;
    std::fs::create_dir_all(&agent_b_artifacts)?;
    std::fs::write(agent_a_artifacts.join("collision.log"), "agent-a private")?;
    std::fs::write(agent_a_artifacts.join("owned-abs.log"), "owned abs")?;
    std::fs::write(agent_a_artifacts.join("owned-rel.log"), "owned rel")?;
    std::fs::write(agent_b_artifacts.join("collision.log"), "agent-b private")?;

    seed_agent_state(&db)?;
    seed_turn(&db, "turn-a", 1)?;
    seed_turn(&db, "turn-b", 2)?;

    let owned_abs_path = agent_a_artifacts
        .join("owned-abs.log")
        .to_string_lossy()
        .into_owned();
    let other_agent_path = agent_b_artifacts
        .join("collision.log")
        .to_string_lossy()
        .into_owned();
    let payload = serde_json::json!({
        "tool_name": "ExecCommand",
        "status": "ok",
        "input": {
            "path": "/tmp/external-workspace/tool-artifacts/collision.log",
            "other_agent_path": other_agent_path,
        },
        "result": {
            "artifacts": [
                { "path": "/tmp/external-workspace/tool-artifacts/collision.log" },
                { "path": other_agent_path },
                { "path": owned_abs_path },
                { "path": "tool-artifacts/owned-rel.log" },
            ]
        }
    });
    db.transaction(|tx| {
        tx.execute(
            "INSERT INTO tool_executions
                (evidence_id, agent_id, turn_id, created_at, kind, payload_json)
             VALUES (?1, 'agent-a', 'turn-b', ?2, 'tool', ?3)",
            rusqlite::params![
                "exec-collision",
                fixture_time().to_rfc3339(),
                serde_json::to_string(&payload)?,
            ],
        )?;
        Ok(())
    })?;

    delete_turn_content(&db, "agent-a", "turn-b", None, Utc::now())?.expect("deletes");

    let mut pending: Vec<String> = pending_artifact_deletions(&db)?
        .into_iter()
        .map(|row| row.relative_path)
        .collect();
    pending.sort();
    assert_eq!(
        pending,
        vec![
            "tool-artifacts/owned-abs.log".to_string(),
            "tool-artifacts/owned-rel.log".to_string(),
            "tool-artifacts/turn-b.log".to_string(),
        ],
        "external workspace and other-agent paths must never fold into current agent's managed artifacts"
    );
    assert!(
        !pending_artifact_deletion_exists(&db, Some("agent-a"), "tool-artifacts/collision.log")?,
        "collision.log must not be fenced for deletion"
    );
    Ok(())
}
