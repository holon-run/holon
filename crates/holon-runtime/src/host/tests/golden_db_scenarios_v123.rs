//! v123 "interrupted-turn and revision drift" snapshot (#4716).
//!
//! Built from a real host-driven world (a completed Stub dispatch round,
//! then a business Stop and clean shutdown, then a real crash mid-dispatch
//! on a detached handle), then rewound from HEAD to v123 — v124 is a
//! DDL-free repair migration, so the rewind is exact — with the historical
//! drift shapes injected on top:
//!
//! - #4698: a crash mid-dispatch leaves an in-flight attempt bound to an
//!   open WorkItem whose durable `revision` advanced to 2 with per-revision
//!   attribution evidence, while the agent-side registration stayed at
//!   `source_revision` 1. Startup recovery must interrupt the attempt and
//!   converge the registration (PR #4705) so the agent still executes
//!   instead of fail-closing.
//! - #4675: a completed Turn whose frozen Turn input-evidence fingerprint
//!   still covers the pre-terminalization payload. The v124 repair must
//!   re-freeze it with byte-verified predicates.
//! - A deletion job parked in retry for a second agent.

use super::*;
use crate::runtime::tests::support::{
    context_config, controlled_clock, crash_interrupted_work_execution, isolate_test_user_home,
};
use crate::runtime_db::cold_fixture::{ColdFixtureEvidence, ColdFixtureWriter};
use crate::types::{
    AuthorityClass, BriefContentSource, BriefContentSourceRelation, BriefKind, BriefRecord,
    ControlAction, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
    QueueEntryStatus, TranscriptEntry, TranscriptEntryKind, TurnOwner, TurnRecord,
    TurnTerminalKind, TurnTerminalSummary, TurnTriggerSummary, WorkItemPlanStatus, WorkItemRecord,
    WorkItemState,
};
use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};

pub(super) const AGENT: &str = "golden-agent-v123";
pub(super) const DOOMED: &str = "golden-agent-v123-doomed";
pub(super) const FILE: &str = "v123_interrupted_turn_drift.sqlite";
pub(super) const PENDING: &str = "golden-pending-v123";
const CRASHED: &str = "golden-crashed-v123";
const WORK: &str = "golden-work-v123";
const TURN: &str = "golden-turn-v123";
pub(super) const SNAPSHOT_VERSION: i64 = 123;

async fn wait_processed(host: &RuntimeHost, message_id: &str) -> Result<()> {
    tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            let entry = host
                .runtime_db()
                .queue_entries()
                .latest(message_id)?
                .with_context(|| format!("queue entry {message_id}"))?;
            if entry.status == QueueEntryStatus::Processed {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await??;
    Ok(())
}

/// #4675 drift: the frozen Turn fingerprint still covers the pre-terminal
/// payload, exactly as terminalization without re-freeze left it.
fn inject_turn_fingerprint_drift(db: &crate::runtime_db::RuntimeDb) -> Result<()> {
    db.transaction(|tx| {
        let stripped: String = tx.query_row(
            "SELECT json_remove(payload_json, '$.terminal') FROM turn_records WHERE turn_id = ?1",
            [TURN],
            |row| row.get(0),
        )?;
        let stripped_bytes: i64 = tx.query_row(
            "SELECT length(CAST(json_remove(payload_json, '$.terminal') AS BLOB))
             FROM turn_records WHERE turn_id = ?1",
            [TURN],
            |row| row.get(0),
        )?;
        let mut hasher = Sha256::new();
        hasher.update(stripped.as_bytes());
        let digest = format!("{:x}", hasher.finalize());
        tx.execute(
            "UPDATE input_evidence_current
             SET content_digest = ?1,
                 fingerprint_json = json_set(
                   json_set(fingerprint_json, '$.payload_bytes', ?2),
                   '$.frozen_payload_digest', ?1)
             WHERE family = 'turn' AND record_id = ?3",
            params![digest, stripped_bytes, TURN],
        )?;
        Ok(())
    })
}

fn insert_deletion_job(connection: &Connection) -> Result<()> {
    let at = scenario_time();
    connection.execute(
        "INSERT INTO agent_deletion_jobs(
           deletion_id, agent_id, status, phase, created_at, updated_at, completed_at,
           payload_json, next_attempt_at
         ) VALUES(?1, ?2, 'retryable_failed', 'finalize', ?3, ?3, NULL, ?4, ?5)",
        params![
            "golden-deletion-v123",
            DOOMED,
            crate::runtime_db::repositories::timestamp(at),
            serde_json::json!({
                "deletion_id": "golden-deletion-v123",
                "agent_id": DOOMED,
                "status": "retryable_failed",
                "phase": "finalize",
                "synthetic": true,
            })
            .to_string(),
            crate::runtime_db::repositories::timestamp(at + chrono::Duration::days(365)),
        ],
    )?;
    Ok(())
}

/// Desensitization step: the host-driven world stamps the scenario's
/// tempdir into path-bearing columns. Rewrite them onto the stable
/// `/golden-home` placeholder so nothing machine-specific is checked in.
/// The crash phase writes through the real runtime APIs, so its audit
/// events, mutation receipts, and WorkItem plan-artifact path carry the
/// temp root too — and the digest-frozen views over those payloads (the
/// receipt result digest, the Work-domain alias) are recomputed over the
/// redacted bytes exactly as their original commit transactions left them.
/// Replay semantics are unchanged: the host re-derives agent homes from
/// its own config (`agent_data_dir`), and the recorded roots did not
/// exist at replay time either way.
fn redact_temp_paths(connection: &Connection, temp_root: &std::path::Path) -> Result<()> {
    let root = temp_root
        .to_str()
        .context("scenario home path must be UTF-8")?;
    const PLACEHOLDER: &str = "/golden-home";
    connection.execute(
        "UPDATE execution_root_entries
         SET filesystem_path = replace(filesystem_path, ?1, ?2),
             payload_json = replace(payload_json, ?1, ?2)",
        params![root, PLACEHOLDER],
    )?;
    connection.execute(
        "UPDATE workspace_entries
         SET workspace_anchor = replace(workspace_anchor, ?1, ?2),
             payload_json = replace(payload_json, ?1, ?2)",
        params![root, PLACEHOLDER],
    )?;
    connection.execute(
        "UPDATE agent_states SET payload_json = replace(payload_json, ?1, ?2)",
        params![root, PLACEHOLDER],
    )?;
    connection.execute(
        "UPDATE audit_events SET data_json = replace(data_json, ?1, ?2)",
        params![root, PLACEHOLDER],
    )?;
    // Work rows carry the plan-artifact path in both the column and the
    // payload, and the Work-domain alias freezes the digest and byte count
    // of the payload verbatim, so both are rewritten and re-frozen together.
    {
        let mut statement = connection.prepare(
            "SELECT work_item_id, payload_json FROM work_items WHERE instr(payload_json, ?1) > 0",
        )?;
        let rows: Vec<(String, String)> = statement
            .query_map(params![root], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        drop(statement);
        for (work_item_id, payload) in rows {
            let redacted = payload.replace(root, PLACEHOLDER);
            connection.execute(
                "UPDATE work_items
                 SET plan_artifact_path = replace(plan_artifact_path, ?1, ?2),
                     payload_json = ?3
                 WHERE work_item_id = ?4",
                params![root, PLACEHOLDER, redacted, work_item_id],
            )?;
            let mut hasher = Sha256::new();
            hasher.update(redacted.as_bytes());
            let digest = format!("{:x}", hasher.finalize());
            connection.execute(
                "UPDATE work_domain_records
                 SET content_digest = ?1,
                     fingerprint_json = json_set(fingerprint_json, '$.payload_bytes', ?2)
                 WHERE family = 'work' AND record_id = ?3",
                params![digest, i64::try_from(redacted.len())?, work_item_id],
            )?;
        }
    }
    // Receipts freeze result_digest over the serialized outcome; recompute
    // the digest over the redacted outcome exactly as the original commit
    // did, so replay receipt lookups still verify.
    {
        let mut statement = connection.prepare(
            "SELECT command_nonce, prepared_json, outcome_json, committed_at
             FROM input_mutation_receipts WHERE instr(outcome_json, ?1) > 0",
        )?;
        let rows: Vec<(String, String, String, String)> = statement
            .query_map(params![root], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        drop(statement);
        for (nonce, prepared_json, outcome_json, committed_at) in rows {
            let redacted = outcome_json.replace(root, PLACEHOLDER);
            let prepared: holon_domain::input_mutation_receipt::PreparedInputMutation =
                serde_json::from_str(&prepared_json)?;
            let outcome: crate::runtime_db::input_mutation_receipts::InputMutationOutcome =
                serde_json::from_str(&redacted)?;
            let committed: chrono::DateTime<chrono::Utc> =
                chrono::DateTime::parse_from_rfc3339(&committed_at)?.with_timezone(&chrono::Utc);
            let result_digest = holon_domain::input_mutation_receipt::canonical_result_digest(
                &prepared, &outcome, committed,
            )?;
            connection.execute(
                "UPDATE input_mutation_receipts
                 SET outcome_json = ?1, result_digest = ?2
                 WHERE command_nonce = ?3",
                params![redacted, result_digest, nonce],
            )?;
        }
    }
    Ok(())
}

pub(super) async fn regenerate(dir: &std::path::Path) -> Result<()> {
    let home = tempfile::tempdir()?;
    let state_dir = home.path().join("state");
    std::fs::create_dir_all(&state_dir)?;
    std::fs::write(
        home.path().join("config.json"),
        r#"{"model":{"default":"openai/gpt-5.4"}}"#,
    )?;
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
    config.user_home_dir = Some(home.path().to_path_buf());
    let host = RuntimeHost::new_with_provider(
        config,
        std::sync::Arc::new(StubProvider::new("golden v123 round")),
    )?;

    host.create_named_agent(AGENT, None).await?;
    host.create_named_agent(DOOMED, None).await?;

    // One real completed dispatch round on the live agent.
    let runtime = host.get_or_create_agent(AGENT).await?;
    let mut round = MessageEnvelope::new(
        AGENT,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("golden-operator".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "golden v123 real dispatch round".into(),
        },
    );
    round.id = "golden-round-v123".into();
    runtime.enqueue(round).await?;
    wait_processed(&host, "golden-round-v123").await?;
    drop(runtime);

    for agent in [AGENT, DOOMED] {
        host.control_public_agent(agent, ControlAction::Stop)
            .await
            .map_err(anyhow::Error::new)?;
    }
    host.shutdown().await?;

    // Cold fixture: the drift WorkItem plus a completed historical turn.
    // The #4698 crash round and the pre-queued input follow below through
    // the real runtime paths.
    let db = crate::runtime_db::RuntimeDb::open_and_migrate(
        state_dir.join("runtime.sqlite"),
        state_dir.join("runtime.lock"),
    )?;
    let writer = ColdFixtureWriter::new(&db, AGENT)?;
    let at = scenario_time();
    let mut work = WorkItemRecord::new(AGENT, "golden v123 drift objective", WorkItemState::Open);
    work.id = WORK.into();
    work.plan_status = WorkItemPlanStatus::Ready;
    work.created_at = at;
    work.updated_at = at;
    writer.insert_work(&work)?;

    let mut message = MessageEnvelope::new(
        AGENT,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("golden-operator".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "golden v123 historical prompt".into(),
        },
    );
    message.id = "golden-history-v123".into();
    message.created_at = at;
    message.work_item_id = Some(work.id.clone());
    let next_seq: i64 = {
        let connection = db.connection()?;
        let value = connection.query_row(
            "SELECT COALESCE(MAX(message_seq), 0) FROM messages WHERE agent_id = ?1",
            [AGENT],
            |row| row.get(0),
        )?;
        value
    };
    message.message_seq = Some(u64::try_from(next_seq)? + 1);
    // The historical Message must be qualified input evidence — alias plus
    // frozen record — exactly as a real dispatch would have left it. A raw
    // `append_message_tx` writes only the `messages` row, so cold start
    // rejects the turn's input reference as unprepared.
    writer.insert(ColdFixtureEvidence::Message(&message))?;
    let mut turn = TurnRecord::new(AGENT, TURN, 2);
    turn.current_work_item_id = Some(work.id.clone());
    turn.owner = Some(TurnOwner::WorkItem {
        work_item_id: work.id.clone(),
    });
    turn.trigger = Some(TurnTriggerSummary::from_message(&message));
    turn.input_message_ids = vec![message.id.clone()];
    turn.produced_brief_ids = vec!["golden-brief-v123".into()];
    turn.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Completed,
        reason: None,
        no_brief_reason: None,
        completed_at: at,
        duration_ms: 9,
    });
    writer.insert(ColdFixtureEvidence::Turn(&turn))?;
    let mut brief = BriefRecord::new(
        AGENT,
        BriefKind::Result,
        "golden v123 historical observation".to_owned(),
        Some(message.id.clone()),
        None,
    );
    brief.id = "golden-brief-v123".into();
    brief.turn_id = Some(TURN.into());
    brief.turn_index = Some(2);
    brief.work_item_id = Some(work.id.clone());
    brief.content_source = BriefContentSource::TranscriptEntry {
        entry_id: "golden-transcript-v123".into(),
        relation: BriefContentSourceRelation::Finalizes,
    };
    writer.insert(ColdFixtureEvidence::Brief(&brief))?;
    let mut transcript = TranscriptEntry::new(
        AGENT,
        TranscriptEntryKind::AssistantRound,
        Some(1),
        Some(message.id.clone()),
        serde_json::json!({"turn_id": TURN, "blocks": [{"type": "text", "text": "golden v123"}]}),
    );
    transcript.id = "golden-transcript-v123".into();
    writer.insert(ColdFixtureEvidence::Transcript(&transcript))?;

    let mut state = db
        .agent_states()
        .latest(AGENT)?
        .context("live agent state")?;
    // Settled shape after the historical Turn: the residual current_turn_id
    // pointer survives, the execution binding and run are retired, and the
    // State index covers the completed Turn. The crash round below wakes the
    // agent through the real control path before claiming, so every
    // dispatch-memory checkpoint stays column/payload consistent.
    state.current_work_item_id = Some(work.id.clone());
    state.current_turn_id = Some(TURN.into());
    state.current_execution_binding = None;
    state.current_run_id = None;
    // Pending stays queue-derived: the pre-queued replay input enters later
    // through the live enqueue path, which recomputes it from the Queue.
    state.turn_index = 2;
    writer.finish_state(&state)?;
    drop(writer);

    // #4698 crash phase: a detached runtime handle with no run loop drives
    // the real dispatch path — pick, claim, admit, durable advance,
    // stranded registration — and is then dropped without settling, so the
    // in-flight attempt and its turn persist exactly as a host crash would
    // leave them. The stranded registration and its input-evidence alias
    // are written by the same live transaction, matching the real crash.
    let mut crashed = MessageEnvelope::new(
        AGENT,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("golden-operator".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "golden v123 in-flight prompt".into(),
        },
    );
    crashed.id = CRASHED.into();
    crashed.created_at = at;
    crashed.work_item_id = Some(work.id.clone());
    let crash_runtime = RuntimeHandle::new_with_clock_and_runtime_db(
        AGENT,
        home.path().join("agents").join(AGENT),
        InitialWorkspaceBinding::Detached,
        "http://127.0.0.1:7878".into(),
        std::sync::Arc::new(StubProvider::new("golden v123 round")),
        AGENT.into(),
        context_config(),
        controlled_clock(),
        Some(db.clone()),
    )?;
    isolate_test_user_home(&crash_runtime);
    crash_interrupted_work_execution(
        &crash_runtime,
        WORK,
        crashed,
        "golden v123 drifted objective",
    )
    .await?;

    // The pre-queued input the replay must dispatch after recovery enters
    // through the real enqueue while the crashed round is still in flight,
    // and stays queued because the detached handle runs no loop.
    let mut pending = MessageEnvelope::new(
        AGENT,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("golden-operator".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "golden v123 pending root".into(),
        },
    );
    pending.id = PENDING.into();
    pending.created_at = at;
    pending.work_item_id = Some(work.id.clone());
    crash_runtime.enqueue(pending).await?;
    // Mirror the host's instance-retirement teardown: the detached handle's
    // owned tasks (timer loops, resource refresh workers) hold RuntimeDb
    // clones, and the snapshot finalize below needs the file exclusively.
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        crash_runtime.close_execution_admission();
        crash_runtime.join_idle_owned_tasks().await
    })
    .await
    .map_err(|_| anyhow::anyhow!("crash runtime owned tasks never settled"))??;
    drop(crash_runtime);

    inject_turn_fingerprint_drift(&db)?;
    insert_deletion_job(&db.connection()?)?;

    // v124 is DDL-free and the scenario explicitly introduces its drift.
    // Undo later DDL before rewinding the migration ledger; otherwise the
    // replay tries to add columns already present in the fixture.
    anyhow::ensure!(
        head_schema_version() == 128,
        "update the v123 fixture rewind for the new head schema"
    );
    db.transaction(|tx| {
        use crate::runtime_db::migrations::{
            rewind_canonical_work_schema_for_test, rewind_to_v125_schema_for_test,
        };
        rewind_to_v125_schema_for_test(tx)?;
        rewind_canonical_work_schema_for_test(tx)?;
        tx.execute(
            "DELETE FROM schema_migrations WHERE version > ?1",
            [SNAPSHOT_VERSION],
        )?;
        tx.execute_batch(&format!("PRAGMA user_version = {SNAPSHOT_VERSION}"))?;
        Ok::<_, anyhow::Error>(())
    })?;
    drop(db);

    // Release the host's RuntimeDb writer thread and reader-pool
    // connections: the journal-mode and VACUUM statements in
    // finalize_snapshot need the file exclusively.
    drop(host);

    let mut connection = Connection::open(state_dir.join("runtime.sqlite"))?;
    redact_temp_paths(&connection, home.path())?;
    finalize_snapshot(&mut connection)?;
    std::fs::copy(state_dir.join("runtime.sqlite"), dir.join(FILE))?;
    Ok(())
}
