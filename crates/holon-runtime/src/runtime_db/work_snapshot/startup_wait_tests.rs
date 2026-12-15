use super::*;
use crate::runtime_db::{
    input_evidence_snapshot::legacy_recovery::ExclusiveStartupInputRecovery,
    transitions::{StartupInputRecoveryScope, TransitionFaultPoint},
    RuntimeDbLock,
};

#[test]
fn startup_filtered_write_ids_keep_empty_shortcut_and_candidate_fence() -> Result<()> {
    let (_dir, db) = fresh()?;
    let late = active_wait("unqualified-filtered-wait")?;
    db.transaction(|tx| {
        repositories::upsert_wait_condition_with_writes_tx(tx, &late)?;
        let candidates = BTreeSet::from([late.id.clone()]);
        let proof = prepare_existing_work_wait_cleanup_tx(
            tx,
            &scope(),
            &candidates,
            &request(),
            crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
        )?;
        let mut writes = repositories::WaitConditionWrites {
            primary_applied: true,
            wait_ids: candidates,
            turn_ids: BTreeSet::from(["unused-turn-路".to_owned()]),
        };
        let turn_ptr = writes.turn_ids.first().unwrap().as_ptr();
        // Even an invalid epilogue is not examined for an empty intersection.
        assert!(
            register_existing_work_wait_cleanup_tx(tx, &proof, &writes, None, &request(),)?
                .is_none()
        );
        writes.wait_ids.insert("not-a-prepared-candidate".into());
        let error = register_existing_work_wait_cleanup_tx(tx, &proof, &writes, None, &request())
            .unwrap_err();
        assert!(error.to_string().contains("unprepared actual Wait writes"));
        assert!(writes.primary_applied);
        assert_eq!(writes.turn_ids.first().unwrap().as_ptr(), turn_ptr);
        Ok(())
    })
}

#[test]
fn startup_filtered_write_ids_publish_only_qualified_cancelled_waits() -> Result<()> {
    let (_dir, db) = fresh()?;
    let qualified = active_wait("qualified-filtered-wait")?;
    let late_owner = work("late-filtered-owner", WorkItemState::Open);
    let mut late = active_wait("late-filtered-wait")?;
    late.work_item_id = Some(late_owner.id.clone());
    db.transaction(|tx| {
        write_qualified_wait(tx, &qualified, &request())?;
        repositories::insert_new_work_item_tx(tx, &late_owner)?;
        assert_eq!(
            repositories::upsert_wait_condition_with_writes_tx(tx, &late)?.wait_ids,
            BTreeSet::from([late.id.clone()])
        );
        let proof = prepare_existing_work_wait_cleanup_tx(
            tx,
            &scope(),
            &BTreeSet::from([qualified.id.clone(), late.id.clone()]),
            &request(),
            crate::runtime::versioned_domain::ScopeLiveness::ActiveOnly,
        )?;
        let mut writes = repositories::WaitConditionWrites::default();
        for source in [&qualified, &late] {
            let mut cancelled = source.clone();
            cancelled.status = WaitConditionStatus::Cancelled;
            cancelled.updated_at += chrono::Duration::seconds(1);
            cancelled.cancelled_at = Some(cancelled.updated_at);
            writes.extend(repositories::upsert_wait_condition_with_writes_tx(
                tx, &cancelled,
            )?)?;
        }
        let state = ContextDurableRead::new(tx, "agent-a")
            .scope_facts()?
            .state
            .unwrap();
        let facts =
            register_existing_work_wait_cleanup_tx(tx, &proof, &writes, Some(&state), &request())?
                .context("qualified cancellation lost its finalizer")?;
        let expected_key = WorkKey::new(WorkFamily::Wait, &qualified.id);
        assert_eq!(facts.delta.records.len(), 1);
        assert_eq!(facts.delta.records[0].key, expected_key);
        assert!(!facts
            .delta
            .coverage
            .unresolved_wait_ids
            .contains(&qualified.id));
        assert!(!facts
            .delta
            .coverage
            .observations
            .contains_key(&WorkKey::new(WorkFamily::Wait, &late.id),));
        assert_eq!(
            writes.wait_ids,
            BTreeSet::from([qualified.id.clone(), late.id.clone()])
        );
        Ok(())
    })
}

fn active_wait(id: &str) -> Result<WaitConditionRecord> {
    let mut wait = task_wait(id, "missing-startup-task", "unused-trigger")?;
    wait.status = WaitConditionStatus::Active;
    wait.resolved_at = None;
    wait.trigger_message_id = None;
    wait.triggered_at = None;
    Ok(wait)
}
async fn cleanup(
    db: &RuntimeDb,
    dir: &std::path::Path,
    scopes: &[StartupInputRecoveryScope],
    fault: Option<TransitionFaultPoint>,
) -> Result<(usize, BTreeMap<String, AgentState>)> {
    let path = dir.join("startup-maintenance.lock");
    let lease = RuntimeDbLock::try_lock(&path)?;
    let handoff = tokio::sync::Mutex::new(());
    let held = handoff.lock().await;
    let capability =
        ExclusiveStartupInputRecovery::for_pre_activation_host(db, &lease, &path, &held)?;
    db.agent_states()
        .reconcile_stale_waits_at_startup_in_scopes(scopes, &capability, &request(), fault)
}

#[tokio::test]
async fn startup_qualified_wait_cleanup_preserves_pending_input_for_live_agent() -> Result<()> {
    use crate::types::{Priority, QueueEntryRecord, QueueEntryStatus};

    let (dir, db) = fresh()?;
    let wait = active_wait("qualified-stale-wait")?;
    db.transaction(|tx| write_qualified_wait(tx, &wait, &request()).map(|_| ()))?;
    let entry = QueueEntryRecord {
        message_id: "pending-at-startup".into(),
        agent_id: wait.agent_id.clone(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Interrupted,
        created_at: time(),
        updated_at: time(),
    };
    db.queue_entries().upsert(&entry)?;

    let scopes = db.startup_input_recovery_scopes(std::slice::from_ref(&wait.agent_id))?;
    let wait_revision = || -> Result<i64> {
        Ok(db.connection()?.query_row(
            "SELECT work_publication_revision FROM wait_conditions WHERE wait_condition_id = ?1",
            [&wait.id],
            |row| row.get(0),
        )?)
    };
    let original = wait_revision()?;
    assert!(cleanup(
        &db,
        dir.path(),
        &scopes,
        Some(TransitionFaultPoint::BeforeCommit)
    )
    .await
    .is_err());
    assert_eq!(wait_revision()?, original);
    assert_eq!(
        db.wait_conditions().latest_for_agent(&wait.agent_id)?[0].status,
        WaitConditionStatus::Active
    );
    let (count, states) = cleanup(&db, dir.path(), &scopes, None).await?;
    assert_eq!(count, 1);
    assert_eq!(states[&wait.agent_id].pending, 1);
    assert_eq!(db.queue_entries().latest(&entry.message_id)?, Some(entry));
    assert_eq!(
        db.wait_conditions().latest_for_agent(&wait.agent_id)?[0].status,
        WaitConditionStatus::Cancelled
    );
    let published = wait_revision()?;
    assert!(published > original);
    let (again, _) = cleanup(&db, dir.path(), &scopes, None).await?;
    assert_eq!(again, 0);
    assert_eq!(wait_revision()?, published);
    Ok(())
}

fn unbound_at_v89(with_identity: bool) -> Result<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("runtime.sqlite");
    let mut connection = Connection::open(&path)?;
    ensure_migration_table(&connection)?;
    for migration in MIGRATIONS.iter().filter(|m| m.version <= 89) {
        apply_migration(&mut connection, migration)?;
    }
    let wait = active_wait("fixed-legacy-wait")?;
    {
        let tx = connection.transaction()?;
        if with_identity {
            upsert_agent_identity_tx(&tx, &identity())?;
        }
        let mut state = AgentState::new("agent-a");
        state.status = crate::types::AgentStatus::Stopped;
        upsert_agent_state_tx(&tx, &state)?;
        raw_legacy_wait(&tx, &wait)?;
        let _ = time;
        tx.commit()?;
    }
    Ok(dir)
}

fn open_legacy_dir(dir: &tempfile::TempDir) -> Result<RuntimeDb> {
    RuntimeDb::open_and_migrate(
        dir.path().join("runtime.sqlite"),
        dir.path().join("runtime.lock"),
    )
}

fn legacy_seed(connection: &Connection) -> Result<String> {
    Ok(connection.query_row(
        "SELECT seed_id FROM episode_continuity_seeds WHERE agent_id='agent-a'",
        [],
        |r| r.get(0),
    )?)
}

#[test]
fn v125_leaves_unbound_and_unsealed_seed_rows_unowned() -> Result<()> {
    // 1. Unbound legacy rows (no agent_identities) remain unowned (NULL) after v125.
    let unbound_dir = unbound_at_v89(false)?;
    let unbound_db = open_legacy_dir(&unbound_dir)?;
    strip_retired_work_tables(&unbound_db)?;
    let unbound_owner: (Option<i64>, Option<i64>) = unbound_db.connection()?.query_row(
        "SELECT identity_incarnation, work_publication_revision FROM wait_conditions WHERE wait_condition_id='fixed-legacy-wait'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!(unbound_owner, (None, None));

    // 2. Bound identity with unsealed import_required=1 seed also stays unowned (NULL)
    // through v125..=v133, and v134 fails closed before dropping storage_domains.
    let unsealed_dir = unbound_at_v89(true)?;
    let mut connection = Connection::open(unsealed_dir.path().join("runtime.sqlite"))?;
    for migration in MIGRATIONS.iter().filter(|m| (90..125).contains(&m.version)) {
        apply_migration(&mut connection, migration)?;
    }
    let seed = legacy_seed(&connection)?;
    connection.execute(
        "UPDATE episode_continuity_seeds SET import_required=1 WHERE seed_id=?1",
        [&seed],
    )?;
    for migration in MIGRATIONS
        .iter()
        .filter(|m| (125..=133).contains(&m.version))
    {
        apply_migration(&mut connection, migration)?;
    }
    let unsealed_owner: (Option<i64>, Option<i64>) = connection.query_row(
        "SELECT identity_incarnation, work_publication_revision FROM wait_conditions WHERE wait_condition_id='fixed-legacy-wait'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!(unsealed_owner, (None, None));
    drop(connection);
    assert!(open_legacy_dir(&unsealed_dir).is_err());
    Ok(())
}

#[test]
fn v125_only_carries_forward_a_proven_v124_startup_cancellation_for_bound_identity() -> Result<()> {
    for valid_anchor in [true, false] {
        let dir = unbound_at_v89(true)?;
        let mut connection = Connection::open(dir.path().join("runtime.sqlite"))?;
        for migration in MIGRATIONS.iter().filter(|m| (90..125).contains(&m.version)) {
            apply_migration(&mut connection, migration)?;
        }
        holon_storage::migrations::backfill_wait_condition_payload_columns(&connection)?;
        let seed = legacy_seed(&connection)?;
        let key = WorkKey::new(WorkFamily::Wait, "fixed-legacy-wait");
        let tx = connection.transaction()?;
        let before = stored_on(&tx, "agent-a", &key)?.context("missing v124 Wait")?;
        let captured_digest: String = tx.query_row(
            "SELECT content_digest FROM work_domain_eligibility
             WHERE seed_id=?1 AND family='wait' AND record_id=?2",
            params![seed, key.id],
            |r| r.get(0),
        )?;
        assert_eq!(
            before.digest(),
            captured_digest,
            "v124 fixture body before cancellation"
        );
        let mut wait = repositories::decode_wait_condition_payload(&before.payload)?;
        assert_eq!(wait.status, WaitConditionStatus::Active);
        wait.status = WaitConditionStatus::Cancelled;
        wait.updated_at += chrono::Duration::seconds(1);
        wait.cancelled_at = Some(wait.updated_at);
        assert!(repositories::upsert_wait_condition_with_writes_tx(&tx, &wait)?.primary_applied);
        let after = stored_on(&tx, "agent-a", &key)?.context("missing cancelled v124 Wait")?;
        let anchor = if valid_anchor {
            before.digest()
        } else {
            after.digest()
        };
        tx.execute(
            "INSERT INTO work_domain_seed_recovery_current
                (seed_id,family,record_id,original_digest,content_digest,revision)
             VALUES(?1,'wait',?2,?3,?4,1)",
            params![seed, key.id, anchor, after.digest()],
        )?;
        tx.commit()?;
        drop(connection);

        let db = open_legacy_dir(&dir)?;
        strip_retired_work_tables(&db)?;
        db.transaction(|tx| {
            assert_eq!(publication(tx, &scope(), &key)?.is_some(), valid_anchor);
            let mut selected = request();
            selected.capture.mandatory_roots.insert(key.clone());
            let loaded = prepare_work_domain_snapshot_tx(tx, &scope(), &selected);
            if valid_anchor {
                let captured = loaded?
                    .require_current()?
                    .resident
                    .capture(&selected.capture)?;
                assert!(captured.records.iter().any(|row| matches!(
                    &row.record,
                    CanonicalWorkRecord::Wait(w)
                        if w.id == key.id && w.status == WaitConditionStatus::Cancelled
                )));
            } else {
                assert!(matches!(
                    loaded.unwrap_err().downcast_ref::<WorkSnapshotError>(),
                    Some(WorkSnapshotError::NeedsPreparation(_))
                ));
            }
            Ok(())
        })?;
    }
    Ok(())
}
#[tokio::test]
async fn startup_current_identity_without_state_updates_only_existing_wait_qualification(
) -> Result<()> {
    let wait = active_wait("state-less-fixed-wait")?;
    let (dir, db) = legacy(|tx| {
        tx.execute("DELETE FROM agent_states WHERE agent_id='agent-a'", [])?;
        raw_legacy_wait(tx, &wait)
    })?;
    let scopes = db.startup_input_recovery_scopes(&["agent-a".into()])?;
    assert!(matches!(
        scopes.as_slice(),
        [StartupInputRecoveryScope::Current(_)]
    ));
    let (count, states) = cleanup(&db, dir.path(), &scopes, None).await?;
    assert_eq!(count, 1);
    assert!(!states.contains_key("agent-a"));
    let connection = db.connection()?;
    assert_eq!(
        connection.query_row(
            "SELECT count(*) FROM work_domain_current WHERE agent_id='agent-a'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        0
    );
    let revision: (i64, i64) = connection.query_row(
        "SELECT identity_incarnation,work_publication_revision FROM wait_conditions
         WHERE agent_id='agent-a' AND wait_condition_id=?1",
        [&wait.id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    // State-less cleanup does not advance nonexistent published coverage.
    assert_eq!(revision, (1, 1));
    drop(connection);
    // First later preparation can build an exact domain; no fake State was
    // needed to preserve the original maintenance responsibility.
    db.transaction(|tx| {
        let mut selected=request();
        selected.capture.mandatory_roots.insert(WorkKey::new(WorkFamily::Wait,&wait.id));
        let current=prepare_work_domain_snapshot_tx(tx,&scope(),&selected)?.require_current()?;
        assert!(current.facts.state.is_none());
        let captured=current.resident.capture(&selected.capture)?;
        assert!(captured.records.iter().any(|r|matches!(&r.record,CanonicalWorkRecord::Wait(wait) if wait.status==WaitConditionStatus::Cancelled)));
        Ok(())
    })?;
    Ok(())
}
