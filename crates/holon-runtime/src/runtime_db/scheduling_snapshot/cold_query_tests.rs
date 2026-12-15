use super::*;

fn read_summary(db: &RuntimeDb) -> Result<crate::runtime_db::cold_summary::ColdSummaryRead> {
    let budget = ledger()?;
    db.with_read(|conn| {
        let tx = conn.transaction()?;
        crate::runtime_db::cold_summary::load_tx(&tx, &scope(), &budget)
    })
}

#[test]
fn cold_summary_legacy_discovery_never_acknowledges_membership() -> Result<()> {
    let (_home, db) = legacy(true, |tx| {
        repositories::upsert_timer_tx(tx, &timer("fixed", TimerStatus::Active))
    })?;
    let budget = ledger()?;
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM scheduling_domain_current WHERE agent_id=?1",
            [&scope().agent_id],
        )?;
        Ok(())
    })?;
    for _ in 0..2 {
        let domains = read_summary(&db)?.domains.context("legacy State")?;
        assert_eq!(domains.scheduling.records.len(), 1);
        assert!(db.with_read(|conn| Ok(conn.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM scheduling_domain_current WHERE agent_id=?1)",
            [&scope().agent_id],
            |r| r.get::<_, bool>(0),
        )?))?);
    }
    // Publication remains a separate operation. Strict reads work afterwards.
    db.transaction(|tx| prepare_scheduling_domain_snapshot_tx(tx, &scope(), &request(), &budget))?;
    db.with_read(|conn| {
        let tx = conn.transaction()?;
        load_scheduling_domain_snapshot_tx(&tx, &scope(), &request(), &budget)?
            .require_current()?;
        Ok(())
    })?;
    assert_eq!(
        read_summary(&db)?.domains.unwrap().scheduling.records.len(),
        1
    );
    Ok(())
}

#[test]
fn legacy_complete_empty_no_state_summary_requires_all_original_domain_proofs() -> Result<()> {
    let (_home, db) = legacy(true, |_| Ok(()))?;
    db.connection()?.execute(
        "DELETE FROM agent_states WHERE agent_id=?1",
        [&scope().agent_id],
    )?;
    let read = read_summary(&db)?;
    assert!(read.domains.is_none());
    assert_eq!(read.identity, identity());
    assert!(db.agent_states().latest(&scope().agent_id)?.is_none());
    drop(read);
    // Remove only the Task proof from the adopted seed; the other domain proofs stay intact.
    let updated = db.connection()?.execute(
        "UPDATE episode_continuity_seeds
         SET roots_json=json_remove(roots_json,'$.task_domain_checkpoint')
         WHERE seed_id=(SELECT seed_id FROM agent_episode_continuity
                        WHERE agent_id=?1 AND identity_incarnation=?2)
           AND json_type(roots_json,'$.task_domain_checkpoint.record_digests')='object'",
        params![scope().agent_id, scope().identity_incarnation],
    )?;
    assert_eq!(updated, 1);
    let error = read_summary(&db)
        .err()
        .context("missing Task proof must refuse NoState Summary")?;
    assert!(
        format!("{error:#}").contains("complete empty-domain continuity"),
        "{error:#}"
    );
    Ok(())
}

#[test]
fn no_state_summary_rejects_pruned_or_foreign_incarnation_members_as_metadata() -> Result<()> {
    let (_home, db) = legacy(true, |_| Ok(()))?;
    db.connection()?.execute(
        "DELETE FROM agent_states WHERE agent_id=?1",
        [&scope().agent_id],
    )?;
    // A leftover domain member is not absence, even when its body has been
    // pruned or it belongs to a different incarnation of this Agent ID.
    db.connection()?.execute(
        "INSERT INTO task_prune_tombstones(agent_id,identity_incarnation,family,record_id,prune_revision)
         VALUES(?1,?2,'task','old-pruned-task',1)",
        params![scope().agent_id, scope().identity_incarnation + 1],
    )?;
    let error = read_summary(&db)
        .err()
        .context("foreign pruned membership must refuse NoState")?;
    assert!(
        format!("{error:#}").contains("unproved task_prune_tombstones members"),
        "{error:#}"
    );
    assert!(db.agent_states().latest(&scope().agent_id)?.is_none());
    Ok(())
}
#[test]
fn original_fixed_empty_no_state_query_stays_metadata_and_does_not_adopt_later_row() -> Result<()> {
    let (_home, db) = legacy(true, |_| Ok(()))?;
    db.transaction(|tx| {
        tx.execute(
            "DELETE FROM agent_states WHERE agent_id=?1",
            [&scope().agent_id],
        )?;
        Ok(())
    })?;
    let budget = ledger()?;
    let read =
        db.transaction(|tx| prepare_cold_scheduling_query_tx(tx, &scope(), &request(), &budget))?;
    assert!(matches!(
        read,
        ColdSchedulingQuery::ProvenEmptyNoState { .. }
    ));
    drop(read);
    db.transaction(|tx| {
        repositories::upsert_timer_tx(tx, &timer("late-raw-no-state", TimerStatus::Active))
    })?;
    let error = db
        .transaction(|tx| prepare_cold_scheduling_query_tx(tx, &scope(), &request(), &budget))
        .err()
        .context("fixed empty cannot adopt a later canonical body")?;
    assert!(
        matches!(
            error.downcast_ref::<SchedulingReadError>(),
            Some(SchedulingReadError::IncompleteLive)
        ),
        "{error:#}"
    );
    let counts:(usize,usize)=db.connection()?.query_row("SELECT (SELECT COUNT(*) FROM agent_states),(SELECT COUNT(*) FROM scheduling_domain_current)",[],|row|Ok((row.get(0)?,row.get(1)?)))?;
    assert_eq!(counts, (0, 0));
    Ok(())
}
