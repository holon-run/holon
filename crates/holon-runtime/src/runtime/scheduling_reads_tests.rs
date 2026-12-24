use super::*;
use crate::runtime::{
    mutation_owner::MutationOwnerError,
    resident_scheduling::{SchedulingCaptureRequest, SchedulingFamily, SchedulingKey},
    tests::support::{context_config, tempdir, StubProvider},
};
use crate::runtime_db::transitions::TransitionFaultPoint;

fn runtime(home: &std::path::Path) -> Result<RuntimeHandle> {
    RuntimeHandle::new(
        "scheduling-reader",
        home.into(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        "scheduling-reader".into(),
        context_config(),
    )
}

#[tokio::test]
async fn context_plan_moves_its_capture_without_second_admission_or_retaining_domain() -> Result<()>
{
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    runtime.schedule_timer(3_600_000, None, None).await?;
    let owner = runtime.begin_mutation().await?;
    let root = owner.capture_published_root()?;
    let source = root.scheduling.as_ref().unwrap();
    let holders = Arc::strong_count(source);
    let plan = owner.capture_context_scheduling_plan()?;
    assert_eq!(Arc::strong_count(source), holders + 1);
    let records = plan.read.scheduling.records.as_ptr();
    let captured = plan.into_current_capture(&root.state, source)?;
    assert_eq!(captured.records.as_ptr(), records);
    assert_eq!(Arc::strong_count(source), holders);

    let plan = owner.capture_context_scheduling_plan()?;
    let previous_records = plan.read.scheduling.records.as_ptr();
    let mut coverage = source.coverage().clone();
    let previous_revision = coverage.revision;
    coverage.revision += 1;
    let changed = Arc::new(
        source.with_committed(
            &crate::runtime::resident_scheduling::CommittedSchedulingDelta {
                scope: source.scope().clone(),
                base_revision: previous_revision,
                revision: coverage.revision,
                coverage,
                records: Arc::new(
                    plan.read
                        .scheduling
                        .records
                        .iter()
                        .map(|record| (record.locator.key.clone(), record.clone()))
                        .collect(),
                ),
            },
        )?,
    );
    let refreshed = plan.into_current_capture(&root.state, &changed)?;
    assert_eq!(refreshed.revision, previous_revision + 1);
    assert_ne!(refreshed.records.as_ptr(), previous_records);

    let plan = owner.capture_context_scheduling_plan()?;
    let mut changed_state = root.state.as_ref().clone();
    changed_state.id.push_str("-foreign");
    assert!(plan
        .into_current_capture(&Arc::new(changed_state), source)
        .unwrap_err()
        .to_string()
        .contains("State changed"));
    Ok(())
}

#[tokio::test]
async fn scheduling_bootstrap_and_ack_publish_one_root_and_capture_never_queries_timer_tables(
) -> Result<()> {
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    let first = runtime.inner.mutation_owner.capture()?.unwrap();
    assert!(first.scheduling.is_some());
    let timer = runtime
        .schedule_timer(3_600_000, None, Some("same-root".into()))
        .await?;
    let owner = runtime.begin_mutation().await?;
    let root = owner.capture_published_root()?;
    let captured = owner.capture_scheduling_read(&SchedulingCaptureRequest::current())?;
    assert_eq!(captured.token, root.token);
    assert_eq!(captured.state, root.state);
    assert_eq!(captured.scheduling.timer(&timer.id)?, Some(&timer));
    assert_eq!(captured.scheduling.active_timer_count()?, 1);
    runtime.inner.runtime_db.transaction(|tx| {
        tx.execute_batch("ALTER TABLE timers RENAME TO timers_read_forbidden; ALTER TABLE timer_wakes RENAME TO timer_wakes_read_forbidden; ALTER TABLE external_triggers RENAME TO external_triggers_read_forbidden")?;
        Ok(())
    })?;
    let pure = owner.capture_scheduling_read(&SchedulingCaptureRequest::current())?;
    assert_eq!(pure.token, captured.token);
    assert_eq!(pure.scheduling.timer(&timer.id)?, Some(&timer));
    assert!(pure.scheduling.pending_wake(&timer.id)?.is_none());
    assert!(pure.scheduling.active_default_trigger()?.is_none());
    runtime.inner.runtime_db.transaction(|tx| {
        tx.execute_batch("ALTER TABLE external_triggers_read_forbidden RENAME TO external_triggers; ALTER TABLE timer_wakes_read_forbidden RENAME TO timer_wakes; ALTER TABLE timers_read_forbidden RENAME TO timers")?;
        Ok(())
    })?;
    drop(owner);
    runtime.cancel_timer(&timer.id).await?;
    Ok(())
}

#[tokio::test]
async fn scheduling_known_fault_reconciles_actual_cancelled_body_without_repeating_sql(
) -> Result<()> {
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    let timer = runtime.schedule_timer(3_600_000, None, None).await?;
    let old = runtime
        .capture_scheduling_read(&SchedulingCaptureRequest::current())
        .await?;
    runtime.inject_next_transition_fault(TransitionFaultPoint::BeforeCacheUpdate);
    let error = runtime.cancel_timer(&timer.id).await.unwrap_err();
    assert!(
        format!("{error:#}").contains("publication requires reconciliation"),
        "{error:#}"
    );
    assert!(matches!(
        runtime.inner.mutation_owner.capture(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
    let revision: u64 = runtime.inner.runtime_db.connection()?.query_row(
        "SELECT revision FROM scheduling_domain_current WHERE agent_id=?1",
        rusqlite::params![old.scheduling.scope.agent_id],
        |row| row.get(0),
    )?;
    let fresh = runtime
        .capture_scheduling_read(&SchedulingCaptureRequest::current())
        .await?;
    assert_eq!(fresh.scheduling.revision, revision);
    assert_eq!(fresh.scheduling.active_timer_count()?, 0);
    assert_eq!(
        fresh.scheduling.timer(&timer.id)?.unwrap().status,
        crate::types::TimerStatus::Cancelled
    );
    assert_eq!(
        old.scheduling.timer(&timer.id)?.unwrap().status,
        crate::types::TimerStatus::Active
    );
    let after: u64 = runtime.inner.runtime_db.connection()?.query_row(
        "SELECT revision FROM scheduling_domain_current WHERE agent_id=?1",
        rusqlite::params![fresh.scheduling.scope.agent_id],
        |row| row.get(0),
    )?;
    assert_eq!(revision, after);
    assert!(fresh.token.generation > old.token.generation);
    Ok(())
}

#[tokio::test]
async fn scheduling_missing_domain_requires_named_owner_preparation_and_unknown_key_stays_typed(
) -> Result<()> {
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    let root = runtime.inner.mutation_owner.capture()?.unwrap();
    let mut reservation = runtime.inner.mutation_owner.reserve().await?;
    reservation.begin(crate::ids::audit_event_id())?;
    reservation.committed_prepared_with_scheduling_domains(
        root.state.clone(),
        root.episodes.clone(),
        root.input_evidence.clone(),
        root.work.clone(),
        root.tasks.clone(),
        None,
    )?;
    reservation.publish(root.state.clone())?;
    drop(reservation);
    let mut owner = runtime.begin_mutation().await?;
    assert!(owner
        .capture_scheduling_read(&SchedulingCaptureRequest::current())
        .is_err());
    owner
        .prepare_owner_scheduling_request(&SchedulingCaptureRequest::current())
        .await?;
    let first = owner.capture_published_root()?;
    runtime.inner.runtime_db.transaction(|tx| {
        tx.execute_batch(
            "ALTER TABLE agent_identities RENAME TO preparation_identity_reads_forbidden",
        )?;
        Ok(())
    })?;
    owner
        .prepare_owner_scheduling_request(&SchedulingCaptureRequest::current())
        .await?;
    owner
        .prepare_owner_inputs(Default::default(), Default::default())
        .await?;
    assert_eq!(first.token, owner.capture_published_root()?.token);
    let selected = owner.capture_scheduling_read(&SchedulingCaptureRequest::current())?;
    assert!(selected
        .scheduling
        .lookup(&SchedulingKey::new(
            SchedulingFamily::Timer,
            "unrequested-late-key"
        ))
        .is_err());
    assert_eq!(selected.scheduling.active_timer_count()?, 0);
    Ok(())
}

#[tokio::test]
async fn preparation_miss_preserves_original_deletion_cleanup() -> Result<()> {
    use crate::runtime::mutation_owner::{IdentityMutationFacts, KnownCommit, MutationReservation};
    use crate::types::AgentRegistryStatus;

    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    let root = runtime.inner.mutation_owner.capture()?.unwrap();
    let mut identity = root.identity.as_ref().unwrap().as_ref().clone();
    identity.kind = crate::types::AgentKind::Named;
    runtime
        .inner
        .runtime_db
        .agent_identities()
        .upsert(&identity)?;
    let mut reservation = runtime.inner.mutation_owner.reserve().await?;
    reservation.begin(crate::ids::audit_event_id())?;
    let (deleting, _, _) = runtime.inner.runtime_db.agent_deletions().begin(
        &identity.agent_id,
        identity.revision,
        "preparation-test",
        false,
    )?;
    MutationReservation::committed_all(
        std::slice::from_mut(&mut reservation),
        vec![KnownCommit::Metadata(Arc::new(IdentityMutationFacts {
            identity: Some(Arc::new(deleting)),
            state: Some(root.state.clone()),
        }))],
    )?;
    let deleting = reservation.publish(root.state.clone())?;
    drop(reservation);
    assert!(deleting.scheduling.is_none());
    assert_eq!(
        deleting.identity.as_ref().unwrap().status,
        AgentRegistryStatus::Deleting
    );

    let mut owner = runtime.begin_mutation().await?;
    owner
        .prepare_owner_scheduling_request(&SchedulingCaptureRequest::current())
        .await?;
    let prepared = owner.capture_published_root()?;
    assert_ne!(prepared.token, deleting.token);
    assert_eq!(prepared.state, deleting.state);
    assert_eq!(prepared.identity, deleting.identity);
    assert!(prepared.scheduling.is_some());
    assert!(prepared.input_evidence.is_some());
    Ok(())
}

#[tokio::test]
async fn same_root_scheduler_and_work_planning_do_not_read_timer_or_trigger_bodies() -> Result<()> {
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    let timer = runtime.schedule_timer(3_600_000, None, None).await?;
    let mut owner = runtime.begin_mutation().await?;
    owner
        .prepare_scheduler_read(None, Default::default(), Default::default(), runtime.now())
        .await?;
    runtime.inner.runtime_db.transaction(|tx| {
        tx.execute_batch("ALTER TABLE timers RENAME TO planner_timers_forbidden; ALTER TABLE timer_wakes RENAME TO planner_wakes_forbidden; ALTER TABLE external_triggers RENAME TO planner_triggers_forbidden")?;
        Ok(())
    })?;
    let pure = owner.capture_scheduler_read(
        &crate::runtime::resident_work::WorkCaptureRequest::current(),
        runtime.now(),
    )?;
    assert_eq!(pure.state.id, "scheduling-reader");
    let scheduling = owner.capture_scheduling_read(&SchedulingCaptureRequest::current())?;
    assert_eq!(scheduling.scheduling.active_timer_count()?, 1);
    drop(owner);
    let work = runtime.capture_work_query_snapshot().await?;
    assert_eq!(work.state, scheduling.state);
    runtime.inner.runtime_db.transaction(|tx| {
        tx.execute_batch("ALTER TABLE planner_triggers_forbidden RENAME TO external_triggers; ALTER TABLE planner_wakes_forbidden RENAME TO timer_wakes; ALTER TABLE planner_timers_forbidden RENAME TO timers")?;
        Ok(())
    })?;
    runtime.cancel_timer(&timer.id).await?;
    Ok(())
}

// A related deletion scope publishes metadata, not a new Scheduling ACK.
async fn publish_active_metadata_ack(runtime: &RuntimeHandle) -> Result<()> {
    use crate::runtime::mutation_owner::{
        IdentityMutationFacts, KnownCommit, MutationOwner, MutationReservation,
    };
    let root = runtime.inner.mutation_owner.capture()?.unwrap();
    let identity = runtime
        .inner
        .runtime_db
        .agent_identities()
        .latest(&root.state.id)?
        .unwrap();
    let mut owners = MutationOwner::reserve_all(vec![runtime.inner.mutation_owner.clone()]).await?;
    MutationReservation::begin_all(&mut owners, crate::ids::audit_event_id())?;
    let known = KnownCommit::Metadata(Arc::new(IdentityMutationFacts {
        identity: Some(Arc::new(identity)),
        state: Some(root.state.clone()),
    }));
    MutationReservation::committed_all(&mut owners, vec![known.clone()])?;
    runtime.install_saved_mutation(&owners[0], &known).await?;
    MutationReservation::reconcile_all(&mut owners, vec![Some(known)])?;
    drop(owners);
    let after = runtime.inner.mutation_owner.capture()?.unwrap();
    assert_eq!(after.state, root.state);
    assert!(after.scheduling.is_none() && after.current.is_none());
    assert!(after.work.is_some() && after.tasks.is_some());
    let error = runtime
        .capture_scheduling_read(&SchedulingCaptureRequest::current())
        .await
        .err()
        .unwrap();
    assert!(matches!(
        error.downcast_ref::<crate::runtime::resident_scheduling::SchedulingReadError>(),
        Some(crate::runtime::resident_scheduling::SchedulingReadError::IncompleteLive)
    ));
    Ok(())
}

#[tokio::test]
async fn exec_command_prepares_missing_scheduling_and_keeps_history() -> Result<()> {
    use crate::{tool::tools::exec_command, types::ExecCommandResult};

    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    runtime.await_initial_resources().await;
    let timer = runtime.schedule_timer(3_600_000, None, None).await?;
    runtime.cancel_timer(&timer.id).await?;
    let capability = runtime
        .default_external_trigger(crate::types::CallbackDeliveryMode::WakeHint)
        .await?;
    publish_active_metadata_ack(&runtime).await?;

    let result = exec_command::execute(
        &runtime,
        "scheduling-reader",
        &crate::types::AuthorityClass::OperatorInstruction,
        &serde_json::json!({
            "cmd": r#"printf '%s\n' "${HOLON_EXTERNAL_TRIGGER_URL-unset}" >> command-launches"#,
            "workdir": home.path(),
            "login": false
        }),
        &Default::default(),
    )
    .await?;
    let result: ExecCommandResult = serde_json::from_value(result.envelope.result.unwrap())?;
    assert!(matches!(
        result.outcome,
        crate::types::ExecCommandOutcome::Completed {
            exit_status: Some(0),
            ..
        }
    ));
    assert_eq!(
        std::fs::read_to_string(home.path().join("command-launches"))?,
        format!("{}\n", capability.trigger_url)
    );
    let scheduling = runtime
        .capture_scheduling_read(&SchedulingCaptureRequest::current())
        .await?;
    assert_eq!(
        scheduling.scheduling.timer(&timer.id)?.unwrap().status,
        crate::types::TimerStatus::Cancelled
    );
    Ok(())
}

#[tokio::test]
async fn exec_command_batch_prepares_missing_scheduling_without_default_trigger() -> Result<()> {
    use crate::{tool::tools::exec_command_batch, types::ExecCommandBatchResult};

    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    runtime.await_initial_resources().await;
    publish_active_metadata_ack(&runtime).await?;

    let result = exec_command_batch::execute(
        &runtime,
        "scheduling-reader",
        &crate::types::AuthorityClass::OperatorInstruction,
        &serde_json::json!({
            "items": [
                {"cmd": "printf '%s\\n' first >> command-launches"},
                {"cmd": "printf '%s\\n' second >> command-launches"}
            ],
            "workdir": home.path(),
            "login": false
        }),
        &Default::default(),
    )
    .await?;
    let result: ExecCommandBatchResult = serde_json::from_value(result.envelope.result.unwrap())?;
    assert_eq!(result.completed_count, 2);
    assert_eq!(
        std::fs::read_to_string(home.path().join("command-launches"))?,
        "first\nsecond\n"
    );
    let denied = crate::diagnostics::io_probe::DenyResourceReaders::new();
    let (_, trigger) = runtime
        .acquire_command_trigger_read("scheduling-reader")
        .await?;
    assert!(trigger.url.is_none());
    assert_eq!(denied.attempts(), 0);
    Ok(())
}

#[tokio::test]
async fn exec_command_batch_preserves_prior_item_when_scheduling_preparation_fails() -> Result<()> {
    use crate::{tool::tools::exec_command_batch, types::ExecCommandBatchResult};
    use std::time::Duration;

    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    runtime.await_initial_resources().await;
    let timer = runtime.schedule_timer(3_600_000, None, None).await?;
    let input = serde_json::json!({
        "items": [
            {"cmd": "printf '%s\\n' first >> command-launches; while [ ! -f resume-batch ]; do sleep 0.05; done"},
            {"cmd": "printf '%s\\n' second >> command-launches"}
        ],
        "workdir": home.path(),
        "login": false,
        "yield_time_ms": 10_000
    });
    let context = Default::default();
    let execute = exec_command_batch::execute(
        &runtime,
        "scheduling-reader",
        &crate::types::AuthorityClass::OperatorInstruction,
        &input,
        &context,
    );
    let invalidate = async {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !home.path().join("command-launches").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await?;
        publish_active_metadata_ack(&runtime).await?;
        let mut raw = timer.clone();
        raw.id = "raw-unqualified-timer".into();
        raw.content.instruction = Some("unqualified raw timer".into());
        runtime.runtime_db().timers().upsert(&raw)?;
        std::fs::write(home.path().join("resume-batch"), [])?;
        Ok::<_, anyhow::Error>(())
    };
    let (result, invalidated) = tokio::join!(execute, invalidate);
    invalidated?;
    let result: ExecCommandBatchResult = serde_json::from_value(result?.envelope.result.unwrap())?;
    assert_eq!(result.completed_count, 1);
    assert_eq!(result.failed_count, 1);
    assert_eq!(
        result.items[1].error_kind.as_deref(),
        Some("command_scheduling_unavailable"),
        "{:?}",
        result.items[1].error_message
    );
    assert_eq!(
        std::fs::read_to_string(home.path().join("command-launches"))?,
        "first\n"
    );
    Ok(())
}

#[tokio::test]
async fn summary_prepares_invalidated_scheduling_after_active_metadata_ack() -> Result<()> {
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    runtime.await_initial_resources().await;
    let timer = runtime.schedule_timer(3_600_000, None, None).await?;
    publish_active_metadata_ack(&runtime).await?;
    let summary = runtime.agent_summary().await?;
    assert_eq!(summary.agent.id, "scheduling-reader");
    let published = runtime.inner.mutation_owner.capture()?.unwrap();
    assert!(published.scheduling.is_none());
    let observed = runtime.capture_observer_root(&runtime.inner.runtime_db)?;
    let scheduling = observed
        .scheduling
        .as_ref()
        .unwrap()
        .capture(&SchedulingCaptureRequest::current())?;
    assert_eq!(scheduling.timer(&timer.id)?, Some(&timer));
    assert_eq!(scheduling.active_timer_count()?, 1);
    Ok(())
}

#[tokio::test]
async fn work_tool_result_prepares_scheduling_after_active_metadata_ack_without_repeating_write(
) -> Result<()> {
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    runtime.await_initial_resources().await;
    let work = runtime
        .create_work_item("before metadata".into(), None, None, Vec::new())
        .await?;
    publish_active_metadata_ack(&runtime).await?;
    let result = crate::tool::tools::update_work_item::execute(
        &runtime,
        "scheduling-reader",
        &crate::types::AuthorityClass::OperatorInstruction,
        &serde_json::json!({"work_item_id":work.id,"objective":"one original update"}),
        &crate::tool::spec::ToolExecutionContext::default(),
    )
    .await;
    let stored = runtime.validate_owned_work_item("scheduling-reader", &work.id)?;
    assert_eq!(stored.objective, "one original update");
    assert_eq!(stored.revision, work.revision + 1);
    let result = result?;
    assert!(!result.is_error());

    Ok(())
}

#[tokio::test]
async fn compact_state_prepares_scheduling_after_active_metadata_ack() -> Result<()> {
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    runtime.await_initial_resources().await;
    publish_active_metadata_ack(&runtime).await?;
    let summary = runtime.lightweight_agent_state_projection().await?;
    assert_eq!(summary.agent.id, "scheduling-reader");
    assert!(runtime
        .inner
        .mutation_owner
        .capture()?
        .unwrap()
        .scheduling
        .is_none());
    Ok(())
}

#[tokio::test]
async fn summary_query_after_active_metadata_ack_rejects_unqualified_canonical_drift() -> Result<()>
{
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    runtime.await_initial_resources().await;
    let timer = runtime.schedule_timer(3_600_000, None, None).await?;
    publish_active_metadata_ack(&runtime).await?;
    let before = runtime.inner.mutation_owner.capture()?.unwrap();
    let mut changed = timer.clone();
    changed.content.instruction = Some("unowned canonical drift".into());
    runtime.inner.runtime_db.transaction(|tx| {
        tx.execute(
            "UPDATE timers SET payload_json=?2 WHERE timer_id=?1",
            rusqlite::params![timer.id, serde_json::to_string(&changed)?],
        )?;
        Ok(())
    })?;
    let error = runtime.agent_summary().await.err().unwrap();
    eprintln!("original Scheduling drift rejected: {error:#}");
    let after = runtime.inner.mutation_owner.capture()?.unwrap();
    assert_eq!(after.token, before.token);
    assert!(after.scheduling.is_none() && after.current.is_none());
    // Restore only the deliberately changed fixture bytes. The exact same
    // accepted query must now succeed, without adopting the corrupt body.
    runtime.inner.runtime_db.transaction(|tx| {
        tx.execute(
            "UPDATE timers SET payload_json=?2 WHERE timer_id=?1",
            rusqlite::params![timer.id, serde_json::to_string(&timer)?],
        )?;
        Ok(())
    })?;
    runtime.agent_summary().await?;
    let root = runtime.capture_observer_root(&runtime.inner.runtime_db)?;
    let selected = root
        .scheduling
        .as_ref()
        .unwrap()
        .capture(&SchedulingCaptureRequest::current())?;
    assert_eq!(selected.timer(&timer.id)?, Some(&timer));
    Ok(())
}

#[tokio::test]
async fn scoped_http_state_requires_published_scheduling_after_active_metadata_ack() -> Result<()> {
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    runtime.await_initial_resources().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await?;
    publish_active_metadata_ack(&runtime).await?;
    let root = runtime.inner.mutation_owner.capture()?.unwrap();
    let reader_before = runtime
        .runtime_db()
        .reader_pool_stats_for_tests()
        .checkout_attempts;
    let preparation_before = runtime
        .runtime_db()
        .preparation_pool_stats_for_tests()
        .checkout_attempts;
    let writer = runtime
        .runtime_db()
        .reader_pool_writer_weak_for_tests()
        .upgrade()
        .unwrap();
    let writes_before = writer.write_channel_admissions_for_tests()?;
    let db = runtime
        .inner
        .runtime_db
        .with_read_scope(crate::runtime_db::RuntimeDbReadScope::new(
            std::time::Instant::now() + std::time::Duration::from_secs(30),
        ));
    let handle = tokio::runtime::Handle::current();
    let reader = runtime.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        // Exactly the loaded production /state capture path;
        // do not warm through agent_summary or an unscoped State read.
        let denied = crate::diagnostics::io_probe::DenyResourceReaders::new();
        let error = reader
            .acquire_operator_state_read_projection_scoped(10, 10, &db, &handle)
            .err()
            .unwrap();
        assert!(
            error.is::<crate::runtime_db::RuntimeDbRetryableError>(),
            "{error:#}"
        );
        assert_eq!(denied.attempts(), 0);
        Ok(())
    })
    .await??;
    assert_eq!(
        runtime
            .runtime_db()
            .reader_pool_stats_for_tests()
            .checkout_attempts,
        reader_before
    );
    assert_eq!(
        runtime
            .runtime_db()
            .preparation_pool_stats_for_tests()
            .checkout_attempts,
        preparation_before
    );
    assert_eq!(writer.write_channel_admissions_for_tests()?, writes_before);
    assert!(Arc::ptr_eq(
        &root,
        &runtime.inner.mutation_owner.capture()?.unwrap()
    ));
    Ok(())
}

#[tokio::test]
async fn scoped_child_summary_prepares_scheduling_after_active_metadata_ack() -> Result<()> {
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    runtime.await_initial_resources().await;
    publish_active_metadata_ack(&runtime).await?;
    let db = runtime
        .inner
        .runtime_db
        .with_read_scope(crate::runtime_db::RuntimeDbReadScope::new(
            std::time::Instant::now() + std::time::Duration::from_secs(30),
        ));
    let handle = tokio::runtime::Handle::current();
    let reader = runtime.clone();
    let id = tokio::task::spawn_blocking(move || -> Result<String> {
        Ok(reader
            .acquire_child_agent_summary_observation_scoped(&db, &handle)?
            .state
            .id
            .clone())
    })
    .await??;
    assert_eq!(id, "scheduling-reader");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observer_metadata_reconstruction_uses_readers_without_owner_or_writer_admission(
) -> Result<()> {
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    runtime.await_initial_resources().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await?;
    let timer = runtime.schedule_timer(3_600_000, None, None).await?;
    publish_active_metadata_ack(&runtime).await?;
    let before = runtime.inner.mutation_owner.capture()?.unwrap();
    let owner = runtime.inner.mutation_owner.reserve().await?;
    let _agent = runtime.inner.agent.lock().await;
    let (started, ready) = tokio::sync::oneshot::channel();
    let mut started = Some(started);
    let (release, resume) = std::sync::mpsc::channel();
    let db = runtime.inner.runtime_db.clone();
    let writer = tokio::task::spawn_blocking(move || {
        db.transaction(|_| {
            if let Some(started) = started.take() {
                let _ = started.send(());
            }
            resume.recv()?;
            Ok(())
        })
    });
    ready.await?;
    let observed = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        runtime.capture_observer_root_async(&runtime.inner.runtime_db),
    )
    .await??;
    assert!(Arc::ptr_eq(
        &before,
        &runtime.inner.mutation_owner.capture()?.unwrap()
    ));
    assert!(before.current.is_none() && before.scheduling.is_none());
    let scheduling = observed
        .scheduling
        .as_ref()
        .unwrap()
        .capture(&SchedulingCaptureRequest::current())?;
    assert_eq!(scheduling.timer(&timer.id)?, Some(&timer));
    let reader = runtime.clone();
    let db = runtime.runtime_db().clone();
    let handle = tokio::runtime::Handle::current();
    let state = tokio::task::spawn_blocking(move || -> Result<()> {
        let denied = crate::diagnostics::io_probe::DenyResourceReaders::new();
        let error = reader
            .acquire_operator_state_read_projection_scoped(10, 10, &db, &handle)
            .err()
            .unwrap();
        assert!(
            error.is::<crate::runtime_db::RuntimeDbRetryableError>(),
            "{error:#}"
        );
        assert_eq!(denied.attempts(), 0);
        Ok(())
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), state).await???;
    assert!(Arc::ptr_eq(
        &before,
        &runtime.inner.mutation_owner.capture()?.unwrap()
    ));
    let child = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        runtime.child_agent_summary_observation(),
    )
    .await??;
    assert_eq!(child.state.id, "scheduling-reader");
    release.send(())?;
    writer.await??;
    drop(owner);
    Ok(())
}

#[tokio::test]
async fn observer_pending_publication_fails_without_waiting_or_reconciling() -> Result<()> {
    use crate::runtime::mutation_owner::{MutationOwner, MutationReservation};
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    runtime.await_initial_resources().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await?;
    let mut owners = MutationOwner::reserve_all(vec![runtime.inner.mutation_owner.clone()]).await?;
    MutationReservation::begin_all(&mut owners, "pending-observer-operation".into())?;
    let denied = crate::diagnostics::io_probe::DenyResourceReaders::new();
    let error = runtime
        .capture_observer_root(runtime.runtime_db())
        .unwrap_err();
    assert!(error
        .downcast_ref::<crate::runtime_db::RuntimeDbRetryableError>()
        .is_some());
    assert_eq!(denied.attempts(), 0);
    assert!(runtime.inner.mutation_owner.capture().is_err());
    MutationReservation::definitely_not_committed_all(&mut owners)?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn observer_publication_window_converges_for_bounded_async_reads() -> Result<()> {
    use crate::runtime::mutation_owner::{MutationOwner, MutationReservation};
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    runtime.await_initial_resources().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await?;
    let mut owners = MutationOwner::reserve_all(vec![runtime.inner.mutation_owner.clone()]).await?;
    MutationReservation::begin_all(&mut owners, "bounded-observer-convergence".into())?;
    let denied = crate::diagnostics::io_probe::DenyResourceReaders::new();
    let reader = runtime.clone();
    let db = runtime.inner.runtime_db.clone();
    let observed = tokio::task::spawn(async move { reader.observer_ready_root_bounded(&db).await });
    let started = tokio::time::Instant::now();
    // Let the bounded read observe the open window once and arm its retry.
    tokio::task::yield_now().await;
    MutationReservation::definitely_not_committed_all(&mut owners)?;
    let root = observed.await??;
    assert_eq!(root.state.id, "scheduling-reader");
    // Paused time only advances across the retry delay, so the read converged
    // through the window instead of never observing it.
    assert!(
        tokio::time::Instant::now().duration_since(started) >= std::time::Duration::from_millis(20)
    );
    assert_eq!(denied.attempts(), 0);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn bounded_observer_read_returns_original_busy_when_window_outlives_bound() -> Result<()> {
    use crate::runtime::mutation_owner::{MutationOwner, MutationReservation};
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    runtime.await_initial_resources().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await?;
    let mut owners = MutationOwner::reserve_all(vec![runtime.inner.mutation_owner.clone()]).await?;
    MutationReservation::begin_all(&mut owners, "bounded-observer-exhausted".into())?;
    let denied = crate::diagnostics::io_probe::DenyResourceReaders::new();
    let error = runtime
        .observer_ready_root_bounded(&runtime.inner.runtime_db)
        .await
        .unwrap_err();
    let busy = error
        .downcast_ref::<crate::runtime_db::RuntimeDbRetryableError>()
        .expect("window error keeps its retryable storage contract");
    assert_eq!(
        busy.operation(),
        RuntimeHandle::OBSERVER_PUBLICATION_OPERATION
    );
    assert_eq!(denied.attempts(), 0);
    MutationReservation::definitely_not_committed_all(&mut owners)?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_status_child_observation_crosses_transient_publication_window() -> Result<()> {
    use crate::runtime::mutation_owner::{MutationOwner, MutationReservation};
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    runtime.await_initial_resources().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await?;
    let mut owners = MutationOwner::reserve_all(vec![runtime.inner.mutation_owner.clone()]).await?;
    MutationReservation::begin_all(&mut owners, "task-status-observer-window".into())?;
    let reader = runtime.clone();
    let observed =
        tokio::task::spawn(async move { reader.child_agent_summary_observation().await });
    // Give the observation its first failed attempt so the bounded wait is
    // armed before the transient window closes.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    MutationReservation::definitely_not_committed_all(&mut owners)?;
    let child = tokio::time::timeout(std::time::Duration::from_secs(5), observed).await???;
    assert_eq!(child.state.id, "scheduling-reader");
    Ok(())
}

#[tokio::test]
async fn child_observer_scheduler_retries_after_publication_changes_during_read() -> Result<()> {
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    runtime.await_initial_resources().await;
    let stale = runtime.inner.mutation_owner.capture()?.unwrap();

    // Replace the observed cut after the caller captured its root. The first
    // scheduler read must reject that stale cut; the bounded retry rereads the
    // newly published cut instead of surfacing child-observer busy.
    runtime.schedule_timer(3_600_000, None, None).await?;
    let read = runtime.capture_child_observer_scheduler_from_root(
        &stale,
        runtime.now(),
        runtime.runtime_db(),
    )?;
    assert_eq!(read.state.id, "scheduling-reader");
    Ok(())
}

#[tokio::test]
async fn narrow_owner_preparation_retains_the_full_history_window() -> Result<()> {
    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    runtime.await_initial_resources().await;
    // Produce at least one published history row for the Timer family.
    let timer = runtime.schedule_timer(3_600_000, None, None).await?;
    runtime.cancel_timer(&timer.id).await?;
    // Drop Scheduling as a metadata ACK does, forcing the next preparation to
    // reload the history window from SQL.
    publish_active_metadata_ack(&runtime).await?;
    assert!(runtime
        .inner
        .mutation_owner
        .capture()?
        .unwrap()
        .scheduling
        .is_none());

    let narrow = SchedulingCaptureRequest {
        include_live: true,
        history_limit: 0,
        required_keys: Default::default(),
    };
    let mut mutation = runtime.begin_mutation().await?;
    mutation.prepare_owner_scheduling_request(&narrow).await?;
    let root = mutation.capture_published_root()?;
    let domain = root
        .scheduling
        .as_ref()
        .expect("owner preparation must publish Scheduling");
    // The caller's zero limit selects keys; it must not shrink the published
    // coverage that later `current()` readers validate against.
    domain.validate_capture_request(&SchedulingCaptureRequest::current())?;
    Ok(())
}

#[tokio::test]
async fn short_window_publication_stays_typed_and_retryable_at_read_boundaries() -> Result<()> {
    use crate::runtime::resident_scheduling::ResidentSchedulingDomain;
    use crate::runtime_error::{describe_runtime_error, RuntimeErrorDomain};
    use std::sync::Arc;

    let home = tempdir()?;
    let runtime = runtime(home.path())?;
    runtime.await_initial_resources().await;
    runtime
        .create_work_item("observer boundary work".into(), None, None, Vec::new())
        .await?;

    // Publish a domain whose history window is too small for a `current()`
    // capture, mimicking the retained narrow publication from the incident.
    let root = runtime.inner.mutation_owner.capture()?.unwrap();
    let source = root
        .scheduling
        .as_ref()
        .expect("initial Scheduling publication");
    let captured = source.capture(&SchedulingCaptureRequest::current())?;
    let mut coverage = captured.coverage.clone();
    for history in coverage.history.values_mut() {
        history.keys.clear();
        history.loaded_keys.clear();
        history.is_exhaustive = false;
    }
    let short = Arc::new(ResidentSchedulingDomain::bootstrap(
        captured.scope.clone(),
        coverage,
        captured.records.clone(),
        4096,
        16 * 1024 * 1024,
    )?);
    let mut reservation = runtime.inner.mutation_owner.reserve().await?;
    reservation.begin("short-scheduling-window".into())?;
    reservation.committed_prepared_with_scheduling_domains(
        root.state.clone(),
        root.episodes.clone(),
        root.input_evidence.clone(),
        root.work.clone(),
        root.tasks.clone(),
        Some(short),
    )?;
    reservation.publish(root.state.clone())?;
    drop(reservation);

    // The synchronous GetAgent observation cannot prepare its owner, so it must
    // report a retryable publication conflict instead of `domain: unknown`.
    if let Err(error) = runtime.lightweight_agent_state_projection().await {
        let descriptor = describe_runtime_error(&error);
        assert_ne!(descriptor.domain, RuntimeErrorDomain::Unknown, "{error:#}");
        assert!(descriptor.retryable, "{error:#}");
    }

    // The accepted Work query may repair the owner domain and succeed; if it
    // still misses, the error stays the same typed retryable conflict.
    if let Err(error) = runtime.capture_work_query_snapshot().await {
        let descriptor = describe_runtime_error(&error);
        assert_ne!(descriptor.domain, RuntimeErrorDomain::Unknown, "{error:#}");
        assert!(descriptor.retryable, "{error:#}");
    }
    Ok(())
}
