use super::*;
use crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger;
use crate::types::{
    TaskKind, TaskRecord, TaskStatus, WorkItemDelegationRecord, WorkItemDelegationState,
};

fn write(tx: &Transaction<'_>, task: &TaskRecord) -> Result<CommittedTaskFacts> {
    let scope = super::super::tests::scope();
    let keys = BTreeSet::from([TaskKey::new(TaskFamily::Task, &task.id)]);
    let proof = prepare_task_write_tx(tx, &scope, &keys)?;
    repositories::upsert_task_tx(tx, task)?;
    register_task_writes_tx(
        tx,
        &proof,
        &keys,
        &AgentState::new(&scope.agent_id),
        &super::super::tests::request(),
    )
}

#[test]
fn original_task_ack_contains_exact_status_and_child_index_without_canonical_readback() -> Result<()>
{
    let (_home, db) = super::super::tests::fresh()?;
    let scope = super::super::tests::scope();
    let request = super::super::tests::request();
    let before = db
        .transaction(|tx| prepare_task_domain_snapshot_tx(tx, &scope, &request)?.require_current())?
        .resident;
    let mut task = super::super::tests::task("loader-status", TaskStatus::Cancelled);
    task.kind = TaskKind::WorktreeSubagentTask;
    task.detail = Some(
        serde_json::json!({"child_agent_id":"loader-child","worktree":{"path":"/original","branch":"original"}}),
    );
    let delegation = WorkItemDelegationRecord {
        delegation_id: "loader-delegation".into(),
        parent_agent_id: "global-parent".into(),
        parent_work_item_id: "global-parent-work".into(),
        child_agent_id: "loader-child".into(),
        child_work_item_id: "global-child-work".into(),
        state: WorkItemDelegationState::Open,
        result_summary: None,
        created_at: task.created_at,
        updated_at: task.updated_at,
    };
    db.work_item_delegations().upsert(&delegation)?;
    let facts = db.transaction(|tx| write(tx, &task))?;
    let locator = &facts.delta.coverage.status.heads[&task.id].task;
    let index: (String, u64, String, String) = db.connection()?.query_row(
            "SELECT child_agent_id,task_revision,content_digest,projection_digest FROM task_status_child_observers WHERE agent_id=?1 AND identity_incarnation=?2 AND task_id=?3",
            params![scope.agent_id,scope.identity_incarnation,task.id],
            |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?)),
        )?;
    assert_eq!(
        index,
        (
            "loader-child".into(),
            locator.revision,
            locator.content_digest.clone(),
            locator.projection_digest.clone()
        )
    );
    let ledger = InputEvidenceBudgetLedger::new(Default::default())?;
    let resident = before
        .with_committed(&facts.delta)?
        .with_budget(ledger.clone())?;
    db.transaction(|tx| {
            tx.execute_batch("ALTER TABLE tasks RENAME TO status_task_body_forbidden;ALTER TABLE control_cancellation_obligations RENAME TO status_control_body_forbidden;ALTER TABLE work_item_delegations RENAME TO status_delegation_body_forbidden;")?;
            Ok(())
        })?;
    let captured = resident.capture(&request.capture)?;
    let record = captured
        .lookup(&TaskKey::new(TaskFamily::Task, &task.id))?
        .unwrap();
    let status = captured.task_status_projection(&task.id)?;
    assert_eq!(status.task, record.locator);
    let child = status.child_supervision(record)?.unwrap();
    assert_eq!(child.delegation_id.as_deref(), Some("loader-delegation"));
    assert_eq!(
        child.parent_work_item_id.as_deref(),
        Some("global-parent-work")
    );
    Ok(())
}

#[test]
fn actual_task_update_replaces_child_discovery_with_its_new_exact_version() -> Result<()> {
    let (_home, db) = super::super::tests::fresh()?;
    let scope = super::super::tests::scope();
    let mut task = super::super::tests::task("loader-child-update", TaskStatus::Running);
    task.kind = TaskKind::ChildAgentTask;
    task.detail = Some(serde_json::json!({"child_agent_id":"before-child"}));
    let before = db.transaction(|tx| write(tx, &task))?;
    task.updated_at += chrono::Duration::seconds(1);
    task.detail = Some(serde_json::json!({"child_agent_id":"after-child"}));
    let after = db.transaction(|tx| write(tx, &task))?;
    let previous = &before.delta.coverage.status.heads[&task.id];
    let next = &after.delta.coverage.status.heads[&task.id];
    assert_ne!(previous.task, next.task);
    let rows: Vec<(String,u64)> = db.connection()?.prepare(
            "SELECT child_agent_id,task_revision FROM task_status_child_observers WHERE agent_id=?1 AND identity_incarnation=?2 ORDER BY task_id",
        )?.query_map(params![scope.agent_id,scope.identity_incarnation], |row| Ok((row.get(0)?,row.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    assert_eq!(rows, vec![("after-child".into(), next.task.revision)]);
    Ok(())
}
