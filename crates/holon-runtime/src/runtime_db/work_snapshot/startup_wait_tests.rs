use super::*;
use crate::runtime_db::{
    input_evidence_snapshot::legacy_recovery::ExclusiveStartupInputRecovery,
    transitions::{StartupInputRecoveryScope, TransitionFaultPoint},
    RuntimeDbLock,
};

#[test]
fn startup_filtered_write_ids_keep_empty_shortcut_and_candidate_fence() -> Result<()> {
    use crate::{
        config::StateMemoryLimits, diagnostics::resource_io::ResourceReadMaterial,
        runtime::input_evidence_budget::InputEvidenceBudgetLedger,
    };
    let (_dir, db) = fresh()?;
    let late = active_wait("unqualified-filtered-wait")?;
    db.transaction(|tx| {
        repositories::upsert_wait_condition_with_writes_tx(tx, &late)?;
        let candidates = BTreeSet::from([late.id.clone()]);
        let proof =
            prepare_existing_work_wait_cleanup_tx(tx, &scope(), &candidates, &request(), false)?;
        let mut writes = repositories::WaitConditionWrites {
            primary_applied: true,
            wait_ids: candidates,
            turn_ids: BTreeSet::from(["unused-turn-路".to_owned()]),
        };
        let turn_ptr = writes.turn_ids.first().unwrap().as_ptr();
        let budget = InputEvidenceBudgetLedger::new(StateMemoryLimits::default())?;
        let header = ((scope().agent_id.len() as u64 + 256) * 8, 64);
        let phase = ResourceReadMaterial::with_test_limits(&budget, &scope(), header.0, header.1)?;
        {
            let _entry = phase.enter();
            // Even an invalid epilogue is not examined for an empty intersection.
            assert!(
                register_existing_work_wait_cleanup_tx(tx, &proof, &writes, None, &request(),)?
                    .is_none()
            );
            writes.wait_ids.insert("not-a-prepared-candidate".into());
            let error =
                register_existing_work_wait_cleanup_tx(tx, &proof, &writes, None, &request())
                    .unwrap_err();
            assert!(error.to_string().contains("unprepared actual Wait writes"));
            assert!(writes.primary_applied);
            assert_eq!(writes.turn_ids.first().unwrap().as_ptr(), turn_ptr);
        }
        assert_eq!(phase.finish()?, header);
        drop(phase);
        assert_eq!(budget.report()?.observed_bytes, 0);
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
            false,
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
    let (count, states) = cleanup(&db, dir.path(), &scopes, None).await?;
    assert_eq!(count, 1);
    assert_eq!(states[&wait.agent_id].pending, 1);
    assert_eq!(db.queue_entries().latest(&entry.message_id)?, Some(entry));
    assert_eq!(
        db.wait_conditions().latest_for_agent(&wait.agent_id)?[0].status,
        WaitConditionStatus::Cancelled
    );
    Ok(())
}

fn unbound() -> Result<(tempfile::TempDir, RuntimeDb, String)> {
    let dir = unbound_at_v89(true)?;
    let db = open_unbound(&dir)?;
    let seed = unbound_seed(&db.connection()?)?;
    Ok((dir, db, seed))
}
fn unbound_at_v89(imported: bool) -> Result<tempfile::TempDir> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("runtime.sqlite");
    let mut connection = Connection::open(&path)?;
    ensure_migration_table(&connection)?;
    for migration in MIGRATIONS.iter().filter(|m| m.version <= 89) {
        apply_migration(&mut connection, migration)?;
    }
    let mut wait = active_wait("fixed-unbound-wait")?;
    if !imported {
        wait.work_item_id = Some("unbound-fixed-work".into());
    }
    {
        let tx = connection.transaction()?;
        let mut state = AgentState::new("agent-a");
        state.status = crate::types::AgentStatus::Stopped;
        upsert_agent_state_tx(&tx, &state)?;
        if !imported {
            let mut work = work("unbound-fixed-work", WorkItemState::Open);
            work.blocked_by_wait_id = Some(wait.id.clone());
            raw_legacy_work(&tx, &work)?;
        }
        raw_legacy_wait(&tx, &wait)?;
        if imported {
            tx.execute("INSERT INTO storage_domains(domain,schema_version,import_status,canonical_source,updated_at) VALUES('context_episode_anchors',1,'complete','db',?1)",[time().to_rfc3339()])?;
        }
        tx.commit()?;
    }
    Ok(dir)
}
fn open_unbound(dir: &tempfile::TempDir) -> Result<RuntimeDb> {
    RuntimeDb::open_and_migrate(
        dir.path().join("runtime.sqlite"),
        dir.path().join("runtime.lock"),
    )
}
fn unbound_seed(connection: &Connection) -> Result<String> {
    Ok(connection.query_row(
        "SELECT seed_id FROM episode_continuity_seeds WHERE agent_id='agent-a'",
        [],
        |r| r.get(0),
    )?)
}
fn fixed_wait_members(db: &RuntimeDb, seed: &str) -> Result<Vec<(String, String)>> {
    let connection = db.connection()?;
    let mut statement = connection.prepare(
        "SELECT capture_phase,record_id FROM work_seed_members
         WHERE seed_id=?1 AND family='wait' ORDER BY capture_phase,record_id",
    )?;
    let rows = statement.query_map([seed], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn pending_wait_grants(db: &RuntimeDb, seed: &str) -> Result<Vec<String>> {
    let connection = db.connection()?;
    let mut statement = connection.prepare(
        "SELECT wait_condition_id FROM wait_conditions
         WHERE work_pending_seed_id=?1 AND identity_incarnation IS NULL ORDER BY wait_condition_id",
    )?;
    let rows = statement.query_map([seed], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}
#[tokio::test]
async fn startup_unbound_wait_cleanup_preserves_fixed_members_and_binds_actual_cancelled_version(
) -> Result<()> {
    let (dir, db, seed) = unbound()?;
    strip_retired_work_tables(&db)?;
    let before = fixed_wait_members(&db, &seed)?;
    assert!(!before.is_empty());
    assert_eq!(pending_wait_grants(&db, &seed)?, ["fixed-unbound-wait"]);
    let scopes = db.startup_input_recovery_scopes(&["agent-a".into()])?;
    assert!(matches!(
        scopes.as_slice(),
        [StartupInputRecoveryScope::Unbound(_)]
    ));
    assert_eq!(cleanup(&db, dir.path(), &scopes, None).await?.0, 1);
    assert_eq!(fixed_wait_members(&db, &seed)?, before);
    assert_eq!(pending_wait_grants(&db, &seed)?, ["fixed-unbound-wait"]);
    // A later raw row may retain the original cleanup behavior, but cannot
    // acquire membership through that maintenance operation.
    let late = active_wait("late-unreceived-wait")?;
    db.transaction(|tx| repositories::upsert_wait_condition_with_writes_tx(tx, &late).map(|_| ()))?;
    assert_eq!(cleanup(&db, dir.path(), &scopes, None).await?.0, 1);
    assert_eq!(pending_wait_grants(&db, &seed)?, ["fixed-unbound-wait"]);
    db.transaction(|tx| {
        assert!(crate::runtime_db::episode_snapshot::bind_unbound_episode_continuity_tx(tx,&identity(),time())?);
        upsert_agent_identity_tx(tx,&identity())?;
        let mut selected=request();
        selected.capture.mandatory_roots.insert(WorkKey::new(WorkFamily::Wait,"fixed-unbound-wait"));
        let current=prepare_work_domain_snapshot_tx(tx,&scope(),&selected)?.require_current()?;
        let captured=current.resident.capture(&selected.capture)?;
        assert!(captured.records.iter().any(|row|matches!(&row.record,CanonicalWorkRecord::Wait(wait) if wait.id=="fixed-unbound-wait" && wait.status==WaitConditionStatus::Cancelled)));
        let mut invalid=selected;
        invalid.capture.mandatory_roots.insert(WorkKey::new(WorkFamily::Wait,&late.id));
        let error=prepare_work_domain_snapshot_tx(tx,&scope(),&invalid).unwrap_err();
        assert!(matches!(error.downcast_ref::<WorkSnapshotError>(),Some(WorkSnapshotError::NeedsPreparation(_))));
        Ok(())
    })?;
    assert!(pending_wait_grants(&db, &seed)?.is_empty());
    Ok(())
}

#[test]
fn import_required_work_seed_binds_only_after_a_seal_and_records_empty_capture() -> Result<()> {
    let dir = unbound_at_v89(true)?;
    let mut connection = Connection::open(dir.path().join("runtime.sqlite"))?;
    for migration in MIGRATIONS.iter().filter(|m| (90..125).contains(&m.version)) {
        apply_migration(&mut connection, migration)?;
    }
    let seed = unbound_seed(&connection)?;
    // Reproduce a pending historical import. The live JSON importer is retired.
    connection.execute(
        "UPDATE episode_continuity_seeds SET import_required=1 WHERE seed_id=?1",
        [&seed],
    )?;
    let roots: String = connection.query_row(
        "SELECT roots_json FROM episode_continuity_seeds WHERE seed_id=?1",
        [&seed],
        |r| r.get(0),
    )?;
    let mut imported: serde_json::Value = serde_json::from_str(&roots)?;
    let policy = imported["work_domain_checkpoint"]["policy_version"].clone();
    imported["work_domain_checkpoint"] = serde_json::json!({
        "policy_version": policy,
        "result_table_observed": false,
        "nonopen": null,
        "record_digests": {},
        "unavailable_refs": [],
        "latest_results": {},
        "completion_sources": {},
        "turn_wait_keys": {},
        "task_wait_keys": {},
        "trigger_wait_keys": {},
    });
    let payload = serde_json::to_string(&imported)?;
    let digest = holon_storage::episode_continuity::bytes_digest(payload.as_bytes());
    drop(connection);
    let db = open_unbound(&dir)?;
    strip_retired_work_tables(&db)?;
    assert_eq!(pending_wait_grants(&db, &seed)?, ["fixed-unbound-wait"]);
    assert!(db
        .transaction(
            |tx| crate::runtime_db::episode_snapshot::bind_unbound_episode_continuity_tx(
                tx,
                &identity(),
                time()
            )
        )
        .is_err());
    let key = WorkKey::new(WorkFamily::Wait, "fixed-unbound-wait");
    let mut late = active_wait("late-unsealed-import-wait")?;
    // A replacement for the same owner cancels the fixed Wait and invalidates
    // its grant. Exercise an unrelated late registration instead.
    late.work_item_id = Some("late-unsealed-import-work".into());
    let late_key = WorkKey::new(WorkFamily::Wait, &late.id);
    db.transaction(|tx| {
        repositories::upsert_wait_condition_with_writes_tx(tx, &late)?;
        assert!(publication(tx, &scope(), &key)?.is_none());
        Ok(())
    })?;
    assert_eq!(pending_wait_grants(&db, &seed)?, ["fixed-unbound-wait"]);
    for rollback in [true, false] {
        let result = db.transaction(|tx| {
            tx.execute(
                "INSERT INTO episode_continuity_imports(seed_id,checkpoint_digest,roots_json,captured_at)
                 VALUES(?1,?2,?3,?4)",
                params![seed, digest, payload, time().to_rfc3339()],
            )?;
            assert!(crate::runtime_db::episode_snapshot::bind_unbound_episode_continuity_tx(
                tx, &identity(), time()
            )?);
            upsert_agent_identity_tx(tx, &identity())?;
            let qualification = tx.query_row(
                "SELECT w.identity_incarnation,w.work_pending_seed_id,b.identity_incarnation
                 FROM wait_conditions w JOIN agent_episode_continuity b ON b.agent_id=w.agent_id
                 WHERE w.wait_condition_id=?1",
                [&key.id],
                |r| Ok((r.get::<_,Option<i64>>(0)?,r.get::<_,Option<String>>(1)?,r.get::<_,u64>(2)?)),
            )?;
            assert!(publication(tx, &scope(), &key)?.is_some(), "{qualification:?}");
            assert!(publication(tx, &scope(), &late_key)?.is_none());
            assert_eq!(tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM work_seed_captures WHERE seed_id=?1 AND capture_phase='first_import'),
                        EXISTS(SELECT 1 FROM work_seed_members WHERE seed_id=?1 AND capture_phase='first_import')",
                [&seed], |r| Ok((r.get::<_, bool>(0)?, r.get::<_, bool>(1)?)),
            )?, (true, false));
            anyhow::ensure!(!rollback, "intentional binding rollback");
            Ok(())
        });
        if rollback {
            assert_eq!(
                result.unwrap_err().to_string(),
                "intentional binding rollback"
            );
            assert_eq!(pending_wait_grants(&db, &seed)?, ["fixed-unbound-wait"]);
        } else {
            result?;
            assert!(pending_wait_grants(&db, &seed)?.is_empty());
        }
    }
    Ok(())
}

#[test]
fn v125_only_carries_forward_a_proven_v124_startup_cancellation() -> Result<()> {
    for valid_anchor in [true, false] {
        let dir = unbound_at_v89(true)?;
        let mut connection = Connection::open(dir.path().join("runtime.sqlite"))?;
        for migration in MIGRATIONS.iter().filter(|m| (90..125).contains(&m.version)) {
            apply_migration(&mut connection, migration)?;
        }
        holon_storage::migrations::backfill_wait_condition_payload_columns(&connection)?;
        let seed = unbound_seed(&connection)?;
        let key = WorkKey::new(WorkFamily::Wait, "fixed-unbound-wait");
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

        let db = open_unbound(&dir)?;
        let members = fixed_wait_members(&db, &seed)?;
        assert!(members.iter().any(|(_, id)| id == &key.id));
        let grants = pending_wait_grants(&db, &seed)?;
        assert_eq!(grants.contains(&key.id), valid_anchor);
        strip_retired_work_tables(&db)?;
        db.transaction(|tx| {
            assert!(crate::runtime_db::episode_snapshot::bind_unbound_episode_continuity_tx(
                tx, &identity(), time()
            )?);
            upsert_agent_identity_tx(tx, &identity())?;
            assert_eq!(publication(tx, &scope(), &key)?.is_some(), valid_anchor);
            let mut selected = request();
            selected.capture.mandatory_roots.insert(key.clone());
            let loaded = prepare_work_domain_snapshot_tx(tx, &scope(), &selected);
            if valid_anchor {
                let captured = loaded?.require_current()?.resident.capture(&selected.capture)?;
                assert!(captured.records.iter().any(|row| matches!(&row.record,
                    CanonicalWorkRecord::Wait(w) if w.id == key.id && w.status == WaitConditionStatus::Cancelled
                )));
            } else {
                assert!(matches!(
                    loaded.unwrap_err().downcast_ref::<WorkSnapshotError>(),
                    Some(WorkSnapshotError::NeedsPreparation(_))
                ));
            }
            Ok(())
        })?;
        assert_eq!(fixed_wait_members(&db, &seed)?, members);
    }
    Ok(())
}
#[tokio::test]
async fn startup_unbound_wait_fault_and_changed_seed_roll_back_canonical_and_grants() -> Result<()>
{
    let (dir, db, seed) = unbound()?;
    let before = fixed_wait_members(&db, &seed)?;
    let grants = pending_wait_grants(&db, &seed)?;
    let scopes = db.startup_input_recovery_scopes(&["agent-a".into()])?;
    for fault in [
        TransitionFaultPoint::AfterCanonicalWrites,
        TransitionFaultPoint::BeforeCommit,
    ] {
        assert!(cleanup(&db, dir.path(), &scopes, Some(fault))
            .await
            .is_err());
        let wait = db
            .wait_conditions()
            .latest_for_agent("agent-a")?
            .into_iter()
            .find(|w| w.id == "fixed-unbound-wait")
            .unwrap();
        assert_eq!(wait.status, WaitConditionStatus::Active);
        assert_eq!(fixed_wait_members(&db, &seed)?, before);
        assert_eq!(pending_wait_grants(&db, &seed)?, grants);
    }
    let mut invalid = scopes.clone();
    let StartupInputRecoveryScope::Unbound(seed) = &mut invalid[0] else {
        unreachable!()
    };
    seed.boundary_id.push_str("-wrong");
    assert!(cleanup(&db, dir.path(), &invalid, None).await.is_err());
    assert_eq!(
        db.wait_conditions().latest_for_agent("agent-a")?[0].status,
        WaitConditionStatus::Active
    );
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
