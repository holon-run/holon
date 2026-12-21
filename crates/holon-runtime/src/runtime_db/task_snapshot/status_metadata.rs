//! An original metadata actor changes only already observed exact Task heads.
use super::*;
use crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger;

/// The original Source actor owns scope/admission and whole receipt ordering.
/// It calls this only for Current, prepared heads selected under held owners.
/// Source-only / NoState / retired actors must retain their unavailable ACK.
pub(in crate::runtime_db) fn refresh_task_status_metadata_tx<'a>(
    tx: &Transaction<'_>,
    scope: &'a InputEvidenceScope,
    expected_task_revision: u64,
    selected: &[Arc<QualifiedTaskFact>],
    _request: &'a TaskDomainLoadRequest,
    _ledger: &'a InputEvidenceBudgetLedger,
    _memory: Option<&'a mut super::super::dispatch_memory::DispatchMemoryTransactionBudget>,
) -> Result<Option<CommittedTaskDelta>> {
    refresh_task_status_metadata_for_scope_tx(tx, scope, expected_task_revision, selected)
}

/// One original multi-owner phase refreshes affected scopes without preparing
/// a missing domain or authorizing a new head.
pub(in crate::runtime_db) fn refresh_task_status_metadata_for_scope_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    expected_task_revision: u64,
    selected: &[Arc<QualifiedTaskFact>],
) -> Result<Option<CommittedTaskDelta>> {
    let Some(mut coverage) = loader::current_coverage(tx, scope)? else {
        return Ok(None);
    };
    ensure!(
        coverage.revision == expected_task_revision,
        TaskSnapshotError::RevisionMismatch {
            expected: expected_task_revision,
            actual: Some(coverage.revision)
        }
    );
    let mut seen = BTreeSet::new();
    for record in selected {
        ensure!(
            record.locator.scope == *scope && record.locator.key.family == TaskFamily::Task,
            "TaskStatus metadata actor selected a foreign scope or family"
        );
        let head = coverage
            .status
            .heads
            .get(&record.locator.key.id)
            .ok_or(TaskReadError::IncompleteStatusProjection)?;
        ensure!(
            head.task == record.locator
                && coverage.observations.get(&record.locator.key)
                    == Some(&TaskAvailability::Present),
            "TaskStatus metadata actor selected another original Task head"
        );
        ensure!(
            seen.insert(record.locator.key.id.as_str()),
            "TaskStatus metadata actor selected a duplicate Task"
        );
        ensure!(
            qualified_task_source_matches_tx(tx, scope, record)?,
            "TaskStatus metadata actor original Task publication changed"
        );
    }
    let observed = status_observation::observe_tx(tx, scope, selected)?;
    if observed
        .heads
        .iter()
        .all(|(id, head)| coverage.status.heads.get(id) == Some(head))
    {
        return Ok(None);
    }
    for (id, head) in observed.heads {
        coverage.status.heads.insert(id, head);
    }
    let base_revision = coverage.revision;
    coverage.revision = base_revision
        .checked_add(1)
        .context("TaskStatus metadata revision overflow")?;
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

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests;
