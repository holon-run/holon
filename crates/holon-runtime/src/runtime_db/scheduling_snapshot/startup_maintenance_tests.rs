use super::super::tests::{at, identity, ledger, request, scope, timer, wake};
use super::*;
use crate::runtime_db::{
    evidence::{upsert_agent_identity_tx, upsert_agent_state_tx},
    input_evidence_snapshot::legacy_recovery::ExclusiveStartupInputRecovery,
    migrations::{apply_migration, ensure_migration_table, MIGRATIONS},
    transitions::{StartupInputRecoveryScope, TransitionFaultPoint},
    RuntimeDb, RuntimeDbLock,
};
use crate::types::{AgentState, AgentStatus, TimerStatus};
fn fixture(bound: bool) -> Result<(tempfile::TempDir, RuntimeDb)> {
    fixture_at_version(bound, 89)
}

fn fixture_at_version(bound: bool, version: i64) -> Result<(tempfile::TempDir, RuntimeDb)> {
    let home = tempfile::tempdir()?;
    let path = home.path().join("runtime.sqlite");
    let mut connection = Connection::open(&path)?;
    ensure_migration_table(&connection)?;
    for migration in MIGRATIONS.iter().filter(|m| m.version <= version) {
        apply_migration(&mut connection, migration)?;
    }
    let tx = connection.transaction()?;
    if bound {
        upsert_agent_identity_tx(&tx, &identity())?;
    }
    repositories::upsert_timer_tx(&tx, &timer("startup-original", TimerStatus::Active))?;
    wake(&tx, "startup-original", "startup-wake", 2)?;
    let mut state = AgentState::new(&scope().agent_id);
    state.status = AgentStatus::Stopped;
    state.pending = 1;
    upsert_agent_state_tx(&tx, &state)?;
    tx.commit()?;
    drop(connection);
    let db = RuntimeDb::open_and_migrate(&path, home.path().join("runtime.lock"))?;
    Ok((home, db))
}
fn work_request() -> crate::runtime_db::work_snapshot::WorkDomainLoadRequest {
    crate::runtime_db::work_snapshot::WorkDomainLoadRequest {
        capture: crate::runtime::resident_work::WorkCaptureRequest {
            nonopen_limit: 0,
            ..crate::runtime::resident_work::WorkCaptureRequest::current()
        },
        record_limit: request().record_limit,
        byte_limit: request().byte_limit,
    }
}
fn fingerprint(db: &RuntimeDb) -> Result<Vec<Vec<String>>> {
    let c = db.connection()?;
    ["SELECT payload_json FROM timers ORDER BY timer_id","SELECT json_array(timer_id,message_id,fire_count,status,created_at,updated_at,incorporated_at,cancelled_at) FROM timer_wakes ORDER BY timer_id,message_id","SELECT payload_json FROM queue_entries ORDER BY message_id","SELECT payload_json FROM agent_states ORDER BY agent_id","SELECT coverage_json FROM scheduling_domain_current ORDER BY agent_id,identity_incarnation"].into_iter().map(|sql|{
        let mut q=c.prepare(sql)?;let rows=q.query_map([],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;Ok(rows)
    }).collect()
}
fn recheck_wait(agent: &str, id: &str) -> Result<crate::types::WaitConditionRecord> {
    Ok(serde_json::from_value(serde_json::json!({
            "id":id, "agent_id":agent, "status":"active", "kind":"external",
            "waiting_for":"recheck", "wake_sources":[], "continuation":{"recheck_at":at()},
            "created_at":at(), "updated_at":at()
    }))?)
}
#[test]
fn current_stopped_cancellation_has_actual_sparse_revision_and_whole_transaction_rollback(
) -> Result<()> {
    use crate::types::WaitConditionStatus;
    let (_home, db) = fixture(true)?;
    let budget = ledger()?;
    db.transaction(|tx| {
        let mut wait = recheck_wait(&scope().agent_id, "standalone")?;
        repositories::upsert_wait_condition_tx(tx, &wait)?;
        wait.id = "bound".into();
        wait.work_item_id = Some("work".into());
        repositories::upsert_wait_condition_tx(tx, &wait)?;
        prepare_scheduling_domain_snapshot_tx(tx, &scope(), &request(), &budget)?
            .require_current()?;
        Ok(())
    })?;
    let lease = RuntimeDbLock::lock(db.lock_path())?;
    let mutex = tokio::sync::Mutex::new(());
    let guard = mutex.blocking_lock();
    let cap = ExclusiveStartupInputRecovery::for_pre_activation_host(
        &db,
        &lease,
        db.lock_path(),
        &guard,
    )?;
    let authorities = [StartupInputRecoveryScope::Current(scope())];
    let before = fingerprint(&db)?;
    assert!(db
        .agent_states()
        .reconcile_stale_waits_at_startup_with_scheduling(
            &authorities,
            &cap,
            &work_request(),
            &request(),
            &[scope()],
            &budget,
            Some(TransitionFaultPoint::BeforeCommit)
        )
        .is_err());
    assert_eq!(fingerprint(&db)?, before);
    let statuses = || -> Result<_> {
        Ok(db
            .wait_conditions()
            .latest_for_agent(&scope().agent_id)?
            .into_iter()
            .map(|w| (w.id, w.status))
            .collect::<BTreeMap<_, _>>())
    };
    assert_eq!(statuses()?["bound"], WaitConditionStatus::Active);
    let (cancelled, states, ack) = db
        .agent_states()
        .reconcile_stale_waits_at_startup_with_scheduling(
            &authorities,
            &cap,
            &work_request(),
            &request(),
            &[scope()],
            &budget,
            None,
        )?;
    assert_eq!(cancelled, 1);
    let statuses = statuses()?;
    assert_eq!(statuses["standalone"], WaitConditionStatus::Active);
    assert_eq!(statuses["bound"], WaitConditionStatus::Cancelled);
    assert_eq!(states[&scope().agent_id].pending, 0);
    assert_eq!(ack._invalidations.len(), 1);
    db.transaction(|tx| {
        let coverage = loader::current(tx, &scope())?.unwrap();
        assert!(
            !coverage.active_timers_complete
                && !coverage.pending_wakes_complete
                && !coverage.active_triggers_complete
        );
        Ok(())
    })?;
    drop(ack);
    Ok(())
}
#[test]
fn startup_material_rejects_large_corrupt_state_before_decode_and_wrong_scope_before_state(
) -> Result<()> {
    let (_home, db) = fixture(true)?;
    let budget = ledger()?;
    let lease = RuntimeDbLock::lock(db.lock_path())?;
    let mutex = tokio::sync::Mutex::new(());
    let guard = mutex.blocking_lock();
    let cap = ExclusiveStartupInputRecovery::for_pre_activation_host(
        &db,
        &lease,
        db.lock_path(),
        &guard,
    )?;
    db.connection()?.execute(
        "UPDATE agent_states SET payload_json=?1 WHERE agent_id=?2",
        params!["{".repeat(65 * 1024), scope().agent_id],
    )?;
    let mut small = request();
    small.byte_limit = 4096;
    let authorities = [StartupInputRecoveryScope::Current(scope())];
    let error = db
        .agent_states()
        .reconcile_stale_waits_at_startup_with_scheduling(
            &authorities,
            &cap,
            &work_request(),
            &small,
            &[scope()],
            &budget,
            None,
        )
        .err()
        .context("expected budget refusal")?;
    assert!(!matches!(
        error.downcast_ref::<SchedulingSnapshotError>(),
        Some(SchedulingSnapshotError::ResourceExhausted(_))
    ));
    let mut successor = identity();
    successor.incarnation += 1;
    db.connection()?.execute(
        "UPDATE agent_identities SET payload_json=?1 WHERE agent_id=?2",
        params![serde_json::to_string(&successor)?, scope().agent_id],
    )?;
    let error = db
        .agent_states()
        .reconcile_stale_waits_at_startup_with_scheduling(
            &authorities,
            &cap,
            &work_request(),
            &request(),
            &[scope()],
            &budget,
            None,
        )
        .err()
        .context("expected stale reservation refusal")?;
    assert!(matches!(
        error.downcast_ref::<SchedulingSnapshotError>(),
        Some(SchedulingSnapshotError::RetiredScope)
    ));
    Ok(())
}
#[test]
fn startup_wrong_database_cap_rejects_before_body_decode() -> Result<()> {
    let (_home, db) = fixture(true)?;
    let (_other, other) = fixture(true)?;
    let budget = ledger()?;
    let lease = RuntimeDbLock::lock(db.lock_path())?;
    let mutex = tokio::sync::Mutex::new(());
    let guard = mutex.blocking_lock();
    let cap = ExclusiveStartupInputRecovery::for_pre_activation_host(
        &db,
        &lease,
        db.lock_path(),
        &guard,
    )?;
    let authorities = [StartupInputRecoveryScope::Current(scope())];
    assert!(other
        .agent_states()
        .reconcile_stale_waits_at_startup_with_scheduling(
            &authorities,
            &cap,
            &work_request(),
            &request(),
            &[scope()],
            &budget,
            None
        )
        .is_err());
    Ok(())
}

fn seed_shared_wait_dependencies(
    tx: &Transaction<'_>,
) -> Result<(crate::types::WaitConditionRecord, crate::types::TaskRecord)> {
    use crate::types::{TaskKind, TaskRecord, TaskStatus};
    upsert_agent_state_tx(tx, &AgentState::new(&scope().agent_id))?;
    let trigger = super::super::tests::trigger();
    repositories::upsert_external_trigger_tx(tx, &trigger)?;
    let task = TaskRecord {
        id: "shared-task".into(),
        agent_id: scope().agent_id,
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: at(),
        updated_at: at(),
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: None,
        recovery: None,
    };
    repositories::upsert_task_tx(tx, &task)?;
    let wait = serde_json::from_value(serde_json::json!({
        "id":"shared", "agent_id":task.agent_id, "status":"active", "kind":"timer",
        "subject_ref":"startup-original", "waiting_for":"shared dependencies",
        "wake_sources":[{"kind":"task_result","task_id":task.id},
                        {"kind":"external_ingress","external_trigger_id":trigger.external_trigger_id}],
        "created_at":at(),"updated_at":at()
    }))?;
    Ok((wait, task))
}

#[test]
fn startup_wait_dependency_pools_deduplicate_and_skip_unreferenced_history() -> Result<()> {
    let (_home, db) = fixture(true)?;
    let budget = ledger()?;
    db.transaction(|tx|{
        let (mut wait, _) = seed_shared_wait_dependencies(tx)?;
        for id in ["first", "second"] {
            wait.id = id.into();
            wait.work_item_id = Some(format!("work-{id}"));
            repositories::upsert_wait_condition_tx(tx,&wait)?;
        }
        for n in 0..1000 {
            // Irrelevant corrupt restore: no live Wait refers to any of these IDs.
            let id = format!("unrelated-{n}");
            let args = params![id,scope().agent_id,repositories::timestamp(at())];
            tx.execute("INSERT INTO tasks(task_id,owner_agent_id,kind,status,revision,created_at,updated_at,payload_json) VALUES(?1,?2,'command_task','completed',1,?3,?3,'{')",args)?;
            tx.execute("INSERT INTO timers(timer_id,agent_id,status,created_at,updated_at,duration_ms,payload_json) VALUES(?1,?2,'completed',?3,?3,1000,'{')",args)?;
            tx.execute("INSERT INTO external_triggers(external_trigger_id,target_agent_id,status,token_hash,created_at,payload_json) VALUES(?1,?2,'revoked',?1,?3,'{')",args)?;
        }
        for stats in ["ANALYZE sqlite_schema; DELETE FROM sqlite_stat1; ANALYZE sqlite_schema", "ANALYZE"] {
            tx.execute_batch(stats)?;
            for pool in [WAIT_TASK_POOL, WAIT_TRIGGER_POOL, WAIT_TIMER_POOL] {
                let mut statement = tx.prepare(pool)?;
                let bodies = statement.query_map([], |row| row.get::<_,String>(0))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                assert_eq!(bodies.len(),1);
                assert_ne!(bodies[0],"{");
                // Allow planner variation but not a pass through 1,000 history rows.
                let steps = statement.get_status(rusqlite::StatementStatus::VmStep);
                assert!(steps < 1000, "{pool}: {steps} steps");
            }
        }
        Ok(())
    })?;
    let lease = RuntimeDbLock::lock(db.lock_path())?;
    let mutex = tokio::sync::Mutex::new(());
    let guard = mutex.blocking_lock();
    let cap = ExclusiveStartupInputRecovery::for_pre_activation_host(
        &db,
        &lease,
        db.lock_path(),
        &guard,
    )?;
    let authorities = [StartupInputRecoveryScope::Current(scope())];
    let (cancelled, _, ack) = db
        .agent_states()
        .reconcile_stale_waits_at_startup_with_scheduling(
            &authorities,
            &cap,
            &work_request(),
            &request(),
            &[scope()],
            &budget,
            None,
        )?;
    assert_eq!(cancelled, 0);
    assert_eq!(
        db.connection()?.query_row(
            "SELECT COUNT(*) FROM tasks WHERE payload_json='{'",
            [],
            |r| r.get::<_, u64>(0)
        )?,
        1000
    );
    assert_eq!(
        db.connection()?
            .query_row("SELECT COUNT(*) FROM task_domain_current", [], |r| r
                .get::<_, u64>(0))?,
        0
    );
    drop(ack);
    Ok(())
}

#[test]
fn startup_wait_cleanup_checks_every_source_and_its_owner() -> Result<()> {
    use crate::types::{TaskStatus, WaitConditionKind, WaitConditionStatus, WakeSource};
    let (_home, db) = fixture(true)?;
    let expected = db.transaction(|tx| {
        let (base, mut task) = seed_shared_wait_dependencies(tx)?;
        task.id = "done".into();
        task.status = TaskStatus::Completed;
        repositories::upsert_task_tx(tx, &task)?;
        let mut revoked = super::super::tests::trigger();
        revoked.external_trigger_id = "revoked".into();
        revoked.token_hash = "revoked-hash".into();
        revoked.status = crate::types::ExternalTriggerStatus::Revoked;
        revoked.revoked_at = Some(at());
        repositories::upsert_external_trigger_tx(tx, &revoked)?;
        repositories::upsert_timer_tx(tx, &timer("ended", TimerStatus::Completed))?;
        let mut expected = BTreeMap::new();
        let mut add =
            |id: &str, mut wait: crate::types::WaitConditionRecord, status| -> Result<()> {
                wait.id = id.into();
                wait.work_item_id = Some(format!("work-{id}"));
                repositories::upsert_wait_condition_tx(tx, &wait)?;
                expected.insert((wait.agent_id, wait.id), (wait.work_item_id, status));
                Ok(())
            };
        use WaitConditionStatus::{Active, Cancelled, Triggered};
        add("live", base.clone(), Active)?;
        let mut triggered = base.clone();
        triggered.mark_triggered("message", at());
        add("triggered", triggered, Triggered)?;
        for id in ["missing", "done"] {
            let mut wait = base.clone();
            wait.wake_sources
                .push(WakeSource::TaskResult { task_id: id.into() });
            add(&format!("task-{id}"), wait, Cancelled)?;
        }
        for id in [None, Some("missing"), Some("revoked")] {
            let mut wait = base.clone();
            wait.wake_sources.push(WakeSource::ExternalIngress {
                external_trigger_id: id.map(String::from),
            });
            add(
                &format!("external-{}", id.unwrap_or("none")),
                wait,
                Cancelled,
            )?;
        }
        for id in [None, Some("missing"), Some("ended")] {
            let mut wait = base.clone();
            wait.subject_ref = id.map(String::from);
            add(&format!("timer-{}", id.unwrap_or("none")), wait, Cancelled)?;
        }
        // Same IDs resolve for the original owner, but not a State-less peer.
        let mut peer = identity();
        peer.agent_id = "peer".into();
        upsert_agent_identity_tx(tx, &peer)?;
        for (i, kind) in [
            WaitConditionKind::Task,
            WaitConditionKind::External,
            WaitConditionKind::Timer,
        ]
        .into_iter()
        .enumerate()
        {
            let mut wait = base.clone();
            wait.agent_id = "peer".into();
            wait.kind = kind;
            wait.wake_sources = base.wake_sources.get(i).cloned().into_iter().collect();
            add(&format!("peer-{i}"), wait, Cancelled)?;
        }
        Ok(expected)
    })?;
    let before = fingerprint(&db)?;
    let lease = RuntimeDbLock::lock(db.lock_path())?;
    let mutex = tokio::sync::Mutex::new(());
    let guard = mutex.blocking_lock();
    let cap = ExclusiveStartupInputRecovery::for_pre_activation_host(
        &db,
        &lease,
        db.lock_path(),
        &guard,
    )?;
    let budget = ledger()?;
    let accounts = [
        scope(),
        InputEvidenceScope {
            agent_id: "peer".into(),
            identity_incarnation: 1,
        },
    ];
    let authorities = accounts.clone().map(StartupInputRecoveryScope::Current);
    for count in [expected.len() - 2, 0] {
        let (cancelled, states, _ack) = db
            .agent_states()
            .reconcile_stale_waits_at_startup_with_scheduling(
                &authorities,
                &cap,
                &work_request(),
                &request(),
                &accounts,
                &budget,
                None,
            )?;
        assert_eq!(cancelled, count);
        assert_eq!(states.len(), 1);
        // The original timer wake remains queued for the live owner.
        assert_eq!(states[&scope().agent_id].pending, 1);
        let mut actual = BTreeMap::new();
        for agent in [scope().agent_id.as_str(), "peer"] {
            for wait in db.wait_conditions().latest_for_agent(agent)? {
                actual.insert((wait.agent_id, wait.id), (wait.work_item_id, wait.status));
            }
        }
        assert_eq!(actual, expected);
        assert_eq!(fingerprint(&db)?, before);
    }
    // Neither uncovered States nor live Waits may silently disappear from
    // global scope checks just because they have no dependencies.
    for orphan_state in [true, false] {
        db.transaction(|tx| {
            if orphan_state {
                upsert_agent_state_tx(tx, &AgentState::new("orphan"))?;
            } else {
                tx.execute("DELETE FROM agent_states WHERE agent_id='orphan'", [])?;
                repositories::upsert_wait_condition_tx(
                    tx,
                    &recheck_wait("orphan", "orphan-wait")?,
                )?;
            }
            Ok(())
        })?;
        let result = db
            .agent_states()
            .reconcile_stale_waits_at_startup_with_scheduling(
                &authorities,
                &cap,
                &work_request(),
                &request(),
                &accounts,
                &budget,
                None,
            );
        let err = result.err().expect("unreserved scope must fail");
        assert!(
            format!("{err:#}").contains("unreserved State/Wait scope"),
            "{err:#}"
        );
    }
    Ok(())
}

#[test]
fn startup_large_state_collections_consume_record_allowance_before_bad_typed_field() -> Result<()> {
    let (_home, db) = fixture(true)?;
    let budget = ledger()?;
    db.transaction(|tx| {
        let mut state=AgentState::new(&scope().agent_id);state.status=AgentStatus::Stopped;state.pending=1;
        state.working_memory.current_working_memory.pending_followups=(0..4096).map(|n|format!("f{n}")).collect();
        upsert_agent_state_tx(tx,&state)?;
        // Corrupt restore retains valid JSON/node count but cannot deserialize.
        tx.execute("UPDATE agent_states SET payload_json=json_set(payload_json,'$.pending','bad typed count') WHERE agent_id=?1",[&scope().agent_id])?;
        Ok(())
    })?;
    let lease = RuntimeDbLock::lock(db.lock_path())?;
    let mutex = tokio::sync::Mutex::new(());
    let guard = mutex.blocking_lock();
    let cap = ExclusiveStartupInputRecovery::for_pre_activation_host(
        &db,
        &lease,
        db.lock_path(),
        &guard,
    )?;
    let before = fingerprint(&db)?;
    let mut small = request();
    small.record_limit = 1024;
    let error = db
        .agent_states()
        .reconcile_stale_waits_at_startup_with_scheduling(
            &[StartupInputRecoveryScope::Current(scope())],
            &cap,
            &work_request(),
            &small,
            &[scope()],
            &budget,
            None,
        )
        .err()
        .context("large State collections decoded before record admission")?;
    assert!(
        !matches!(
            error.downcast_ref::<SchedulingSnapshotError>(),
            Some(SchedulingSnapshotError::ResourceExhausted(_))
        ),
        "{error:#}"
    );
    assert_eq!(fingerprint(&db)?, before);
    Ok(())
}

#[test]
fn startup_finite_task_detail_nodes_are_admitted_before_original_task_decoder() -> Result<()> {
    use crate::types::{
        TaskKind, TaskRecord, TaskStatus, WaitConditionKind, WaitConditionRecord,
        WaitConditionStatus, WakeSource,
    };
    let (_home, db) = fixture(true)?;
    let budget = ledger()?;
    db.transaction(|tx| {
        let task = TaskRecord {
            id: "finite-startup-task".into(),
            agent_id: scope().agent_id,
            kind: TaskKind::CommandTask,
            status: TaskStatus::Running,
            created_at: at(),
            updated_at: at(),
            parent_message_id: None,
            work_item_id: None,
            summary: None,
            detail: Some(serde_json::json!({"finite_collection":(0..4096).collect::<Vec<_>>()})),
            recovery: None,
        };
        repositories::upsert_task_tx(tx, &task)?;
        let wait = WaitConditionRecord {
            id: "finite-startup-task-wait".into(),
            agent_id: scope().agent_id,
            work_item_id: None,
            status: WaitConditionStatus::Active,
            kind: WaitConditionKind::Task,
            source: None,
            subject_ref: Some(task.id.clone()),
            waiting_for: "original task".into(),
            wake_sources: vec![WakeSource::TaskResult {
                task_id: task.id.clone(),
            }],
            continuation: None,
            created_at: at(),
            updated_at: at(),
            expires_at: None,
            resolved_at: None,
            cancelled_at: None,
            turn_id: None,
            trigger_message_id: None,
            triggered_at: None,
        };
        repositories::upsert_wait_condition_tx(tx, &wait)?;
        // The real Task writer slims unknown detail keys. Install the actual
        // decoder input afterwards so this fixture still exercises native nodes.
        tx.execute(
            "UPDATE tasks SET payload_json=json_set(payload_json,'$.detail.finite_collection',json(?2),'$.summary',42) WHERE task_id=?1",
            params![task.id, serde_json::to_string(&task.detail.as_ref().unwrap()["finite_collection"])?],
        )?;
        let native_nodes: usize = tx.query_row(
            "SELECT COUNT(*) FROM tasks t,json_tree(t.payload_json) WHERE t.task_id=?1",
            [&task.id], |row| row.get(0),
        )?;
        assert!(native_nodes > 4096);
        Ok(())
    })?;
    let lease = RuntimeDbLock::lock(db.lock_path())?;
    let mutex = tokio::sync::Mutex::new(());
    let guard = mutex.blocking_lock();
    let cap = ExclusiveStartupInputRecovery::for_pre_activation_host(
        &db,
        &lease,
        db.lock_path(),
        &guard,
    )?;
    let before = fingerprint(&db)?;
    let mut small = request();
    small.record_limit = 2048;
    let task_before: String = db.connection()?.query_row(
        "SELECT payload_json FROM tasks WHERE task_id='finite-startup-task'",
        [],
        |r| r.get(0),
    )?;
    let error = db
        .agent_states()
        .reconcile_stale_waits_at_startup_with_scheduling(
            &[StartupInputRecoveryScope::Current(scope())],
            &cap,
            &work_request(),
            &small,
            &[scope()],
            &budget,
            None,
        )
        .err()
        .context("finite Task detail decoded before record admission")?;
    assert!(
        !matches!(
            error.downcast_ref::<SchedulingSnapshotError>(),
            Some(SchedulingSnapshotError::ResourceExhausted(_))
        ),
        "{error:#}"
    );
    assert_eq!(fingerprint(&db)?, before);
    assert_eq!(
        db.connection()?.query_row(
            "SELECT payload_json FROM tasks WHERE task_id='finite-startup-task'",
            [],
            |r| r.get::<_, String>(0)
        )?,
        task_before
    );
    Ok(())
}
