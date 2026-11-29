//! v95 "pre-qualified-input-evidence" snapshot (#4716).
//!
//! A pre-v96 library carrying the shape that repeatedly broke the
//! `qualified_input_evidence` backfill on real nodes:
//!
//! - #4429: a deep `turn -> message -> turn` lineage chain on the live
//!   agent, long enough to exceed the retired 64-level eligibility
//!   closure.
//!
//! The live agent settles one Attempt with its reciprocal outcome on a
//! canonical turn and keeps an open work item, a completed task
//! settlement, and a resolved wait, so the upgrade must finish with the
//! seed captured normally.
//!
//! Seeds are never hand-written: the business rows land before the v94
//! `explicit_episode_continuity` backfill runs, so the seeds are frozen by
//! the real capture path (with full Work/task/scheduling checkpoints in
//! `roots_json`, exactly what the v98 `qualified_work_wait_continuation`
//! load demands).
//!
//! The #4694 unprovable-attempt shapes stay out of the replay snapshots
//! on purpose: a historical Attempt that was interrupted without its
//! outcome fails closed at every `assert_invariants` load, so a node
//! carrying one needs the documented operator preparation before
//! RuntimeHost startup; that migration-layer degrade-not-abort ruling is
//! covered by the dedicated unit test in `input_evidence_snapshot_tests`.

use super::*;
use crate::domain::execution_protocol::{
    AdmittedFences, ConversationOutcome, ExecutionAttempt, ExecutionAttemptState, ExecutionBinding,
    ExecutionOrigin, ExecutionOutcome, ExecutionOutcomeRecord, ExecutionPriority,
    ExecutionProtocolState, ExecutionProvenance, ExecutionSource, ExecutionSourceIdentity,
    ExecutionTrust, WorkItemExecutionRecord, WorkItemExecutionState,
};
use crate::runtime_db::evidence::{
    append_message_tx, upsert_agent_identity_tx, upsert_agent_state_tx,
};
use crate::runtime_db::transitions::execution_protocol_repository::persist_state_tx;
use crate::types::{
    AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentState, AgentStatus,
    AgentVisibility, AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin,
    Priority, TurnRecord, WorkItemRecord, WorkItemState,
};
use rusqlite::{params, Connection};

pub(super) const AGENT: &str = "golden-agent-v95";
pub(super) const FILE: &str = "v95_deep_lineage_era.sqlite";
const VERSION: i64 = 95;
/// Last schema version this scenario populates directly. v94+ arrive
/// through the real migration chain so the `explicit_episode_continuity`
/// backfill freezes the seeds itself over the inserted world.
const SEED_INPUT_VERSION: i64 = 93;
const DEEP_CHAIN_DEPTH: usize = 70;

fn operator_prompt(agent: &str, id: &str, text: &str) -> MessageEnvelope {
    let mut message = MessageEnvelope::new(
        agent,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("golden-operator".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text { text: text.into() },
    );
    message.id = id.into();
    message.created_at = scenario_time();
    message
}

fn upsert_turn(
    tx: &rusqlite::Transaction<'_>,
    agent: &str,
    turn_id: &str,
    turn_index: u64,
) -> Result<()> {
    let mut turn = TurnRecord::new(agent, turn_id, turn_index);
    turn.created_at = scenario_time();
    crate::runtime_db::repositories::upsert_turn_record_tx(tx, &turn)?;
    Ok(())
}

/// a settled Attempt on a canonical Turn with its reciprocal outcome —
/// exactly the shape `validate_attempt_invariants` demands and the shape
/// a clean v95-era settlement wrote.
fn settled_attempt(
    source: &MessageEnvelope,
    attempt_id: &str,
    turn_id: &str,
    outcome_id: &str,
) -> (ExecutionAttempt, ExecutionOutcomeRecord) {
    let attempt = ExecutionAttempt {
        input_projection: None,
        attempt_id: attempt_id.into(),
        agent_id: source.agent_id.clone(),
        source_message_id: Some(source.id.clone()),
        source: ExecutionSource {
            identity: ExecutionSourceIdentity::QueueMessage {
                message_id: source.id.clone(),
            },
            generation: source.message_seq.unwrap_or(1),
        },
        binding: ExecutionBinding::Conversation {
            interaction_id: source.id.clone(),
        },
        provenance: ExecutionProvenance {
            origin: ExecutionOrigin::Operator,
            trust: ExecutionTrust::OperatorInstruction,
            priority: ExecutionPriority::Normal,
            correlation_id: None,
            causation_id: None,
        },
        admitted_fences: AdmittedFences {
            source_revision: source.message_seq.unwrap_or(1),
            work_item_source_revision: None,
            work_item_generation: None,
            rejoin: None,
            agent_control_revision: 1,
            host_registry_revision: 1,
        },
        state: ExecutionAttemptState::Settled,
        run_id: None,
        turn_id: Some(turn_id.into()),
        recovery_of_attempt_id: None,
        terminal_outcome_id: Some(outcome_id.into()),
        admitted_at: source.created_at.to_rfc3339(),
        terminal_at: Some(source.created_at.to_rfc3339()),
    };
    let outcome = ExecutionOutcomeRecord {
        outcome_id: outcome_id.into(),
        attempt_id: attempt.attempt_id.clone(),
        outcome: ExecutionOutcome::Conversation(ConversationOutcome::Replied),
        created_at: source.created_at.to_rfc3339(),
    };
    (attempt, outcome)
}

/// The #4429 shape: `turn-000 -> msg-000 -> turn-001 -> ...` lineage that
/// only the lineage traversal can reach, deeper than the retired 64-level
/// eligibility closure.
fn deep_turn_chain_tx(tx: &rusqlite::Transaction<'_>, depth: usize) -> Result<()> {
    for index in 0..=depth {
        upsert_turn(
            tx,
            AGENT,
            &format!("golden-v95-chain-{index:03}"),
            u64::try_from(index)?,
        )?;
    }
    for index in 0..depth {
        let message = operator_prompt(
            AGENT,
            &format!("golden-v95-chain-msg-{index:03}"),
            "golden v95 deep chain link",
        );
        let (message, _) = append_message_tx(tx, &message)?;
        tx.execute(
            "INSERT INTO conversation_input_assignments(
               message_id,agent_id,turn_id,revision,assigned_at
             ) VALUES(?1,?2,?3,1,?4)",
            params![
                message.id,
                AGENT,
                format!("golden-v95-chain-{:03}", index + 1),
                crate::runtime_db::repositories::timestamp(scenario_time()),
            ],
        )?;
    }
    Ok(())
}

pub(super) fn regenerate(dir: &std::path::Path) -> Result<()> {
    let home = tempfile::tempdir()?;
    let path = home.path().join("runtime.sqlite");
    let mut connection = Connection::open(&path)?;
    // Business rows land first at the pre-continuity cross-section; the
    // v94/v95 steps after the insert block then run the real backfill
    // that freezes the seeds.
    build_to_version(&mut connection, SEED_INPUT_VERSION)?;
    {
        let tx = connection.transaction()?;
        let at = scenario_time();
        for agent in [AGENT] {
            let mut identity = AgentIdentityRecord::new(
                agent,
                AgentKind::Named,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            );
            identity.created_at = at;
            identity.updated_at = at;
            upsert_agent_identity_tx(&tx, &identity)?;
            let mut state = AgentState::new(agent);
            state.status = AgentStatus::Stopped;
            upsert_agent_state_tx(&tx, &state)?;
        }

        // Live agent: deep provable lineage, an open work item with a
        // registration, and a settled attempt with its reciprocal outcome
        // on a canonical turn.
        deep_turn_chain_tx(&tx, DEEP_CHAIN_DEPTH)?;
        let prompt = operator_prompt(AGENT, "golden-v95-prompt", "golden v95 live prompt");
        let (prompt, _) = append_message_tx(&tx, &prompt)?;
        upsert_turn(&tx, AGENT, "golden-v95-turn", 1)?;
        let mut work = WorkItemRecord::new(AGENT, "golden v95 objective", WorkItemState::Open);
        work.id = "golden-work-v95".into();
        work.created_at = at;
        work.updated_at = at;
        insert_work_item_pre_v96(&tx, &work)?;
        let (settled, settled_outcome) = settled_attempt(
            &prompt,
            "golden-v95-attempt",
            "golden-v95-turn",
            "golden-v95-outcome",
        );
        let mut protocol = ExecutionProtocolState::empty(AGENT);
        protocol
            .attempts
            .insert(settled.attempt_id.clone(), settled);
        protocol
            .outcomes
            .insert(settled_outcome.outcome_id.clone(), settled_outcome);
        protocol.work_items.insert(
            work.id.clone(),
            WorkItemExecutionRecord {
                source_revision: 1,
                state: WorkItemExecutionState::Runnable {
                    generation: 1,
                    recovery_ref: None,
                },
            },
        );
        persist_state_tx(&tx, &protocol)?;

        // TaskResult settlement topology (the table exists from v83 on).
        let task = crate::types::TaskRecord {
            id: "golden-task-v95".into(),
            agent_id: AGENT.into(),
            kind: crate::types::TaskKind::CommandTask,
            status: crate::types::TaskStatus::Completed,
            created_at: at,
            updated_at: at,
            parent_message_id: None,
            work_item_id: None,
            summary: Some("golden v95 completed command task".into()),
            detail: Some(serde_json::json!({
                "rejoin_obligation_id": "golden-task-v95",
                "rejoin_generation": 1,
                "parent_turn_id": "golden-v95-turn",
            })),
            recovery: None,
        };
        crate::runtime_db::repositories::upsert_task_tx(&tx, &task)?;
        let mut result = MessageEnvelope::new(
            AGENT,
            MessageKind::TaskResult,
            MessageOrigin::Task {
                task_id: task.id.clone(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "golden v95 task result".into(),
            },
        );
        result.id = "golden-task-result-v95".into();
        result.task_id = Some(task.id.clone());
        result.created_at = at;
        let (result, _) = append_message_tx(&tx, &result)?;
        let settlement =
            crate::runtime_db::task_result_settlement::TaskResultSettlementRecord::pending(
                &task, &result, at,
            )?
            .context("completed command task has a settlement")?;
        crate::runtime_db::task_result_settlement::upsert_pending_tx(&tx, &settlement)?;

        // Resolved historical wait: topology only, inert during replay.
        let wait = crate::types::WaitConditionRecord {
            id: "golden-wait-v95".into(),
            agent_id: AGENT.into(),
            work_item_id: Some(work.id.clone()),
            status: crate::types::WaitConditionStatus::Resolved,
            kind: crate::types::WaitConditionKind::Timer,
            source: None,
            subject_ref: None,
            waiting_for: "timer:golden-timer".into(),
            wake_sources: Vec::new(),
            continuation: None,
            created_at: at,
            updated_at: at,
            expires_at: None,
            resolved_at: Some(at),
            cancelled_at: None,
            turn_id: None,
            trigger_message_id: None,
            triggered_at: None,
        };
        // Raw insert: the typed wait writer targets the `wake_sources_json`
        // column family that the v95 table predates.
        tx.execute(
            "INSERT INTO wait_conditions(
               wait_condition_id,agent_id,work_item_id,status,kind,source,subject_ref,
               waiting_for,created_at,updated_at,expires_at,resolved_at,cancelled_at,
               last_turn_id,payload_json,trigger_message_id,triggered_at
             ) VALUES(?1,?2,?3,'resolved','timer',NULL,NULL,?4,?5,?5,NULL,?5,NULL,NULL,?6,NULL,NULL)",
            params![
                wait.id,
                wait.agent_id,
                wait.work_item_id,
                wait.waiting_for,
                crate::runtime_db::repositories::timestamp(at),
                serde_json::to_string(&wait)?,
            ],
        )?;

        tx.execute(
            "INSERT INTO storage_domains(domain,schema_version,import_status,canonical_source,updated_at)
             VALUES('context_episode_anchors',1,'complete','db',?1)",
            [crate::runtime_db::repositories::timestamp(at)],
        )?;
        tx.commit()?;
    }
    // v94/v95 arrive through the real chain so the
    // `explicit_episode_continuity` backfill freezes the seeds from this
    // world itself — with the full Work/task/scheduling checkpoints that
    // the v98 WorkDomain capture load requires. Hand-written `roots_json`
    // cannot survive that load.
    for migration in MIGRATIONS
        .iter()
        .filter(|migration| migration.version > SEED_INPUT_VERSION)
        .take_while(|migration| migration.version <= VERSION)
    {
        crate::runtime_db::migrations::apply_migration(&mut connection, migration)?;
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
