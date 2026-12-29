use super::*;
use crate::{runtime::tests::support::LifecycleHarness, types::AuditEvent};

#[tokio::test]
async fn explicit_run_once_current_preparation_keeps_pure_reads_and_live_selection() -> Result<()> {
    let harness = LifecycleHarness::new();
    let runtime = harness.runtime();
    runtime.await_initial_resources().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await?;
    runtime
        .append_original_audit_event(AuditEvent::legacy("before-run-once", serde_json::json!({})))
        .await?;
    let (_, session) = runtime.begin_task_birth_session().await?;
    runtime
        .append_original_audit_event(AuditEvent::legacy("during-run-once", serde_json::json!({})))
        .await?;
    let root = runtime.inner.mutation_owner.capture()?.unwrap();
    let mut reservation = runtime.inner.mutation_owner.reserve().await?;
    reservation.begin("run-once-unprepared-current".into())?;
    reservation.committed_prepared_with_scheduling_domains(
        root.state.clone(),
        root.episodes.clone(),
        root.scheduler_observer.clone(),
        root.work.clone(),
        root.tasks.clone(),
        root.scheduling.clone(),
    )?;
    let unprepared = reservation.publish(root.state.clone())?;
    drop(reservation);
    assert!(unprepared.current.is_none());
    for error in [
        runtime.capture_run_once(&session).unwrap_err(),
        runtime.capture_run_once_statuses(&session).unwrap_err(),
    ] {
        assert!(
            error
                .to_string()
                .contains("RunOnce Current query is unpublished"),
            "{error:#}"
        );
    }
    assert!(Arc::ptr_eq(
        &unprepared,
        &runtime.inner.mutation_owner.capture()?.unwrap()
    ));

    runtime.prepare_run_once_current_query(&session).await?;
    let read = runtime
        .capture_run_once_statuses_after_writer(&session)
        .await?;
    assert_eq!(
        read.events()
            .map(|event| event.kind.as_str())
            .collect::<Vec<_>>(),
        ["during-run-once"]
    );
    assert!(Arc::ptr_eq(&read.state, &unprepared.state));
    let ready = runtime.inner.mutation_owner.capture()?.unwrap();
    runtime.runtime_db().transaction(|tx| {
        tx.execute_batch(
            "ALTER TABLE messages RENAME TO run_once_messages_forbidden;
                 ALTER TABLE tasks RENAME TO run_once_tasks_forbidden;
                 ALTER TABLE agent_states RENAME TO run_once_states_forbidden;
                 ALTER TABLE agent_identities RENAME TO run_once_identities_forbidden;",
        )?;
        Ok(())
    })?;
    runtime.prepare_run_once_current_query(&session).await?;
    assert!(Arc::ptr_eq(
        &ready,
        &runtime.inner.mutation_owner.capture()?.unwrap()
    ));
    drop(read);

    let mut reservation = runtime.inner.mutation_owner.reserve().await?;
    reservation.begin("run-once-preparation-unknown".into())?;
    drop(reservation);
    assert!(runtime
        .prepare_run_once_current_query(&session)
        .await
        .is_err());
    assert!(runtime.inner.mutation_owner.capture().is_err());
    Ok(())
}
