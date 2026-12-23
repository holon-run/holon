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

fn parent_cleanup_execution_blocker_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<Option<CleanupBlocker>> {
    if let Some(blocker) = runtime_state_blocker_tx(tx, agent_id)? {
        return Ok(Some(blocker));
    }

    // A provider dispatch rejection is an unrecoverable replay-source pause.
    // It is safe cleanup work rather than live execution, so let the deletion
    // transaction reach the existing reconciliation/settlement path. Other
    // pending settlements remain a hard blocker.
    for (reason, sql) in EXECUTION_BLOCKER_CHECKS {
        if *reason == "pending_result_settlement" {
            let identities: Vec<String> = {
                let mut statement = tx.prepare(
                    "SELECT result_identity
                     FROM task_result_settlements
                     WHERE agent_id = ?1 AND state != 'settled'",
                )?;
                let identities = statement
                    .query_map([agent_id], |row| row.get::<_, String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                identities
            };
            for identity in identities {
                if !crate::runtime_db::task_result_settlement::final_cleanup_reconcilable_tx(
                    tx, agent_id, &identity,
                )? {
                    return Ok(Some(CleanupBlocker::Other(reason)));
                }
            }
            continue;
        }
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
    if let Some(blocker) = parent_cleanup_execution_blocker_tx(tx, agent_id)? {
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
mod tests;
