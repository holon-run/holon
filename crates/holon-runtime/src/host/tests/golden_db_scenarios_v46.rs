//! v46 "queue_head_no_progress era" snapshot (#4716).
//!
//! A clean-shutdown library from the retired-scheduler era (schema v46,
//! the `EXPECTED_SCHEMA=46` baseline of `scripts/upgrade-verify-realdata`):
//! one live agent with completed turn history, an open WorkItem with a
//! settled Attempt, an active repeating timer, a resolved wait, an active
//! external trigger, a completed task, and a deletion job parked in
//! retry for a second agent. The snapshot sits at the recovery fixed point
//! the destructive v47 `drop_retired_scheduler_schema` migration requires:
//! no open attempts, no in-flight work items, no dequeued queue entries.

use super::*;
use crate::runtime_db::evidence::{append_message_tx, upsert_agent_state_tx};
use crate::types::{
    AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentState, AgentStatus,
    AgentVisibility, AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin,
    Priority, TimerRecord, TimerStatus, TurnRecord, TurnTerminalKind, TurnTerminalSummary,
    TurnTriggerSummary, WorkItemRecord, WorkItemState,
};
use chrono::Duration;
use rusqlite::{params, Connection};

pub(super) const AGENT: &str = "golden-agent-v46";
pub(super) const DOOMED: &str = "golden-agent-v46-doomed";
pub(super) const FILE: &str = "v46_queue_head_era.sqlite";
const VERSION: i64 = 46;

fn insert_identity(connection: &Connection, agent_id: &str) -> Result<()> {
    // Raw SQL: the v46 `agent_identities` table predates the name columns,
    // so the current typed writer does not apply.
    let at = scenario_time();
    let record = AgentIdentityRecord::new(
        agent_id,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    connection.execute(
        "INSERT INTO agent_identities(
           agent_id, kind, visibility, ownership, profile_preset, status,
           parent_agent_id, lineage_parent_agent_id, delegated_from_task_id,
           created_at, updated_at, archived_at, payload_json
         ) VALUES(?1, ?2, ?3, ?4, ?5, 'active', NULL, NULL, NULL, ?6, ?6, NULL, ?7)",
        params![
            agent_id,
            serde_json::to_value(AgentKind::Named)?.as_str(),
            serde_json::to_value(AgentVisibility::Public)?.as_str(),
            serde_json::to_value(AgentOwnership::SelfOwned)?.as_str(),
            serde_json::to_value(AgentProfilePreset::PublicNamed)?.as_str(),
            crate::runtime_db::repositories::timestamp(at),
            serde_json::to_string(&record)?,
        ],
    )?;
    Ok(())
}

fn insert_turn(
    tx: &rusqlite::Transaction<'_>,
    turn_id: &str,
    turn_index: u64,
    work_item_id: &str,
    message: &MessageEnvelope,
) -> Result<()> {
    // Raw SQL: v46 `turn_records` predates owner_kind/owner_id and the
    // replay_source column family.
    let at = scenario_time();
    let mut turn = TurnRecord::new(AGENT, turn_id, turn_index);
    turn.current_work_item_id = Some(work_item_id.into());
    turn.trigger = Some(TurnTriggerSummary::from_message(message));
    turn.input_message_ids = vec![message.id.clone()];
    turn.terminal = Some(TurnTerminalSummary {
        kind: TurnTerminalKind::Completed,
        reason: None,
        no_brief_reason: None,
        completed_at: at,
        duration_ms: 12,
    });
    tx.execute(
        "INSERT INTO turn_records(
           turn_id, turn_index, agent_id, run_id, current_work_item_id,
           trigger_message_id, terminal_kind, created_at, completed_at, payload_json
         ) VALUES(?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            turn_id,
            turn_index,
            AGENT,
            work_item_id,
            message.id,
            serde_json::to_value(TurnTerminalKind::Completed)?.as_str(),
            crate::runtime_db::repositories::timestamp(at),
            crate::runtime_db::repositories::timestamp(at),
            serde_json::to_string(&turn)?,
        ],
    )?;
    Ok(())
}

fn insert_deletion_job(connection: &Connection) -> Result<()> {
    let at = scenario_time();
    connection.execute(
        "INSERT INTO agent_deletion_jobs(
           deletion_id, agent_id, status, phase, created_at, updated_at, completed_at, payload_json
         ) VALUES(?1, ?2, 'retryable_failed', 'finalize', ?3, ?3, NULL, ?4)",
        params![
            "golden-deletion-v46",
            DOOMED,
            crate::runtime_db::repositories::timestamp(at),
            serde_json::json!({
                "deletion_id": "golden-deletion-v46",
                "agent_id": DOOMED,
                "status": "retryable_failed",
                "phase": "finalize",
                "created_at": at.to_rfc3339(),
                "updated_at": at.to_rfc3339(),
                "synthetic": true,
            })
            .to_string(),
        ],
    )?;
    Ok(())
}

pub(super) fn regenerate(dir: &std::path::Path) -> Result<()> {
    let home = tempfile::tempdir()?;
    let path = home.path().join("runtime.sqlite");
    let mut connection = Connection::open(&path)?;
    build_to_version(&mut connection, VERSION)?;
    {
        let tx = connection.transaction()?;
        let at = scenario_time();
        insert_identity(&tx, AGENT)?;
        insert_identity(&tx, DOOMED)?;

        let mut state = AgentState::new(AGENT);
        state.status = AgentStatus::Stopped;
        state.turn_index = 1;
        upsert_agent_state_tx(&tx, &state)?;
        let mut doomed_state = AgentState::new(DOOMED);
        doomed_state.status = AgentStatus::Stopped;
        upsert_agent_state_tx(&tx, &doomed_state)?;

        let mut work = WorkItemRecord::new(AGENT, "golden v46 era objective", WorkItemState::Open);
        work.id = "golden-work-v46".into();
        work.created_at = at;
        work.updated_at = at;
        insert_work_item_pre_v96(&tx, &work)?;
        state.current_work_item_id = Some(work.id.clone());

        let mut prompt = MessageEnvelope::new(
            AGENT,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("golden-operator".into()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "golden v46 historical operator prompt".into(),
            },
        );
        prompt.id = "golden-prompt-v46".into();
        prompt.created_at = at;
        prompt.work_item_id = Some(work.id.clone());
        let (prompt, _) = append_message_tx(&tx, &prompt)?;
        insert_turn(&tx, "golden-turn-v46-1", 1, &work.id, &prompt)?;

        let timer = TimerRecord {
            paused_remaining_ms: None,
            schedule_generation: 0,
            calendar: None,
            id: "golden-timer-v46".into(),
            agent_id: AGENT.into(),
            created_at: at,
            duration_ms: 3_600_000,
            interval_ms: Some(3_600_000),
            repeat: true,
            status: TimerStatus::Active,
            content: holon_domain::TimerContent::from_legacy_summary(Some(
                "golden v46 repeating timer".into(),
            )),
            // Far-future fire keeps the snapshot inert during replay.
            next_fire_at: Some(at + Duration::days(365)),
            last_fired_at: None,
            fire_count: 0,
        };
        crate::runtime_db::repositories::upsert_timer_tx(&tx, &timer)?;

        tx.execute(
            "INSERT INTO storage_domains(domain,schema_version,import_status,canonical_source,updated_at)
             VALUES('context_episode_anchors',1,'complete','db',?1)",
            [crate::runtime_db::repositories::timestamp(at)],
        )?;
        insert_deletion_job(&tx)?;
        upsert_agent_state_tx(&tx, &state)?;
        tx.commit()?;
    }
    // `PRAGMA user_version` is only the checklist marker `verify.py`
    // compares against the manifest's declared cross-section; the
    // runtime's version authority is the `schema_migrations` ledger,
    // which the migration chain maintains and this marker mirrors.
    connection.execute_batch(&format!("PRAGMA user_version = {VERSION};"))?;
    finalize_snapshot(&mut connection)?;
    std::fs::copy(&path, dir.join(FILE))?;
    Ok(())
}
