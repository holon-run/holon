//! Runtime cleanup checks composed with canonical relationships.

use anyhow::Result;
use rusqlite::{OptionalExtension, Transaction};

pub(crate) use holon_storage::reclamation::ensure_work_admission_tx;

pub(crate) enum CleanupBlocker {
    RuntimeExecutionOrWake,
    Other(&'static str),
}

impl CleanupBlocker {
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::RuntimeExecutionOrWake => "runtime_execution_or_wake",
            Self::Other(reason) => reason,
        }
    }

    pub(crate) fn into_admission_error(self) -> anyhow::Error {
        match self {
            Self::RuntimeExecutionOrWake => {
                crate::tool::error::LifecycleRejection::RuntimeExecutionOrWake.into_error()
            }
            Self::Other(reason) => crate::tool::ToolError::new(
                "agent_cleanup_blocked",
                format!("agent_cleanup_blocked: {reason}"),
            )
            .with_domain(crate::runtime_error::RuntimeErrorDomain::Conflict)
            .with_details(serde_json::json!({
                "category": "active_blocker",
                "blocker": reason,
                "unmet_conditions": [reason],
            }))
            .with_recovery_hint(
                "resolve or wait for the active blocker to clear, then recheck ListSubagents(include_cleanup=true) before retrying DeleteAgent",
            )
            .into(),
        }
    }
}

/// Durable state that proves live execution or scheduling. These block both
/// deletion admission and reminder delivery because the agent is not idle.
const EXECUTION_BLOCKER_CHECKS: &[(&str, &str)] = &[
    ("active_task", "SELECT EXISTS(SELECT 1 FROM tasks WHERE owner_agent_id = ?1 AND status IN ('queued','running','cancelling'))"),
    ("inbound_invocation", "SELECT EXISTS(SELECT 1 FROM tasks WHERE child_agent_id = ?1 AND status IN ('queued','running','cancelling'))"),
    ("queued_or_claimed_input", "SELECT EXISTS(SELECT 1 FROM queue_entries WHERE agent_id = ?1 AND status IN ('queued','dequeued','interrupted'))"),
    ("accepted_delivery", "SELECT EXISTS(SELECT 1 FROM agent_message_deliveries WHERE target_agent_id = ?1 AND state IN ('queued','dispatched'))"),
    ("wait", "SELECT EXISTS(SELECT 1 FROM wait_conditions WHERE agent_id = ?1 AND status IN ('active','triggered'))"),
    ("pending_result_settlement", "SELECT EXISTS(SELECT 1 FROM task_result_settlements WHERE agent_id = ?1 AND state != 'settled')"),
    ("open_execution", "SELECT EXISTS(SELECT 1 FROM execution_protocol_attempts WHERE agent_id = ?1 AND lifecycle_state = 'open')"),
];

/// Strict occupancy rule: any active occupancy held by the agent blocks. Idle
/// retirement and reminder delivery keep this rule; #4770 changes only parent
/// cleanup admission.
const STRICT_WORKSPACE_OCCUPANCY_CHECK: &str =
    "SELECT EXISTS(SELECT 1 FROM workspace_occupancies WHERE holder_agent_id = ?1 AND released_at IS NULL)";

/// Durable retention state that outlives the current turn. The parent owns the
/// decision to keep or release it, so it is a diagnostic hint rather than a
/// blocker for deletion admission or reminder delivery.
const RETENTION_BLOCKER_CHECKS: &[(&str, &str)] = &[
    ("open_work_item", "SELECT EXISTS(SELECT 1 FROM work_items WHERE agent_id = ?1 AND state != 'completed')"),
    ("timer", "SELECT EXISTS(SELECT 1 FROM timers WHERE agent_id = ?1 AND status = 'active')"),
    ("timer_wake", "SELECT EXISTS(SELECT 1 FROM timers t JOIN timer_wakes w USING(timer_id) WHERE t.agent_id = ?1 AND w.status = 'pending')"),
];

/// Fail closed on unknown state. Historical rows alone are not live work.
/// `last_runtime_failure` is a diagnostic and is intentionally not an execution
/// obligation: a settled idle agent remains deletable and idle even if the last
/// turn failed and no later turn succeeded.
fn runtime_state_blocker_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<Option<CleanupBlocker>> {
    let state: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM agent_states WHERE agent_id = ?1",
            [agent_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(state) = state else {
        return Ok(Some(CleanupBlocker::Other("unknown_runtime_state")));
    };
    let state: crate::types::AgentState = serde_json::from_str(&state)?;
    if !matches!(
        state.status,
        crate::types::AgentStatus::AwakeIdle
            | crate::types::AgentStatus::Asleep
            | crate::types::AgentStatus::Stopped
    ) || state.current_run_id.is_some()
        || state.sleeping_until.is_some()
        || state.has_pending_wake()
    {
        return Ok(Some(CleanupBlocker::RuntimeExecutionOrWake));
    }
    Ok(None)
}

// Each query uses an owner/target index. Keep these predicates aligned with
// producer fencing; a caller must never make work idle by cancelling it.
fn first_blocker_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    checks: &[(&'static str, &str)],
) -> Result<Option<CleanupBlocker>> {
    for (reason, sql) in checks {
        if tx.query_row(sql, [agent_id], |row| row.get::<_, bool>(0))? {
            return Ok(Some(CleanupBlocker::Other(reason)));
        }
    }
    Ok(None)
}

/// Full idle safety facts. Used by idle runtime retirement, which must keep
/// considering retention state before exiting a runtime.
pub(crate) fn idle_blocker_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<Option<String>> {
    if let Some(blocker) = execution_blocker_tx(tx, agent_id)? {
        return Ok(Some(blocker));
    }
    Ok(first_blocker_tx(tx, agent_id, RETENTION_BLOCKER_CHECKS)?
        .map(|blocker| blocker.reason().into()))
}

/// Execution-only blockers: live runtime state plus active, queued, or waiting
/// work. Retention state (open work items, timers, timer wakes) is excluded so
/// callers can treat it as a hint instead of a hard stop.
pub(crate) fn execution_blocker_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<Option<String>> {
    Ok(execution_cleanup_blocker_tx(tx, agent_id)?.map(|blocker| blocker.reason().into()))
}

fn execution_cleanup_blocker_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<Option<CleanupBlocker>> {
    execution_cleanup_blocker_with_occupancy_tx(tx, agent_id, STRICT_WORKSPACE_OCCUPANCY_CHECK)
}

fn execution_cleanup_blocker_with_occupancy_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    occupancy_check: &str,
) -> Result<Option<CleanupBlocker>> {
    if let Some(blocker) = runtime_state_blocker_tx(tx, agent_id)? {
        return Ok(Some(blocker));
    }
    if let Some(blocker) = first_blocker_tx(tx, agent_id, EXECUTION_BLOCKER_CHECKS)? {
        return Ok(Some(blocker));
    }
    let blocked: bool = tx.query_row(occupancy_check, [agent_id], |row| row.get(0))?;
    Ok(blocked.then(|| CleanupBlocker::Other("workspace_occupancy")))
}

/// Deletion admission for a supervised child. Execution blockers, descendant
/// responsibility, and protected artifacts block cleanup. Retention state
/// (open work items, timers) and retained command-task output do not: the parent
/// decides whether they are still needed, and deletion later terminalizes or
/// cancels them through the normal phases.
pub(crate) fn parent_cleanup_blocker_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<Option<String>> {
    Ok(parent_cleanup_admission_blocker_tx(tx, agent_id)?.map(|blocker| blocker.reason().into()))
}

pub(crate) fn parent_cleanup_admission_blocker_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<Option<CleanupBlocker>> {
    if let Some(blocker) = runtime_state_blocker_tx(tx, agent_id)? {
        return Ok(Some(blocker));
    }
    if let Some(blocker) = first_blocker_tx(tx, agent_id, EXECUTION_BLOCKER_CHECKS)? {
        return Ok(Some(blocker));
    }
    first_blocker_tx(tx, agent_id, &[
        (
            "descendant_responsibility",
            "SELECT EXISTS(
                SELECT 1 FROM agent_supervisions
                WHERE supervisor_agent_id = ?1 AND state != 'closed'
             ) OR EXISTS(
                SELECT 1 FROM agent_identities i
                LEFT JOIN agent_lineages l ON l.child_agent_id = i.agent_id
                WHERE i.agent_id != ?1
                  AND i.status != 'deleted'
                  AND i.kind = 'child'
                  AND i.visibility = 'private'
                  AND COALESCE(i.ownership, json_extract(i.payload_json, '$.ownership')) = 'parent_supervised'
                  AND COALESCE(
                      (
                          SELECT a.attachment
                          FROM agent_lifecycle_attachment_records a
                          WHERE a.agent_id = i.agent_id
                          ORDER BY a.revision DESC
                          LIMIT 1
                      ),
                      'supervision_attached'
                  ) = 'supervision_attached'
                  AND (
                      l.parent_agent_id = ?1
                      OR i.parent_agent_id = ?1
                      OR i.lineage_parent_agent_id = ?1
                  )
             )",
        ),
        ("protected_artifact", "SELECT EXISTS(SELECT 1 FROM artifact_metadata WHERE agent_id = ?1)"),
    ])
}

pub(crate) fn retirable_child_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<bool> {
    use crate::types::*;
    let payload: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM agent_identities WHERE agent_id = ?1 AND status = 'active'",
            [agent_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(false);
    };
    let identity: AgentIdentityRecord = serde_json::from_str(&payload)?;
    if identity.kind != AgentKind::Child || identity.ownership() != AgentOwnership::ParentSupervised
    {
        return Ok(false);
    }
    let relations = super::agent_relations::canonical_relations_from_connection(tx, agent_id)?;
    Ok(relations.is_some_and(|r| {
        r.resolution == AgentCanonicalResolution::Resolved
            && r.durability
                .is_some_and(|d| d.durability == AgentCanonicalDurability::Ephemeral)
            && r.lifecycle_attachment
                .is_some_and(|a| a.attachment == AgentLifecycleAttachment::SupervisionAttached)
            && r.supervision.is_some_and(|s| {
                matches!(
                    s.state,
                    AgentSupervisionState::Active | AgentSupervisionState::CleanupRequired
                )
            })
    }))
}

pub(crate) fn idle_evidence_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<String> {
    let (incarnation, state): (u64, String) = tx.query_row("SELECT COALESCE(json_extract(i.payload_json, '$.incarnation'), 1), COALESCE(s.payload_json, 'null') FROM agent_identities i LEFT JOIN agent_states s USING(agent_id) WHERE i.agent_id = ?1", [agent_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
    let state: Option<crate::types::AgentState> = serde_json::from_str(&state)?;
    let Some(state) = state else {
        return Ok(serde_json::to_string(&(
            incarnation,
            "unknown_runtime_state",
        ))?);
    };
    let message_sequence: Option<u64> = tx
        .query_row(
            "SELECT last_value FROM runtime_sequences WHERE domain=?1 AND scope_key=?2",
            rusqlite::params![
                super::evidence::MESSAGE_SEQUENCE_DOMAIN,
                super::evidence::agent_sequence_scope(agent_id),
            ],
            |row| row.get(0),
        )
        .optional()?;
    let transcript_sequence: Option<u64> = tx
        .query_row(
            "SELECT last_value FROM runtime_sequences WHERE domain=?1 AND scope_key=?2",
            rusqlite::params![
                holon_storage::evidence::TRANSCRIPT_SEQUENCE_DOMAIN,
                super::evidence::agent_sequence_scope(agent_id),
            ],
            |row| row.get(0),
        )
        .optional()?;
    let latest_task: Option<String> = tx.query_row(
        "SELECT MAX(updated_at) FROM tasks WHERE owner_agent_id = ?1 OR child_agent_id = ?1",
        [agent_id],
        |row| row.get(0),
    )?;
    let latest_brief: Option<(String, String)> = tx
        .query_row(
            "SELECT created_at, evidence_id FROM briefs WHERE agent_id = ?1 ORDER BY created_at DESC, evidence_id DESC LIMIT 1",
            [agent_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    Ok(serde_json::to_string(&(
        incarnation,
        state.turn_index,
        message_sequence,
        state.last_turn_terminal,
        latest_task,
        transcript_sequence,
        latest_brief,
    ))?)
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime_db::RuntimeDb;
    use crate::types::{
        AgentState, AgentStatus, PendingWakeHint, QueueEntryRecord, QueueEntryStatus,
        RuntimeFailurePhase, RuntimeFailureSummary, TaskKind, TaskRecord, TaskStatus,
        TurnTerminalKind, TurnTerminalRecord, WorkItemRecord, WorkItemState,
    };
    use chrono::Utc;

    fn open_db() -> (tempfile::TempDir, RuntimeDb) {
        let dir = tempfile::tempdir().unwrap();
        let db = RuntimeDb::open_and_migrate(
            dir.path().join("runtime.sqlite"),
            dir.path().join("runtime.lock"),
        )
        .unwrap();
        (dir, db)
    }

    fn failure(summary: &str) -> RuntimeFailureSummary {
        RuntimeFailureSummary {
            occurred_at: Utc::now(),
            summary: summary.to_string(),
            phase: RuntimeFailurePhase::RuntimeTurn,
            detail_hint: Some("historical diagnostic".into()),
            failure_artifact: None,
            daemon_pid: None,
        }
    }

    fn terminal_record(kind: TurnTerminalKind) -> TurnTerminalRecord {
        TurnTerminalRecord {
            turn_id: "turn-1".into(),
            turn_index: 1,
            kind,
            reason: Some("fixture".into()),
            last_assistant_message: None,
            no_brief_reason: None,
            checkpoint: None,
            completed_at: Utc::now(),
            duration_ms: 1,
        }
    }

    fn settled(agent_id: &str, status: AgentStatus, kind: TurnTerminalKind) -> AgentState {
        let mut state = AgentState::new(agent_id);
        state.status = status;
        state.last_turn_terminal = Some(terminal_record(kind));
        state.last_runtime_failure = Some(failure("provider_dispatch_rejected"));
        state
    }

    fn blockers(
        db: &RuntimeDb,
        agent_id: &str,
    ) -> (Option<String>, Option<String>, Option<String>) {
        db.transaction(|tx| {
            Ok((
                execution_blocker_tx(tx, agent_id)?,
                idle_blocker_tx(tx, agent_id)?,
                parent_cleanup_blocker_tx(tx, agent_id)?,
            ))
        })
        .unwrap()
    }

    #[test]
    fn idle_evidence_tracks_new_messages_without_a_state_update() -> Result<()> {
        use crate::types::{
            AgentIdentityRecord, AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility,
            AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
        };

        let (_dir, db) = open_db();
        let agent_id = "message-activity";
        let state = settled(
            agent_id,
            AgentStatus::AwakeIdle,
            TurnTerminalKind::Completed,
        );
        db.transaction(|tx| {
            super::super::evidence::upsert_agent_identity_tx(
                tx,
                &AgentIdentityRecord::new(
                    agent_id,
                    AgentKind::Named,
                    AgentVisibility::Public,
                    AgentOwnership::SelfOwned,
                    AgentProfilePreset::PublicNamed,
                    None,
                    None,
                ),
            )?;
            super::super::evidence::upsert_agent_state_tx(tx, &state)
        })?;
        let evidence = || db.transaction(|tx| idle_evidence_tx(tx, agent_id));
        let before = evidence()?;
        let message = MessageEnvelope::new(
            agent_id,
            MessageKind::InternalFollowup,
            MessageOrigin::System {
                subsystem: "fixture".into(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "new activity".into(),
            },
        );
        let stored = db.messages().append_with_index_changes(&message, &[])?;
        assert_eq!(stored.message_seq, Some(1));
        let after = evidence()?;
        assert_ne!(before, after);
        assert_eq!(db.agent_states().latest(agent_id)?, Some(state));

        let replay = db.messages().append_with_index_changes(&message, &[])?;
        assert_eq!(replay.message_seq, stored.message_seq);
        assert_eq!(evidence()?, after);
        Ok(())
    }

    #[test]
    fn historical_failure_is_not_an_execution_obligation() {
        let (_dir, db) = open_db();
        assert_eq!(
            blockers(&db, "missing").0.as_deref(),
            Some("unknown_runtime_state")
        );

        for (agent_id, status, kind) in [
            (
                "failed-then-ok",
                AgentStatus::AwakeIdle,
                TurnTerminalKind::Completed,
            ),
            (
                "last-failed-idle",
                AgentStatus::AwakeIdle,
                TurnTerminalKind::Aborted,
            ),
            (
                "last-failed-asleep",
                AgentStatus::Asleep,
                TurnTerminalKind::ProviderFailedNeedsRecovery,
            ),
            (
                "last-failed-stopped",
                AgentStatus::Stopped,
                TurnTerminalKind::Interrupted,
            ),
        ] {
            let state = settled(agent_id, status, kind);
            let diagnostic = state.last_runtime_failure.clone();
            db.agent_states().upsert_for_fixture(&state).unwrap();
            assert_eq!(blockers(&db, agent_id), (None, None, None), "{agent_id}");
            assert_eq!(
                db.agent_states()
                    .latest(agent_id)
                    .unwrap()
                    .unwrap()
                    .last_runtime_failure,
                diagnostic,
                "diagnostic must survive admission"
            );
        }

        let mut running = settled(
            "running",
            AgentStatus::AwakeRunning,
            TurnTerminalKind::Aborted,
        );
        db.agent_states().upsert_for_fixture(&running).unwrap();
        assert_eq!(
            blockers(&db, "running").0.as_deref(),
            Some("runtime_execution_or_wake")
        );

        running.id = "run-id".into();
        running.status = AgentStatus::AwakeIdle;
        running.current_run_id = Some("run-1".into());
        db.agent_states().upsert_for_fixture(&running).unwrap();
        assert_eq!(
            blockers(&db, "run-id").0.as_deref(),
            Some("runtime_execution_or_wake")
        );

        let mut sleeping = settled("sleeping", AgentStatus::Stopped, TurnTerminalKind::Aborted);
        sleeping.sleeping_until = Some(Utc::now());
        db.agent_states().upsert_for_fixture(&sleeping).unwrap();
        assert_eq!(
            blockers(&db, "sleeping").0.as_deref(),
            Some("runtime_execution_or_wake")
        );

        let mut hinted = settled("hinted", AgentStatus::AwakeIdle, TurnTerminalKind::Aborted);
        hinted.pending_wake_hint = Some(PendingWakeHint {
            reason: "external".into(),
            description: None,
            source: None,
            scope: None,
            external_trigger_id: None,
            resource: None,
            body: None,
            content_type: None,
            correlation_id: None,
            causation_id: None,
            created_at: Utc::now(),
        });
        db.agent_states().upsert_for_fixture(&hinted).unwrap();
        assert_eq!(
            blockers(&db, "hinted").0.as_deref(),
            Some("runtime_execution_or_wake")
        );

        let retained = settled(
            "retained",
            AgentStatus::AwakeIdle,
            TurnTerminalKind::Aborted,
        );
        db.agent_states().upsert_for_fixture(&retained).unwrap();
        db.work_items()
            .insert_new(&WorkItemRecord::new(
                "retained",
                "still open",
                WorkItemState::Open,
            ))
            .unwrap();
        let (execution, idle, cleanup) = blockers(&db, "retained");
        assert_eq!(execution, None);
        assert_eq!(idle.as_deref(), Some("open_work_item"));
        assert_eq!(cleanup, None);

        let live = settled(
            "live-task",
            AgentStatus::AwakeIdle,
            TurnTerminalKind::Aborted,
        );
        db.agent_states().upsert_for_fixture(&live).unwrap();
        let now = Utc::now();
        let task = TaskRecord {
            id: "live-task-1".into(),
            agent_id: "live-task".into(),
            kind: TaskKind::ChildAgentTask,
            status: TaskStatus::Running,
            created_at: now,
            updated_at: now,
            parent_message_id: None,
            work_item_id: None,
            summary: None,
            detail: None,
            recovery: None,
        };
        db.tasks().upsert(&task).unwrap();
        assert_eq!(blockers(&db, "live-task").0.as_deref(), Some("active_task"));
        assert_eq!(
            db.tasks().latest(&task.id).unwrap().unwrap().status,
            TaskStatus::Running
        );

        for (agent_id, status) in [
            ("queued", QueueEntryStatus::Queued),
            ("claimed", QueueEntryStatus::Dequeued),
            ("interrupted", QueueEntryStatus::Interrupted),
        ] {
            let agent = settled(agent_id, AgentStatus::Asleep, TurnTerminalKind::Aborted);
            db.agent_states().upsert_for_fixture(&agent).unwrap();
            let entry = QueueEntryRecord {
                message_id: format!("{agent_id}-1"),
                agent_id: agent_id.into(),
                priority: crate::types::Priority::Normal,
                status,
                created_at: now,
                updated_at: now,
            };
            db.queue_entries().upsert(&entry).unwrap();
            let (execution, idle, cleanup) = blockers(&db, agent_id);
            for blocker in [execution, idle, cleanup] {
                assert_eq!(blocker.as_deref(), Some("queued_or_claimed_input"));
            }
            assert_eq!(
                db.queue_entries().latest(&entry.message_id).unwrap(),
                Some(entry)
            );
        }
    }
}
