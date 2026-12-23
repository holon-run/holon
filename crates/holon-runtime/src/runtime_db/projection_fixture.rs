use anyhow::Result;
use rusqlite::Transaction;

/// Simulate the projection cleanup before advancing an identity in stale-source
/// tests. Leave the original command and receipts available to recovery.
pub(crate) fn clear_private_projection_fixture_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
) -> Result<()> {
    for table in [
        "work_domain_wait_edges",
        "work_domain_result_heads",
        "task_domain_current",
        "work_domain_current",
        "scheduling_domain_current",
        "task_prune_tombstones",
        "work_prune_tombstones",
        "scheduling_prune_tombstones",
        "current_read_prune_tombstones",
    ] {
        tx.execute(
            &format!("DELETE FROM {table} WHERE agent_id=?1"),
            [agent_id],
        )?;
    }
    tx.execute(
        "DELETE FROM runtime_sequences WHERE scope_key=?1
         AND domain IN ('task_birth','input_evidence_birth')",
        [agent_id],
    )?;
    Ok(())
}
