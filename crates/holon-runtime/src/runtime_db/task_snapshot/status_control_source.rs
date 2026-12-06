//! Check the actual canonical cleanup completion, without mirroring its fields.
use super::*;
use crate::runtime_db::control_transition::OriginalControlWorktreeCompletion;

pub(in crate::runtime_db) fn register_control_worktree_completion_tx(
    tx: &Transaction<'_>,
    observed: &OriginalControlWorktreeCompletion<'_, '_>,
) -> Result<()> {
    let (key, obligation_id) = observed.source_in(tx)?;
    let completed: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM control_cancellation_obligations
         WHERE agent_id=?1 AND identity_incarnation=?2 AND command_id=?3
          AND obligation_id=?4 AND target_kind='worktree' AND state='completed'
          AND completion_evidence_json IS NOT NULL)",
        params![
            key.agent_id,
            i64::try_from(key.identity_incarnation)?,
            key.command_id,
            obligation_id
        ],
        |r| r.get(0),
    )?;
    ensure!(
        completed,
        "Control completion omitted its actual cleanup metadata"
    );
    Ok(())
}
