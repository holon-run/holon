//! Admission checks shared by parent cleanup and idle runtime retirement.
//!
//! These queries run in the deletion admission transaction. Producers check
//! the durable fence in the same transaction as their new work/reference.

use anyhow::{bail, Result};
use rusqlite::{OptionalExtension, Transaction};

/// Versioned jobs fence admission independently of cancellation mode.
pub fn ensure_work_admission_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<()> {
    let fenced: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_deletion_jobs j
         JOIN agent_identities i ON i.agent_id = j.agent_id
         WHERE j.agent_id = ?1 AND i.status != 'active'
           AND (json_extract(j.payload_json, '$.mode') = 'parent_cleanup'
                OR EXISTS (SELECT 1 FROM deletion_handoffs h WHERE h.deletion_id=j.deletion_id)))",
        [agent_id],
        |row| row.get(0),
    )?;
    if fenced {
        bail!("agent_cleanup_fenced: agent {agent_id} is being deleted");
    }
    Ok(())
}

pub(crate) fn ensure_tree_admission_tx(
    tx: &Transaction<'_>,
    tree: &holon_domain::WorktreeArtifactMetadata,
) -> Result<()> {
    for agent_id in &tree.authorized_agent_ids {
        ensure_work_admission_tx(tx, agent_id)?;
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
            ensure_tree_admission_tx(tx, &worktree)?;
        }
    }
    Ok(())
}
