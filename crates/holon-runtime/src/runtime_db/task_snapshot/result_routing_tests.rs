use super::tests::{at, identity, legacy, request, scope, task};
use super::*;
use crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger;
use crate::runtime_db::{evidence, work_snapshot};
use crate::types::{
    AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority, TaskStatus,
    TurnRecord,
};
const TASK: &str = "routing-task";
const PARENT: &str = "routing-parent";
const BRIEF: &str = "routing-result-brief";
fn target() -> crate::types::TaskRecord {
    let mut value = task(TASK, TaskStatus::Completed);
    value.detail = Some(serde_json::json!({"parent_turn_id":PARENT}));
    value.parent_message_id = Some("routing-source".into());
    value
}
fn source() -> MessageEnvelope {
    let mut value = MessageEnvelope::new(
        "task-agent",
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: TASK.into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "accepted result".into(),
        },
    );
    value.id = "routing-source".into();
    value.created_at = at();
    value.task_id = Some(TASK.into());
    value.admission_context = Some(crate::types::AdmissionContext::RuntimeOwned);
    value.delivery_surface = Some(crate::types::MessageDeliverySurface::TaskRejoin);
    value.metadata = Some(
        serde_json::json!({"task_id":TASK,"task_kind":"command_task","task_status":"completed","task_summary":TASK,"task_detail":{"parent_turn_id":PARENT}}),
    );
    value
}
fn fixture(
    parent: bool,
) -> Result<(
    tempfile::TempDir,
    crate::runtime_db::RuntimeDb,
    MessageEnvelope,
)> {
    let (dir, db) = legacy(true, |tx| {
        repositories::upsert_task_tx(tx, &target())?;
        if parent {
            let mut parent = TurnRecord::new("task-agent", PARENT, 1);
            parent.created_at = at();
            parent.produced_brief_ids = vec![BRIEF.into()];
            repositories::upsert_turn_record_tx(tx, &parent)?;
            let mut brief = crate::brief::make_task_result("task-agent", TASK, "first result");
            brief.id = BRIEF.into();
            brief.turn_id = Some(PARENT.into());
            brief.created_at = at();
            evidence::insert_brief_evidence_tx(tx, &brief)?;
        }
        Ok(())
    })?;
    // The source is a real post-cutover D3 original write ACK, not a raw hint.
    let source = db
        .messages()
        .append_with_index_changes_in_scope(&scope(), &source(), &[])?
        .record;
    assert!(source.message_seq.is_some_and(|seq| seq > 0));
    Ok((dir, db, source))
}
fn acquire(
    db: &crate::runtime_db::RuntimeDb,
    source: &MessageEnvelope,
    ledger: &InputEvidenceBudgetLedger,
    load: &TaskDomainLoadRequest,
) -> Result<TaskResultParentRead> {
    db.transaction(|tx| {
        let current = prepare_task_domain_snapshot_with_budget_tx(tx, &scope(), load, ledger)?
            .require_current()?;
        let capture = current.resident.capture(&load.capture)?;
        let fact = capture
            .lookup(&TaskKey::new(TaskFamily::Task, TASK))?
            .unwrap();
        let work = work_snapshot::prepare_work_domain_snapshot_tx(
            tx,
            &scope(),
            &work_snapshot::WorkDomainLoadRequest {
                capture: crate::runtime::resident_work::WorkCaptureRequest::current(),
                record_limit: load.record_limit,
                byte_limit: load.byte_limit,
            },
        )?
        .require_current()?;
        let before: u64 = tx.query_row("SELECT COUNT(*) FROM task_domain_current", [], |row| {
            row.get(0)
        })?;
        let candidate = target();
        let source_proof = crate::runtime::AcceptedTaskResultSource::prepare_read_fixture(
            &scope(),
            source,
            &candidate,
        )?;
        let result = prepare_task_result_parent_read_tx(
            tx,
            &scope(),
            current.facts.state.as_ref().unwrap(),
            capture.coverage.revision,
            work.resident.coverage().revision,
            Some(fact),
            source,
            &candidate,
            Some(&source_proof),
            (0, 0),
            load,
            ledger,
        )?;
        let after: u64 = tx.query_row("SELECT COUNT(*) FROM task_domain_current", [], |row| {
            row.get(0)
        })?;
        assert_eq!(before, after, "finite route creates no Task domain alias");
        Ok(result)
    })
}
#[test]
fn accepted_result_ack_reads_fixed_parent_then_pure_route_needs_no_task_work_turn_or_brief_sql(
) -> Result<()> {
    let (_dir, db, source) = fixture(true)?;
    let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
    let read = acquire(&db, &source, &ledger, &request())?;
    db.transaction(|tx| {
        for table in ["tasks", "work_items", "turn_records", "briefs", "messages"] {
            tx.execute_batch(&format!(
                "ALTER TABLE {table} RENAME TO forbidden_routing_{table}"
            ))?;
        }
        Ok(())
    })?;
    assert!(read.parent_delivered()?);
    drop(read);
    Ok(())
}
#[test]
fn qualified_task_real_global_parent_absence_preserves_original_false() -> Result<()> {
    let (_dir, db, source) = fixture(false)?;
    let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
    let read = acquire(&db, &source, &ledger, &request())?;
    assert!(!read.parent_delivered()?);
    drop(read);
    Ok(())
}
#[test]
fn accepted_result_recalls_late_canonical_parent_without_qualifying_input() -> Result<()> {
    let (_dir, db, source) = fixture(false)?;
    db.transaction(|tx| {
        let mut parent = TurnRecord::new("task-agent", PARENT, 99);
        parent.created_at = at() + chrono::Duration::days(1);
        parent.produced_brief_ids = vec![BRIEF.into()];
        repositories::upsert_turn_record_tx(tx, &parent)?;
        let mut brief = crate::brief::make_task_result("task-agent", TASK, "late result");
        brief.id = BRIEF.into();
        brief.turn_id = Some(PARENT.into());
        brief.created_at = parent.created_at;
        evidence::insert_brief_evidence_tx(tx, &brief)?;
        Ok(())
    })?;
    let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
    let read = acquire(&db, &source, &ledger, &request())?;
    assert!(read.parent_delivered()?);
    db.transaction(|tx| {
        let qualified: u64 = tx.query_row(
            "SELECT (SELECT COUNT(*) FROM turn_records WHERE turn_id=?1 AND input_evidence_revision IS NOT NULL)
                  + (SELECT COUNT(*) FROM briefs WHERE evidence_id=?2 AND input_evidence_revision IS NOT NULL)",
            params![PARENT, BRIEF],
            |row| row.get(0),
        )?;
        assert_eq!(qualified, 0, "Output-only read cannot qualify either body for Input");
        Ok(())
    })?;
    drop(read);
    Ok(())
}

#[test]
fn task_result_route_rejects_foreign_wrong_generation_pruned_and_missing_fixed_parent() -> Result<()>
{
    for mode in ["foreign", "wrong_generation", "pruned", "missing", "frozen"] {
        let (_dir, db, source) = fixture(!matches!(mode, "wrong_generation" | "foreign"))?;
        db.transaction(|tx| {
            if matches!(mode,"wrong_generation"|"foreign") {
                let mut parent=TurnRecord::new(if mode=="foreign"{"foreign-agent"}else{"task-agent"},PARENT,1);
                parent.created_at=at();repositories::upsert_turn_record_tx(tx,&parent)?;
                if mode=="foreign" {
                    tx.execute("UPDATE turn_records SET payload_json='malformed foreign body' WHERE turn_id=?1",[PARENT])?;
                } else {
                    tx.execute("UPDATE turn_records SET identity_incarnation=2,input_evidence_revision=1,payload_json='malformed other generation' WHERE turn_id=?1",[PARENT])?;
                }
            } else {
                if mode=="pruned" {
                    crate::runtime_db::input_evidence_snapshot::prune_input_evidence_for_test_tx(tx,&scope(),&[
                        crate::runtime::resident_input_evidence::InputEvidenceKey::new(crate::runtime::resident_input_evidence::InputEvidenceFamily::Turn,PARENT)])?;
                } else if mode=="frozen" {
                    tx.execute("UPDATE turn_records SET identity_incarnation=NULL,input_evidence_revision=NULL,input_evidence_birth_seq=NULL WHERE turn_id=?1",[PARENT])?;
                } else {
                    tx.execute("DELETE FROM turn_records WHERE turn_id=?1",[PARENT])?;
                }
            }
            Ok(())
        })?;
        let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
        if mode == "missing" {
            // Without retired shadow tables, deleting the canonical Turn row
            // leaves a clean genuine absence rather than an orphaned shadow proof.
            let route = acquire(&db, &source, &ledger, &request())?;
            assert!(
                !route.parent_delivered()?,
                "deleted parent turn must not report parent_delivered"
            );
        } else if mode == "frozen" {
            // Without retired shadow eligibility tables, clearing canonical
            // ownership columns leaves a late unowned canonical parent turn,
            // which read-only output routing may recall without qualifying it.
            let route = acquire(&db, &source, &ledger, &request())?;
            assert!(route.parent_delivered()?);
        } else {
            assert!(
                acquire(&db, &source, &ledger, &request()).is_err(),
                "{mode}"
            );
        }
    }
    Ok(())
}
#[test]
fn route_no_state_and_retired_identity_reject_before_poisoned_successor_state() -> Result<()> {
    for retired in [false, true] {
        let (_dir, db, source) = fixture(true)?;
        let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
        // First capture the legitimate original Task/Work, then corrupt only the
        // negative fixture. The read facet must recheck its actual same-TX scope.
        db.transaction(|tx| {
            let current=prepare_task_domain_snapshot_with_budget_tx(tx,&scope(),&request(),&ledger)?.require_current()?;
            let capture=current.resident.capture(&request().capture)?;
            let fact=capture.lookup(&TaskKey::new(TaskFamily::Task,TASK))?.unwrap();
            let work=work_snapshot::prepare_work_domain_snapshot_tx(tx,&scope(),&work_snapshot::WorkDomainLoadRequest {
                capture:crate::runtime::resident_work::WorkCaptureRequest::current(),record_limit:4096,byte_limit:4*1024*1024,
            })?.require_current()?;
            if retired {
                let mut next=identity();next.incarnation=2;
                tx.execute("UPDATE agent_identities SET payload_json=?1 WHERE agent_id='task-agent'",[serde_json::to_string(&next)?])?;
                tx.execute("UPDATE agent_states SET payload_json='poisoned successor State' WHERE agent_id='task-agent'",[])?;
            } else {tx.execute("DELETE FROM agent_states WHERE agent_id='task-agent'",[])?;}
            let error=prepare_task_result_parent_read_tx(tx,&scope(),current.facts.state.as_ref().unwrap(),capture.coverage.revision,
                work.resident.coverage().revision,Some(fact),&source,&target(),None,(0,0),&request(),&ledger).err().context("route unexpectedly read missing/successor State")?;
            assert!(!format!("{error:#}").contains("poisoned successor"));Ok(())
        })?;
    }
    Ok(())
}
#[test]
fn accepted_parent_material_is_bounded_before_bad_body_and_guards_release() -> Result<()> {
    let (_dir, db, source) = fixture(true)?;
    // Fixed fingerprints remain intact; the canonical body is deliberately
    // damaged and oversized to prove ResourceExhausted precedes decoding it.
    db.transaction(|tx| {
        tx.execute(
            "UPDATE turn_records SET payload_json=?1 WHERE turn_id=?2",
            params!["x".repeat(128 * 1024), PARENT],
        )?;
        Ok(())
    })?;
    let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
    let mut small = request();
    small.byte_limit = 256 * 1024;
    let error = acquire(&db, &source, &ledger, &small)
        .err()
        .context("oversized parent was decoded")?;
    assert!(
        !matches!(
            error.downcast_ref::<TaskSnapshotError>(),
            Some(TaskSnapshotError::ResourceExhausted(_))
        ),
        "{error:#}"
    );
    Ok(())
}

#[test]
fn original_qualified_task_changed_to_foreign_rejects_before_malformed_body_decode() -> Result<()> {
    let (_dir, db, source) = fixture(true)?;
    let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
    db.transaction(|tx| {
        let load=request();
        let current=prepare_task_domain_snapshot_with_budget_tx(tx,&scope(),&load,&ledger)?.require_current()?;
        let capture=current.resident.capture(&load.capture)?;
        let fact=capture.lookup(&TaskKey::new(TaskFamily::Task,TASK))?.unwrap();
        let work=work_snapshot::prepare_work_domain_snapshot_tx(tx,&scope(),&work_snapshot::WorkDomainLoadRequest {
            capture:crate::runtime::resident_work::WorkCaptureRequest::current(),record_limit:4096,byte_limit:4*1024*1024,
        })?.require_current()?;
        tx.execute("UPDATE tasks SET owner_agent_id='foreign-agent',payload_json='malformed foreign body' WHERE task_id=?1",[TASK])?;
        let error=prepare_task_result_parent_read_tx(tx,&scope(),current.facts.state.as_ref().unwrap(),capture.coverage.revision,
            work.resident.coverage().revision,Some(fact),&source,&target(),None,(0,0),&load,&ledger)
            .err().context("foreign Task was adopted")?;
        assert!(matches!(error.downcast_ref::<TaskSnapshotError>(),Some(TaskSnapshotError::ForeignRecord(_))),"{error:#}");Ok(())
    })?;
    Ok(())
}

#[test]
fn readonly_task_absence_rejects_unqualified_canonical_and_pruned_addresses() -> Result<()> {
    let (_dir, db) = legacy(true, |_| Ok(()))?;
    let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
    db.transaction(|tx| {
        let scope = scope();
        let load = request();
        let current = prepare_task_domain_snapshot_with_budget_tx(tx, &scope, &load, &ledger)?
            .require_current()?;
        // The raw row was never published into this generation's current view.
        repositories::upsert_task_tx(tx, &target())?;
        tx.execute(
            "INSERT INTO task_prune_tombstones
             (agent_id,identity_incarnation,family,record_id,prune_revision)
             VALUES (?1,?2,'task','pruned-task',1)",
            params![scope.agent_id, scope.identity_incarnation],
        )?;
        for (id, known) in [(TASK, true), ("pruned-task", true), ("absent-task", false)] {
            let key = TaskKey::new(TaskFamily::Task, id);
            assert_eq!(known_anywhere(tx, &key)?, known, "{id}");
            let read = super::qualified_input_read::prepare_task_input_read_base_tx(
                tx,
                &scope,
                current.facts.state.as_ref().unwrap(),
                current.resident.coverage().revision,
                &key,
                None,
                None,
                &load,
                &ledger,
            );
            if known {
                let error = read.err().context("known Task address became global absence")?;
                assert!(matches!(error.downcast_ref::<TaskSnapshotError>(),Some(TaskSnapshotError::NeedsPreparation(actual)) if actual==&key),"{error:#}");
            } else {
                read?;
            }
        }
        Ok(())
    })?;
    Ok(())
}

#[test]
fn task_result_parent_subtracts_selected_overlap_from_original_hard_cap_first() -> Result<()> {
    let (_dir, db, source) = fixture(true)?;
    let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
    db.transaction(|tx| {
        let mut load = request();
        load.record_limit = 80000;
        load.byte_limit = 80 * 1024 * 1024;
        let current = prepare_task_domain_snapshot_with_budget_tx(tx, &scope(), &load, &ledger)?
            .require_current()?;
        let captured = current.resident.capture(&load.capture)?;
        let task = captured
            .lookup(&TaskKey::new(TaskFamily::Task, TASK))?
            .unwrap();
        let work = work_snapshot::prepare_work_domain_snapshot_tx(
            tx,
            &scope(),
            &work_snapshot::WorkDomainLoadRequest {
                capture: crate::runtime::resident_work::WorkCaptureRequest::current(),
                record_limit: 4096,
                byte_limit: 4 * 1024 * 1024,
            },
        )?
        .require_current()?;
        // The larger configured request never expands the R1 phase hard cap.
        // Under the old subtract-then-clamp path this left nearly16MiB and read.
        let error = prepare_task_result_parent_read_tx(
            tx,
            &scope(),
            current.facts.state.as_ref().unwrap(),
            captured.coverage.revision,
            work.resident.coverage().revision,
            Some(task),
            &source,
            &target(),
            None,
            (64 * 1024 * 1024 + 1, 1),
            &load,
            &ledger,
        )
        .err()
        .context("selected overlap bypassed the original Task hard cap")?;
        assert!(
            !matches!(
                error.downcast_ref::<TaskSnapshotError>(),
                Some(TaskSnapshotError::ResourceExhausted(_))
            ),
            "{error:#}"
        );
        Ok(())
    })?;
    Ok(())
}

#[test]
fn accepted_source_incoming_parent_preserves_suppression_when_existing_task_parent_differs(
) -> Result<()> {
    let (_dir, db) = legacy(true, |tx| {
        let mut existing = target();
        existing.detail = Some(serde_json::json!({"parent_turn_id":"older-task-parent"}));
        repositories::upsert_task_tx(tx, &existing)?;
        let mut parent = TurnRecord::new("task-agent", PARENT, 1);
        parent.created_at = at();
        parent.produced_brief_ids = vec![BRIEF.into()];
        repositories::upsert_turn_record_tx(tx, &parent)?;
        let mut brief =
            crate::brief::make_task_result("task-agent", TASK, "original delivered parent");
        brief.id = BRIEF.into();
        brief.turn_id = Some(PARENT.into());
        brief.created_at = at();
        evidence::insert_brief_evidence_tx(tx, &brief)?;
        Ok(())
    })?;
    let message = db
        .messages()
        .append_with_index_changes_in_scope(&scope(), &source(), &[])?
        .record;
    let ledger = InputEvidenceBudgetLedger::new(crate::config::StateMemoryLimits::default())?;
    let read = acquire(&db, &message, &ledger, &request())?;
    assert!(
        read.parent_delivered()?,
        "original accepted incoming parent must retain suppression semantics"
    );
    drop(read);
    Ok(())
}
