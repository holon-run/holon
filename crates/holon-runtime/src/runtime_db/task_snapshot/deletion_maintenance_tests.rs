use super::*;
use crate::types::{AgentDeletionJob, AgentDeletionPhase, AgentDeletionStatus};

fn job(db: &RuntimeDb) -> Result<AgentDeletionJob> {
    let identity = db.agent_identities().latest("task-agent")?.unwrap();
    let (_, mut job, _) =
        db.agent_deletions()
            .begin("task-agent", identity.revision, "test", false)?;
    job.status = AgentDeletionStatus::Running;
    job.phase = AgentDeletionPhase::Quiesce;
    db.agent_deletions().update(&job)?;
    Ok(job)
}
fn ledger() -> Result<InputEvidenceBudgetLedger> {
    Ok(InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?)
}
fn status(db: &RuntimeDb, id: &str) -> Result<TaskStatus> {
    Ok(db.tasks().latest(id)?.unwrap().status)
}
fn generation(db: &RuntimeDb, id: &str) -> Result<(Option<u64>, Option<u64>)> {
    Ok(db.connection()?.query_row(
        "SELECT identity_incarnation, task_publication_revision FROM tasks
         WHERE owner_agent_id='task-agent' AND task_id=?1",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

#[test]
fn deletion_task_no_state_cancels_qualified_and_raw_without_ready_or_new_qualification(
) -> Result<()> {
    let (_dir, db) = fresh()?;
    let ledger = ledger()?;
    let qualified = task("qualified-delete", TaskStatus::Running);
    let before = db
        .transaction(|tx| write_task(tx, &qualified))?
        .delta
        .revision;
    let raw = task("raw-delete", TaskStatus::Running);
    db.tasks().upsert(&raw)?;
    let job = job(&db)?;
    db.connection()?
        .execute("DELETE FROM agent_states WHERE agent_id='task-agent'", [])?;
    let qualified_revision = before + 1;
    for (id, generation_after, scope_revision) in [
        (
            &qualified.id,
            (Some(scope().identity_incarnation), Some(qualified_revision)),
            qualified_revision,
        ),
        (&raw.id, (None, None), qualified_revision + 1),
    ] {
        let (ack, identity) =
            db.cancel_task_for_deletion(&scope(), &job, id, at() + Duration::seconds(1), &ledger)?;
        assert!(ack.changed);
        assert_eq!(identity.status, AgentRegistryStatus::Deleting);
        assert!(ledger.report()?.observed_bytes > 0);
        drop(ack);
        assert_eq!(status(&db, id)?, TaskStatus::Cancelled);
        assert_eq!(generation(&db, id)?, generation_after);
        db.transaction(|tx| {
            let coverage = current_coverage(tx, &scope())?.unwrap();
            assert_eq!(coverage.revision, scope_revision);
            assert!(
                !coverage.active_complete
                    && !coverage.unsettled_complete
                    && !coverage.stop.pending_complete
            );
            Ok(())
        })?;
    }
    assert_eq!(
        generation(&db, &qualified.id)?,
        (Some(scope().identity_incarnation), Some(qualified_revision))
    );
    db.transaction(|tx| {
        assert_eq!(
            tx.query_row("SELECT COUNT(*) FROM agent_states", [], |r| r
                .get::<_, usize>(0))?,
            0
        );
        let qualified_key = TaskKey::new(TaskFamily::Task, &qualified.id);
        let raw_key = TaskKey::new(TaskFamily::Task, &raw.id);
        let proof = prepare_existing_task_maintenance_tx(
            tx,
            &scope(),
            &BTreeSet::from([qualified_key.clone(), raw_key.clone()]),
        )?;
        assert!(proof.before[&qualified_key].qualified);
        assert!(!proof.before[&raw_key].qualified);
        Ok(())
    })?;
    assert!(db
        .deletion_task_batch(&scope(), &job, &ledger)?
        .ids
        .is_empty());
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn deletion_task_publication_fault_rolls_back_original_cancellation_and_scope_metadata(
) -> Result<()> {
    let (_dir, db) = fresh()?;
    let ledger = ledger()?;
    let value = task("delete-fault", TaskStatus::Running);
    let version = db.transaction(|tx| write_task(tx, &value))?.delta.revision;
    let job = job(&db)?;
    let before = db.transaction(|tx| current_coverage(tx, &scope()))?;
    let business_row = || -> Result<(String, String)> {
        Ok(db.connection()?.query_row(
            "SELECT status,payload_json FROM tasks WHERE task_id=?1",
            [&value.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    };
    let business_before = business_row()?;
    // Fail publication only once the original business write has already run.
    db.connection()?.execute_batch(
        "CREATE TRIGGER fail_delete_task_publication
         BEFORE UPDATE OF task_publication_revision ON tasks
         WHEN OLD.task_id='delete-fault' AND OLD.status='cancelled'
              AND NEW.task_publication_revision > OLD.task_publication_revision
         BEGIN SELECT RAISE(ABORT,'delete-task-publication-fault'); END;",
    )?;
    let error = db
        .cancel_task_for_deletion(
            &scope(),
            &job,
            &value.id,
            at() + Duration::seconds(1),
            &ledger,
        )
        .err()
        .context("canonical publication fault missing")?;
    assert!(
        format!("{error:#}").contains("delete-task-publication-fault"),
        "{error:#}"
    );
    assert_eq!(business_row()?, business_before);
    assert_eq!(status(&db, &value.id)?, TaskStatus::Running);
    assert_eq!(
        generation(&db, &value.id)?,
        (Some(scope().identity_incarnation), Some(version))
    );
    assert_eq!(db.transaction(|tx| current_coverage(tx, &scope()))?, before);
    assert_eq!(ledger.report()?.observed_bytes, 0);
    db.connection()?
        .execute_batch("DROP TRIGGER fail_delete_task_publication")?;
    assert!(
        db.cancel_task_for_deletion(
            &scope(),
            &job,
            &value.id,
            at() + Duration::seconds(1),
            &ledger
        )?
        .0
        .changed
    );
    assert_eq!(status(&db, &value.id)?, TaskStatus::Cancelled);
    assert_eq!(
        generation(&db, &value.id)?,
        (Some(scope().identity_incarnation), Some(version + 1))
    );
    Ok(())
}

#[test]
fn deletion_task_job_incarnation_and_pruned_fences_precede_raw_business() -> Result<()> {
    let (_dir, db) = fresh()?;
    let ledger = ledger()?;
    let value = task("delete-fenced", TaskStatus::Running);
    db.transaction(|tx| write_task(tx, &value).map(|_| ()))?;
    let pruned = task("delete-pruned", TaskStatus::Running);
    let pruned_key = TaskKey::new(TaskFamily::Task, &pruned.id);
    let prune_revision = db.transaction(|tx| {
        write_task(tx, &pruned)?;
        let keys = BTreeSet::from([pruned_key.clone()]);
        let proof = prepare_existing_task_maintenance_tx(tx, &scope(), &keys)?;
        tx.execute("DELETE FROM tasks WHERE task_id=?1", [&pruned.id])?;
        let ack = register_existing_task_maintenance_tx(tx, proof, &keys)?;
        Ok(ack.invalidation.unwrap().revision)
    })?;
    // Historical business rows can reappear without restoring membership.
    db.tasks().upsert(&pruned)?;
    let job = job(&db)?;
    let wrong = InputEvidenceScope {
        agent_id: "task-agent".into(),
        identity_incarnation: 2,
    };
    assert!(db
        .cancel_task_for_deletion(
            &wrong,
            &job,
            &value.id,
            at() + Duration::seconds(1),
            &ledger
        )
        .is_err());
    let mut stale = job.clone();
    stale.attempts += 1;
    assert!(db
        .cancel_task_for_deletion(
            &scope(),
            &stale,
            &value.id,
            at() + Duration::seconds(1),
            &ledger
        )
        .is_err());
    let mut parent = job.clone();
    parent.mode = crate::types::AgentDeletionMode::ParentCleanup;
    db.agent_deletions().update(&parent)?;
    assert!(db
        .cancel_task_for_deletion(
            &scope(),
            &parent,
            &value.id,
            at() + Duration::seconds(1),
            &ledger
        )
        .is_err());
    db.agent_deletions().update(&job)?;
    let error = db
        .cancel_task_for_deletion(
            &scope(),
            &job,
            &pruned.id,
            at() + Duration::seconds(1),
            &ledger,
        )
        .err()
        .context("previously pruned Task reached deletion business write")?;
    assert!(
        format!("{error:#}").contains("cannot revive pruned ID"),
        "{error:#}"
    );
    assert_eq!(status(&db, &value.id)?, TaskStatus::Running);
    assert_eq!(status(&db, &pruned.id)?, TaskStatus::Running);
    assert_eq!(generation(&db, &pruned.id)?, (None, None));
    db.transaction(|tx| {
        assert_eq!(
            publication(tx, &scope(), &pruned_key)?,
            Some(TaskPublication {
                revision: prune_revision,
                availability: TaskAvailability::Pruned,
            })
        );
        assert_eq!(
            current_coverage(tx, &scope())?.unwrap().revision,
            prune_revision
        );
        Ok(())
    })?;
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn deleted_cleanup_repair_keeps_original_raw_cancellation_without_republishing() -> Result<()> {
    let (_dir, db) = fresh()?;
    let ledger = ledger()?;
    let value = task("deleted-repair", TaskStatus::Running);
    let version = db.transaction(|tx| write_task(tx, &value))?.delta.revision;
    let raw = task("deleted-repair-raw", TaskStatus::Running);
    let fenced = task("deleted-repair-fenced", TaskStatus::Running);
    db.tasks().upsert(&raw)?;
    db.tasks().upsert(&fenced)?;
    let mut identity = db.agent_identities().latest("task-agent")?.unwrap();
    identity.status = AgentRegistryStatus::Deleted;
    identity.deleted_at = Some(at());
    db.agent_identities().upsert(&identity)?;
    let job = job(&db)?;
    let before = db.transaction(|tx| current_coverage(tx, &scope()))?;
    assert_eq!(job.mode, crate::types::AgentDeletionMode::CleanupRepair);
    for id in [&value.id, &raw.id] {
        let (ack, actual) =
            db.cancel_task_for_deletion(&scope(), &job, id, at() + Duration::seconds(1), &ledger)?;
        assert!(ack.changed);
        assert_eq!(actual.status, AgentRegistryStatus::Deleted);
        drop(ack);
        assert_eq!(status(&db, id)?, TaskStatus::Cancelled);
    }
    assert_eq!(
        generation(&db, &value.id)?,
        (Some(scope().identity_incarnation), Some(version))
    );
    assert_eq!(generation(&db, &raw.id)?, (None, None));
    assert_eq!(db.transaction(|tx| current_coverage(tx, &scope()))?, before);
    // Keep repair mode/status valid and change only the identity incarnation.
    db.connection()?.execute(
        "UPDATE agent_identities SET payload_json=json_set(payload_json,'$.incarnation',2)
         WHERE agent_id='task-agent'",
        [],
    )?;
    let error = db
        .cancel_task_for_deletion(
            &scope(),
            &job,
            &fenced.id,
            at() + Duration::seconds(1),
            &ledger,
        )
        .err()
        .context("retired repair job accepted a different incarnation")?;
    assert!(
        format!("{error:#}").contains("identity/incarnation differs"),
        "{error:#}"
    );
    assert_eq!(status(&db, &fenced.id)?, TaskStatus::Running);
    assert_eq!(generation(&db, &fenced.id)?, (None, None));
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}

#[test]
fn deletion_task_predecode_material_rejects_large_damaged_body_and_id_batch_is_bounded(
) -> Result<()> {
    let (_dir, db) = fresh()?;
    let ledger = ledger()?;
    for n in 0..129 {
        db.tasks()
            .upsert(&task(&format!("delete-batch-{n:03}"), TaskStatus::Running))?;
    }
    let job = job(&db)?;
    let batch = db.deletion_task_batch(&scope(), &job, &ledger)?;
    assert_eq!(batch.ids.len(), 128);
    assert!(ledger.report()?.observed_bytes > 0);
    drop(batch);
    db.connection()?.execute(
        "UPDATE tasks SET payload_json=?1 WHERE task_id='delete-batch-000'",
        ["x".repeat(9 * 1024 * 1024)],
    )?;
    let error = db
        .cancel_task_for_deletion(
            &scope(),
            &job,
            "delete-batch-000",
            at() + Duration::seconds(1),
            &ledger,
        )
        .err()
        .context("large damaged body accepted")?;
    assert!(
        !matches!(
            error.downcast_ref::<TaskSnapshotError>(),
            Some(TaskSnapshotError::ResourceExhausted(_))
        ),
        "{error:#}"
    );
    assert_eq!(
        db.connection()?.query_row(
            "SELECT status FROM tasks WHERE task_id='delete-batch-000'",
            [],
            |r| r.get::<_, String>(0)
        )?,
        "running"
    );
    assert_eq!(ledger.report()?.observed_bytes, 0);
    Ok(())
}
