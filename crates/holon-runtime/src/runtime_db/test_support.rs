//! Explicit Task-ready opt-in for tests; State-only fixtures stay State-only.

use super::task_snapshot::{
    prepare_task_domain_snapshot_with_budget_tx, TaskCurrentSnapshot, TaskDomainLoadRequest,
};
use crate::runtime::{
    input_evidence_budget::InputEvidenceBudgetLedger, resident_input_evidence::InputEvidenceScope,
};
use anyhow::{Context, Result};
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

/// Prepare in the caller's transaction with its exact capture/recovery selection
/// and budget. This does not seed Tasks, qualify writes, or retry failures.
pub(crate) fn prepare_current_task_fixture_tx(
    tx: &Transaction<'_>,
    scenario: &str,
    scope: &InputEvidenceScope,
    request: &TaskDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<TaskCurrentSnapshot> {
    prepare_task_domain_snapshot_with_budget_tx(tx, scope, request, ledger)
        .and_then(|snapshot| snapshot.require_current())
        .with_context(|| {
            format!(
                "Task fixture {scenario}: scope {} incarnation {}",
                scope.agent_id, scope.identity_incarnation
            )
        })
}

mod task_fixture_tests;
