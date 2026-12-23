use super::tests::{identity, legacy};
use super::*;
use crate::types::{TaskKind, TaskRecord, TaskStatus};

fn task(id: &str) -> TaskRecord {
    let at = "2026-10-01T00:00:00.123456789Z".parse().unwrap();
    TaskRecord {
        id: id.into(),
        agent_id: "task-agent".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Completed,
        created_at: at,
        updated_at: at,
        parent_message_id: None,
        work_item_id: None,
        summary: Some(id.into()),
        detail: None,
        recovery: None,
    }
}
fn scope() -> InputEvidenceScope {
    InputEvidenceScope {
        agent_id: "task-agent".into(),
        identity_incarnation: 1,
    }
}
fn selected(id: &str) -> TaskDomainLoadRequest {
    TaskDomainLoadRequest {
        recovery_at: None,
        query: Default::default(),
        capture: TaskCaptureRequest {
            include_active: false,
            include_unsettled: false,
            terminal_limit: 0,
            recovery_source_ids: BTreeSet::new(),
            required_keys: BTreeSet::from([TaskKey::new(TaskFamily::Task, id)]),
        },
        record_limit: 32,
        byte_limit: 1024 * 1024,
    }
}

#[test]
fn original_query_inventory_qualifies_only_fixed_old_task_without_expanding_resident_window(
) -> Result<()> {
    let (_home, db) = legacy(true, |tx| {
        for i in 0..200 {
            repositories::upsert_task_tx(tx, &task(&format!("old-task-{i:03}")))?;
        }
        Ok(())
    })?;
    db.transaction(|tx| {
        let current = prepare_task_domain_snapshot_tx(tx, &scope(), &selected("old-task-199"))?
            .require_current()?;
        assert_eq!(current.resident.coverage().task_metadata.len(), 1);
        assert!(current
            .resident
            .capture(&selected("old-task-199").capture)?
            .lookup(&TaskKey::new(TaskFamily::Task, "old-task-199"))?
            .is_some());
        repositories::upsert_task_tx(tx, &task("late-unreceived"))?;
        assert!(
            prepare_task_domain_snapshot_tx(tx, &scope(), &selected("late-unreceived")).is_err()
        );
        let mut changed = task("old-task-198");
        changed.summary = Some("valid canonical drift".into());
        tx.execute(
            "UPDATE tasks SET summary=?1,payload_json=?2 WHERE task_id=?3",
            params![
                changed.summary,
                serde_json::to_string(&changed)?,
                changed.id
            ],
        )?;
        let drifted = prepare_task_domain_snapshot_tx(tx, &scope(), &selected("old-task-198"))?
            .require_current()?;
        assert!(drifted
            .resident
            .capture(&selected("old-task-198").capture)?
            .lookup(&TaskKey::new(TaskFamily::Task, "old-task-198"))?
            .is_some());
        Ok(())
    })?;
    db.transaction(|tx| {
        let mut successor = identity();
        successor.incarnation = 2;
        super::tests::clear_task_snapshot_metadata(tx)?;
        super::super::evidence::upsert_agent_identity_tx(tx, &successor)?;
        let scope = InputEvidenceScope {
            identity_incarnation: 2,
            ..scope()
        };
        assert!(prepare_task_domain_snapshot_tx(tx, &scope, &selected("old-task-196")).is_err());
        Ok(())
    })
}

#[test]
fn explicit_fixed_old_task_keeps_its_complete_settled_result_reverse_index() -> Result<()> {
    use crate::{
        runtime_db::task_result_settlement::{
            upsert_pending_tx, TaskResultSettlementDisposition, TaskResultSettlementRecord,
            TaskResultSettlementState,
        },
        types::{
            AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
        },
    };
    let (_home, db) = legacy(true, |tx| {
        for i in 0..200 {
            repositories::upsert_task_tx(tx, &task(&format!("old-completed-{i:03}")))?;
        }
        let mut target = task("z-old-with-result");
        target.detail = Some(
            serde_json::json!({"rejoin_obligation_id":target.id,"rejoin_generation":1,"parent_turn_id":"historical-parent-address"}),
        );
        repositories::upsert_task_tx(tx, &target)?;
        let mut source = MessageEnvelope::new(
            "task-agent",
            MessageKind::TaskResult,
            MessageOrigin::Task {
                task_id: target.id.clone(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "original owner missing result".into(),
            },
        );
        source.task_id = Some(target.id.clone());
        let (source, _) = super::super::evidence::append_message_tx(tx, &source)?;
        let mut result = TaskResultSettlementRecord::pending(&target, &source, target.updated_at)?
            .context("legacy result missing")?;
        result.state = TaskResultSettlementState::Settled;
        result.disposition = Some(TaskResultSettlementDisposition::OwnerMissing);
        result.settled_at = Some(target.updated_at);
        result.next_recheck_at = None;
        upsert_pending_tx(tx, &result)?;
        let state = crate::types::AgentState::new("task-agent");
        super::super::evidence::upsert_agent_state_tx(tx, &state)?;
        Ok(())
    })?;
    db.transaction(|tx| {
        let loaded = prepare_task_domain_snapshot_tx(tx, &scope(), &selected("z-old-with-result"))?
            .require_current()?;
        assert_eq!(
            loaded.resident.coverage().task_result_ids["z-old-with-result"].len(),
            1
        );
        let capture = loaded
            .resident
            .capture(&selected("z-old-with-result").capture)?;
        assert_eq!(
            capture
                .records
                .iter()
                .filter(|record| record.locator.key.family == TaskFamily::ResultSettlement)
                .count(),
            1
        );
        let result = capture
            .records
            .iter()
            .find(|record| record.locator.key.family == TaskFamily::ResultSettlement)
            .unwrap();
        assert_eq!(
            loaded.resident.coverage().task_result_ids["z-old-with-result"],
            BTreeSet::from([result.locator.key.id.clone()])
        );
        let weak = Arc::downgrade(result);
        let empty = loaded.resident.capture(&TaskCaptureRequest {
            include_active: false,
            include_unsettled: false,
            terminal_limit: 0,
            recovery_source_ids: BTreeSet::new(),
            required_keys: BTreeSet::new(),
        })?;
        assert!(
            empty.records.is_empty(),
            "unselected reverse metadata cannot pin historical bodies"
        );
        drop((capture, loaded));
        assert!(
            weak.upgrade().is_none(),
            "empty capture must not retain the domain's historical Result Arc"
        );
        drop(empty);
        Ok(())
    })
}
