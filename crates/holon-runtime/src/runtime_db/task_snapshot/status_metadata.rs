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
mod tests {
    use super::*;
    use crate::types::{TaskKind, TaskStatus, WorkItemDelegationRecord, WorkItemDelegationState};

    fn fixture(tx: &Transaction<'_>) -> Result<(Arc<QualifiedTaskFact>, TaskCoverage)> {
        let scope = super::super::tests::scope();
        let request = super::super::tests::request();
        let mut task = super::super::tests::task("metadata-selected", TaskStatus::Running);
        task.kind = TaskKind::ChildAgentTask;
        task.detail = Some(serde_json::json!({"child_agent_id":"metadata-child"}));
        let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task, &task.id)]);
        let proof = prepare_task_write_tx(tx, &scope, &keys)?;
        repositories::upsert_task_tx(tx, &task)?;
        let mut facts = register_task_writes_tx(
            tx,
            &proof,
            &keys,
            &AgentState::new(&scope.agent_id),
            &request,
        )?;
        let record = facts
            .delta
            .records
            .iter()
            .find(|r| r.locator.key.id == task.id)
            .unwrap()
            .clone();
        facts.delta.coverage.status =
            status_observation::observe_tx(tx, &scope, std::slice::from_ref(&record))?;
        loader::persist_coverage(tx, &scope, &facts.delta.coverage)?;
        Ok((record, facts.delta.coverage))
    }

    #[test]
    fn metadata_finalizer_preserves_task_stop_query_output_and_advances_only_once() -> Result<()> {
        let (_home, db) = super::super::tests::fresh()?;
        let ledger = InputEvidenceBudgetLedger::new(Default::default())?;
        let scope = super::super::tests::scope();
        let request = super::super::tests::request();
        let (record, before) = db.transaction(fixture)?;
        let actual_before = db.tasks().latest(&record.locator.key.id)?.unwrap();
        let delegation = WorkItemDelegationRecord {
            delegation_id: "metadata-delegation".into(),
            parent_agent_id: "global-parent".into(),
            parent_work_item_id: "parent-work".into(),
            child_agent_id: "metadata-child".into(),
            child_work_item_id: "child-work".into(),
            state: WorkItemDelegationState::Open,
            result_summary: None,
            created_at: super::super::tests::at(),
            updated_at: super::super::tests::at(),
        };
        db.work_item_delegations().upsert(&delegation)?;
        let delta = db
            .transaction(|tx| {
                refresh_task_status_metadata_tx(
                    tx,
                    &scope,
                    before.revision,
                    std::slice::from_ref(&record),
                    &request,
                    &ledger,
                    None,
                )
            })?
            .unwrap();
        assert_eq!(delta.revision, before.revision + 1);
        assert!(
            delta.records.is_empty() && delta.stop_records.is_empty() && delta.removals.is_empty()
        );
        let mut expected = before.clone();
        expected.revision = delta.revision;
        expected.status = delta.coverage.status.clone();
        assert_eq!(delta.coverage, expected);
        assert_eq!(
            db.tasks().latest(&record.locator.key.id)?.unwrap(),
            actual_before
        );
        assert_eq!(
            delta.coverage.status.heads[&record.locator.key.id]
                .child_supervision(&record)?
                .unwrap()
                .delegation_id
                .as_deref(),
            Some("metadata-delegation")
        );
        let repeat = db.transaction(|tx| {
            refresh_task_status_metadata_tx(
                tx,
                &scope,
                delta.revision,
                std::slice::from_ref(&record),
                &request,
                &ledger,
                None,
            )
        })?;
        assert!(repeat.is_none());
        Ok(())
    }

    #[test]
    fn metadata_finalizer_rejects_old_revision_and_never_bootstraps_task_none() -> Result<()> {
        let (_home, db) = super::super::tests::fresh()?;
        let ledger = InputEvidenceBudgetLedger::new(Default::default())?;
        let scope = super::super::tests::scope();
        let request = super::super::tests::request();
        let (record, before) = db.transaction(fixture)?;
        let error = db
            .transaction(|tx| {
                refresh_task_status_metadata_tx(
                    tx,
                    &scope,
                    before.revision + 1,
                    std::slice::from_ref(&record),
                    &request,
                    &ledger,
                    None,
                )
            })
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref::<TaskSnapshotError>(),
            Some(TaskSnapshotError::RevisionMismatch { .. })
        ));
        db.transaction(|tx| {
            tx.execute("DELETE FROM task_domain_current WHERE agent_id=?1 AND identity_incarnation=?2",params![scope.agent_id,scope.identity_incarnation])?;
            assert!(refresh_task_status_metadata_tx(tx,&scope,before.revision,std::slice::from_ref(&record),&request,&ledger,None)?.is_none());
            assert!(!tx.query_row("SELECT EXISTS(SELECT 1 FROM task_domain_current WHERE agent_id=?1 AND identity_incarnation=?2)",params![scope.agent_id,scope.identity_incarnation],|row|row.get::<_,bool>(0))?);
            Ok(())
        })?;
        Ok(())
    }
}
