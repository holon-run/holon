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

pub(crate) fn ensure_tree_admission_tx(
    tx: &Transaction<'_>,
    tree: &holon_domain::WorktreeArtifactMetadata,
) -> Result<()> {
    ensure_tree_admission_for_root_tx(tx, None, tree)
}

fn ensure_tree_admission_for_root_tx(
    tx: &Transaction<'_>,
    root_id: Option<&str>,
    tree: &holon_domain::WorktreeArtifactMetadata,
) -> Result<()> {
    for agent_id in &tree.authorized_agent_ids {
        let isolated_for_root = if let Some(root_id) = root_id {
            tx.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM deletion_handoffs h
                    JOIN deletion_resources r USING(deletion_id, incarnation)
                    WHERE h.agent_id = ?1
                      AND h.handed_off_at IS NOT NULL
                      AND r.execution_root_id = ?2
                      AND r.status = 'retained'
                      AND r.reason = 'registration_conflict_retained'
                )",
                rusqlite::params![agent_id, root_id],
                |r| r.get::<_, bool>(0),
            )?
        } else {
            false
        };
        if !isolated_for_root {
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
