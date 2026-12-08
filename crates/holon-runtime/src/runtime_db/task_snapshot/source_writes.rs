//! Metadata-only original Message ACKs refresh already observed Task heads.
use super::super::input_evidence_snapshot::canonical_input;
use super::*;
use crate::runtime::{
    input_evidence_budget::InputEvidenceBudgetLedger,
    resident_input_evidence::{CommittedInputEvidenceDelta, PreparedInputEvidence},
};

/// Only the enclosing transaction without another Task finalizer uses this API.
/// It preserves all Task/Stop bodies, selectors and negative observations.
pub(crate) fn register_task_source_metadata_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    input: &CommittedInputEvidenceDelta,
    _request: &TaskDomainLoadRequest,
    _ledger: &InputEvidenceBudgetLedger,
    _memory: Option<&mut super::super::dispatch_memory::DispatchMemoryTransactionBudget>,
) -> Result<Option<CommittedTaskDelta>> {
    if !input
        .records
        .iter()
        .any(|record| matches!(record.record, PreparedInputEvidence::Message(_)))
        && !input
            .removals
            .iter()
            .any(|removed| removed.key.family == InputEvidenceFamily::Message)
        && input.output_recall_invalidation.is_none()
    {
        return Ok(None);
    }
    if let Some(invalidation) = &input.output_recall_invalidation {
        ensure!(
            invalidation.belongs_to(scope),
            "focused Output prune crossed scope"
        );
    }
    let Some(mut coverage) = loader::current_coverage(tx, scope)? else {
        return Ok(None);
    };
    if coverage.output.window.is_none() {
        return Ok(None);
    }
    maintenance::require_existing_maintenance_scope_tx(tx, scope)?;
    let has_state: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_states WHERE agent_id=?1)",
        [&scope.agent_id],
        |row| row.get(0),
    )?;
    if !has_state {
        // Existing NoState actors keep TaskNone; this metadata helper cannot
        // acquire a Current domain or install its historical Task/Stop bodies.
        return Ok(None);
    }
    for record in &input.records {
        if let PreparedInputEvidence::Message(message) = &record.record {
            ensure!(
                record.locator.scope == *scope
                    && record.locator.key
                        == InputEvidenceKey::new(InputEvidenceFamily::Message, &message.id),
                "Task source ACK crossed scope/key"
            );
            let revision = canonical_input::revision_on(tx, scope, &record.locator.key)?;
            ensure!(
                revision == Some(record.locator.revision)
                    && canonical_input::prune_revision_on(tx, scope, &record.locator.key)?
                        .is_none(),
                "Task source ACK differs from its actual canonical Input version"
            );
        }
    }
    for removed in &input.removals {
        if removed.key.family == InputEvidenceFamily::Message {
            ensure!(removed.scope == *scope, "Task source removal crossed scope");
            let revision = canonical_input::prune_revision_on(tx, scope, &removed.key)?;
            ensure!(
                revision == Some(removed.revision),
                "Task source removal lacks its actual pruning ACK"
            );
        }
    }
    let base_revision = coverage.revision;
    let tasks = coverage
        .output
        .heads
        .values()
        .map(|head| &head.task)
        .collect::<Vec<_>>();
    for task in &tasks {
        ensure!(
            task.scope == *scope
                && coverage.observations.get(&task.key) == Some(&TaskAvailability::Present),
            "Task source head lacks original Task observation"
        );
        ensure!(
            publication(tx, scope, &task.key)?.is_some_and(|publication| {
                publication.availability == TaskAvailability::Present
                    && publication.revision == task.revision
            }),
            "Task source head has a changed canonical Task publication"
        );
    }
    let output = query_sources::observe_output_heads_tx(tx, scope, &tasks)?;
    if output == coverage.output && input.output_recall_invalidation.is_none() {
        return Ok(None);
    }
    coverage.output = output;
    coverage.revision = base_revision
        .checked_add(1)
        .context("Task source revision overflow")?;
    loader::persist_coverage(tx, scope, &coverage)?;
    Ok(Some(CommittedTaskDelta {
        scope: scope.clone(),
        base_revision,
        prepared_base: None,
        revision: coverage.revision,
        coverage,
        records: Vec::new(),
        stop_records: Vec::new(),
        removals: BTreeMap::new(),
    }))
}
