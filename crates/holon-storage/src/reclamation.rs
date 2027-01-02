//! Admission checks shared by parent cleanup and idle runtime retirement.
//!
//! These queries run in the deletion admission transaction. Producers check
//! the durable fence in the same transaction as their new work/reference.

use anyhow::{bail, Result};
use rusqlite::{OptionalExtension, Transaction};

// Historical migrations write state and scheduling evidence before v142.
// Only a deleting generation needs a handoff lookup.
fn inactive_deletion_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<Option<(String, bool)>> {
    Ok(tx.query_row(
        "SELECT j.deletion_id, COALESCE(json_extract(j.payload_json,'$.mode')='parent_cleanup',0)
         FROM agent_deletion_jobs j
         JOIN agent_identities i ON i.agent_id = j.agent_id
         WHERE j.agent_id = ?1 AND i.status != 'active'",
        [agent_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?)
}

fn is_task_stop_worktree_only_detach(
    existing_payload: &str,
    record: &holon_domain::AgentState,
) -> bool {
    let Ok(mut expected) = serde_json::from_str::<holon_domain::AgentState>(existing_payload)
    else {
        return false;
    };
    let clears_projection =
        expected.active_workspace_entry.is_some() && record.active_workspace_entry.is_none();
    let clears_session = expected.worktree_session.is_some() && record.worktree_session.is_none();
    if !clears_projection && !clears_session {
        return false;
    }
    if clears_projection {
        expected.active_workspace_entry = None;
    }
    if clears_session {
        expected.worktree_session = None;
    }
    expected.pending = record.pending;
    expected == *record
}

/// Fence `agent_states` writes against already-purged incarnations and `Deleted`
/// tombstones (#6083).
///
/// - Once `Index` private-history purge has started or completed for the
///   identity's current incarnation (`agent_deletion_cleanup:<id>` with
///   `purged` or `purge_started`), no writer may recreate or update
///   `agent_states` until same-ID reincarnation creates a new `Active`
///   incarnation.
/// - While an identity is `Deleted`, inserting a new `agent_states` row is
///   always rejected, and updating a pre-existing unpurged row is permitted
///   only for:
///   1. passive unloaded settlement/detachment during an active (`pending` /
///      `running`) deletion/cleanup job, or
///   2. an in-flight `TaskStop` worktree detachment (`task_stop_effects` with
///      `worktree_state = 'pending'` targeting this exact `(agent_id, incarnation)`)
///      that clears only `active_workspace_entry` / `worktree_session`.
pub(crate) fn ensure_agent_state_write_admission_tx(
    tx: &Transaction<'_>,
    record: &holon_domain::AgentState,
) -> Result<()> {
    let agent_id = record.id.as_str();
    let Some((status, incarnation)) = tx
        .query_row(
            "SELECT status, COALESCE(json_extract(payload_json, '$.incarnation'), 1)
             FROM agent_identities
             WHERE agent_id = ?1",
            [agent_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
        )
        .optional()?
    else {
        return Ok(());
    };
    if status == "active" {
        return Ok(());
    }
    let proof_key = format!("agent_deletion_cleanup:{agent_id}");
    let purge_started_or_done: bool = tx.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'runtime_metadata'
         ) AND EXISTS(
            SELECT 1 FROM runtime_metadata
            WHERE key = ?1
              AND json_valid(value)
              AND json_extract(value, '$.incarnation') = ?2
              AND (
                COALESCE(json_extract(value, '$.purged'), 0) != 0
                OR COALESCE(json_extract(value, '$.purge_started'), 0) != 0
              )
         )",
        rusqlite::params![proof_key, incarnation],
        |r| r.get(0),
    )?;
    if purge_started_or_done {
        bail!("agent_cleanup_fenced: private history cleanup already started for agent {agent_id}");
    }
    if status == "deleted" {
        let Some(existing_payload) = tx
            .query_row(
                "SELECT payload_json FROM agent_states WHERE agent_id = ?1",
                [agent_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        else {
            bail!("agent_cleanup_fenced: agent {agent_id} is deleted");
        };
        let passive_settlement = record.status != holon_domain::AgentStatus::AwakeRunning
            && record.current_run_id.is_none()
            && record.current_turn_id.is_none()
            && record.current_execution_binding.is_none()
            && record.current_turn_work_item_id.is_none()
            && record.sleeping_until.is_none()
            && record.pending_wake_hint.is_none()
            && record.inbox_wake.is_none();
        let active_cleanup_job: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM agent_deletion_jobs
                WHERE agent_id = ?1 AND status IN ('pending', 'running')
            )",
            [agent_id],
            |r| r.get(0),
        )?;
        let allowed_by_cleanup_job = passive_settlement && active_cleanup_job;
        let allowed_by_task_stop_detach = !allowed_by_cleanup_job
            && is_task_stop_worktree_only_detach(&existing_payload, record)
            && tx.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'task_stop_effects'
                 ) AND EXISTS(
                    SELECT 1 FROM task_stop_effects
                    WHERE worktree_state = 'pending'
                      AND json_valid(intent_json)
                      AND json_extract(intent_json, '$.child.scope.agent_id') = ?1
                      AND json_extract(intent_json, '$.child.scope.identity_incarnation') = ?2
                 )",
                rusqlite::params![agent_id, incarnation],
                |r| r.get::<_, bool>(0),
            )?;
        if !allowed_by_cleanup_job && !allowed_by_task_stop_detach {
            bail!("agent_cleanup_fenced: agent {agent_id} is deleted");
        }
    }
    Ok(())
}

pub(crate) fn ensure_workspace_state_admission_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<()> {
    let Some((id, _)) = inactive_deletion_tx(tx, agent_id)? else {
        return Ok(());
    };
    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM deletion_handoffs
          WHERE deletion_id=?1 AND agent_id=?2 AND handed_off_at IS NOT NULL)",
        [&id, agent_id],
        |r| r.get::<_, bool>(0),
    )? {
        bail!("agent_cleanup_fenced: workspace handoff already complete");
    }
    Ok(())
}

/// Versioned jobs fence admission independently of cancellation mode.
pub fn ensure_work_admission_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<()> {
    let Some((id, parent_cleanup)) = inactive_deletion_tx(tx, agent_id)? else {
        return Ok(());
    };
    if parent_cleanup
        || tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM deletion_handoffs WHERE deletion_id=?1)",
            [id],
            |r| r.get::<_, bool>(0),
        )?
    {
        bail!("agent_cleanup_fenced: agent {agent_id} is being deleted");
    }
    Ok(())
}

pub(crate) fn ensure_tree_admission_for_root_tx(
    tx: &Transaction<'_>,
    root_id: Option<&str>,
    tree: &holon_domain::WorktreeArtifactMetadata,
) -> Result<()> {
    for agent_id in &tree.authorized_agent_ids {
        // Conflict-retention rows alone are never revocation proof and must not
        // widen the narrow #5574 explicit-disposition exemption (#5602): require
        // a matching approved, consumed, non-invalidated conflict-resolution
        // receipt on the original deletion job alongside the retained record.
        //
        // Under the #5843 ruling ("verify effective permissions, do not scan or
        // purge historical `authorized_agent_ids` lists"), a historical entry
        // already persisted on an existing root for an agent whose deletion has
        // COMPLETED (with `deletion_handoffs.completed_at IS NOT NULL` and empty
        // `agent_states` bindings) no longer grants access and must not block
        // shared peers from updating or using that existing root. Newly citing a
        // deleted/deleting agent on a brand-new root or forging an incomplete
        // handoff remains strictly fenced.
        let allowed_historical_or_isolated = if let Some(root_id) = root_id {
            let isolated_for_root: bool = tx.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM agent_deletion_jobs j
                    JOIN deletion_handoffs h ON h.deletion_id = j.deletion_id
                    JOIN deletion_resources r USING(deletion_id, incarnation)
                    WHERE j.agent_id = ?1
                      AND h.agent_id = ?1
                      AND h.handed_off_at IS NOT NULL
                      AND r.execution_root_id = ?2
                      AND r.status = 'retained'
                      AND r.reason = 'registration_conflict_retained'
                      AND json_valid(j.payload_json)
                      AND (
                        (
                          json_extract(j.payload_json, '$.workspace_conflict_resolution.execution_root_id') = ?2
                          AND json_extract(j.payload_json, '$.workspace_conflict_resolution.incarnation') = h.incarnation
                          AND json_extract(j.payload_json, '$.workspace_conflict_resolution.consumed_at') IS NOT NULL
                          AND json_extract(j.payload_json, '$.workspace_conflict_resolution.invalidated_at') IS NULL
                        )
                        OR EXISTS (
                          SELECT 1 FROM json_each(
                            CASE
                              WHEN json_type(j.payload_json, '$.workspace_conflict_resolutions') = 'array'
                              THEN json_extract(j.payload_json, '$.workspace_conflict_resolutions')
                              ELSE '[]'
                            END
                          ) cr
                          WHERE json_extract(cr.value, '$.execution_root_id') = ?2
                            AND json_extract(cr.value, '$.incarnation') = h.incarnation
                            AND json_extract(cr.value, '$.consumed_at') IS NOT NULL
                            AND json_extract(cr.value, '$.invalidated_at') IS NULL
                        )
                      )
                )",
                rusqlite::params![agent_id, root_id],
                |r| r.get::<_, bool>(0),
            )?;
            if isolated_for_root {
                true
            } else {
                let already_present_on_existing_root: bool = tx.query_row(
                    "SELECT EXISTS(
                        SELECT 1 FROM execution_root_entries r,
                        json_each(
                            CASE
                                WHEN json_valid(r.payload_json)
                                 AND json_type(r.payload_json, '$.worktree.authorized_agent_ids') = 'array'
                                THEN json_extract(r.payload_json, '$.worktree.authorized_agent_ids')
                                ELSE '[]'
                            END
                        ) a
                        WHERE r.execution_root_id = ?2 AND a.value = ?1
                    )",
                    rusqlite::params![agent_id, root_id],
                    |r| r.get::<_, bool>(0),
                )?;
                already_present_on_existing_root
                    && tx.query_row(
                        "SELECT EXISTS(
                            SELECT 1 FROM agent_identities i
                            JOIN deletion_handoffs h
                              ON h.agent_id = i.agent_id
                             AND h.incarnation = COALESCE(json_extract(i.payload_json, '$.incarnation'), 1)
                            WHERE i.agent_id = ?1
                              AND i.status = 'deleted'
                              AND h.handed_off_at IS NOT NULL
                              AND h.completed_at IS NOT NULL
                        )
                        AND NOT EXISTS(
                            SELECT 1 FROM agent_states s
                            WHERE s.agent_id = ?1
                              AND (
                                NOT json_valid(s.payload_json)
                                OR json_array_length(s.payload_json, '$.attached_workspaces') > 0
                                OR json_extract(s.payload_json, '$.active_workspace_entry') IS NOT NULL
                                OR json_extract(s.payload_json, '$.worktree_session') IS NOT NULL
                                OR json_extract(s.payload_json, '$.current_run_id') IS NOT NULL
                                OR json_extract(s.payload_json, '$.current_turn_id') IS NOT NULL
                                OR json_extract(s.payload_json, '$.current_execution_binding') IS NOT NULL
                              )
                        )",
                        rusqlite::params![agent_id],
                        |r| r.get::<_, bool>(0),
                    )?
            }
        } else {
            false
        };
        if !allowed_historical_or_isolated {
            ensure_work_admission_tx(tx, agent_id)?;
        }
    }
    if let Some(registrar) = &tree.registered_by_agent_id {
        // Historical provenance is not a user. Preserve the legacy fence
        // until a versioned handoff has revoked the original permissions.
        let historical = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM deletion_handoffs WHERE agent_id=?1
                AND (incarnation=?2 OR ?2 IS NULL) AND handed_off_at IS NOT NULL)",
            rusqlite::params![registrar, tree.registered_by_incarnation],
            |r| r.get::<_, bool>(0),
        )?;
        if !historical {
            ensure_work_admission_tx(tx, registrar)?;
        }
    }
    Ok(())
}

/// A root cannot gain new users or change ownership while its owner is fenced.
pub fn ensure_root_admission_tx(tx: &Transaction<'_>, root_id: &str) -> Result<()> {
    let removing = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM deletion_resources WHERE execution_root_id=?1
             AND status='checking' AND intent_at IS NOT NULL)",
        [root_id],
        |r| r.get::<_, bool>(0),
    )?;
    if removing {
        bail!("worktree removal in progress");
    }
    let payload: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM execution_root_entries WHERE execution_root_id = ?1",
            [root_id],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(payload) = payload {
        let root: holon_domain::ExecutionRootEntry = serde_json::from_str(&payload)?;
        if let Some(worktree) = root.worktree {
            ensure_tree_admission_for_root_tx(tx, Some(root_id), &worktree)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
