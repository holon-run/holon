use super::*;
use crate::runtime::tests::support::host_backed_test_runtime;
use crate::runtime_db::RuntimeDbReadScope;

#[tokio::test(flavor = "current_thread")]
async fn scoped_unloaded_state_reads_shared_storage_without_starting_target() {
    let (_home, host, _runtime) = host_backed_test_runtime().await;
    let identity = AgentIdentityRecord::new(
        "scoped-unloaded-agent",
        AgentKind::Named,
        AgentVisibility::Public,
        crate::types::AgentOwnership::SelfOwned,
        crate::types::AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&identity).unwrap();
    let agent_id = identity.agent_id;
    let mut agent = AgentState::new(&agent_id);
    agent.status = AgentStatus::Asleep;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&agent)
        .unwrap();
    let mut work = crate::types::WorkItemRecord::new(
        &agent_id,
        "scoped cold State loan 汉🦀",
        crate::types::WorkItemState::Open,
    );
    work.plan_status = crate::types::WorkItemPlanStatus::Ready;
    assert!(host
        .runtime_db()
        .work_items()
        .insert_new_qualified_for_fixture(&work, identity.incarnation)
        .unwrap());
    let db = host.runtime_db().with_read_scope(RuntimeDbReadScope::new(
        std::time::Instant::now() + Duration::from_secs(30),
    ));
    let reader = host.clone();
    let read_id = agent_id.clone();
    let handle = Handle::current();
    let projection = tokio::task::spawn_blocking(move || {
        reader.operator_agent_state_projection_scoped(&read_id, 10, 10, &db, &handle)
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(projection.source, AgentStateProjectionSource::Storage);
    assert_eq!(projection.agent.agent.status, AgentStatus::Asleep);
    assert_eq!(projection.agent.work_queue.items.len(), 1);
    assert_eq!(projection.agent.work_queue.items[0].id, work.id);
    assert_eq!(
        serde_json::to_value(&projection.agent.work_queue.items[0].work_item).unwrap(),
        serde_json::to_value(&work).unwrap()
    );
    assert!(host.try_get_loaded_runtime(&agent_id).await.is_none());
    assert!(!host.agent_data_dir(&agent_id).exists());
    let ordinary = host
        .operator_agent_state_projection(&agent_id, 10, 10)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&projection.agent.agent).unwrap(),
        serde_json::to_value(&ordinary.agent.agent).unwrap()
    );
    assert_eq!(
        serde_json::to_value((
            &projection.agent.work_queue.items,
            &projection.agent.work_queue.queued_blocked,
            &projection.agent.work_queue.queued_runnable,
        ))
        .unwrap(),
        serde_json::to_value((
            &ordinary.agent.work_queue.items,
            &ordinary.agent.work_queue.queued_blocked,
            &ordinary.agent.work_queue.queued_runnable,
        ))
        .unwrap()
    );
    host.shutdown().await.unwrap();
}
#[tokio::test]
async fn cold_observer_rejects_a_completed_metadata_ack_without_a_root() -> Result<()> {
    use crate::runtime::mutation_owner::{IdentityMutationFacts, KnownCommit, MutationReservation};
    let (_home, host, _runtime) = host_backed_test_runtime().await;
    let identity = AgentIdentityRecord::new(
        "cold-observer-generation",
        AgentKind::Named,
        AgentVisibility::Public,
        crate::types::AgentOwnership::SelfOwned,
        crate::types::AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&identity)?;
    let observation =
        crate::host::cold_summary::ColdObserverCut::capture(&host, &identity, host.runtime_db())?;
    observation.check()?;
    let owner = host
        .inner
        .mutation_owners
        .current_owner(&identity.agent_id, identity.incarnation)?;
    assert!(owner.capture()?.is_none());
    let mut reservations = vec![owner.reserve().await?];
    MutationReservation::begin_all(&mut reservations, "cold-metadata-ack".into())?;
    MutationReservation::committed_all(
        &mut reservations,
        vec![KnownCommit::Metadata(Arc::new(IdentityMutationFacts {
            identity: Some(Arc::new(identity)),
            state: None,
        }))],
    )?;
    MutationReservation::publish_all_known(&mut reservations)?;
    assert!(owner.capture()?.is_none());
    let error = observation.check().unwrap_err();
    assert!(error
        .downcast_ref::<crate::runtime_db::RuntimeDbRetryableError>()
        .is_some());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_and_repeat_cold_summary_use_readers_while_execution_owner_and_writer_are_held(
) -> Result<()> {
    let (_home, host, _runtime) = host_backed_test_runtime().await;
    let identity = AgentIdentityRecord::new(
        "cold-observer-reader",
        AgentKind::Named,
        AgentVisibility::Public,
        crate::types::AgentOwnership::SelfOwned,
        crate::types::AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&identity)?;
    let state = AgentState::new(&identity.agent_id);
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&state)?;
    host.runtime_db().transaction(|tx| {
        tx.execute(
            "DELETE FROM scheduling_domain_current WHERE agent_id=?1",
            [&identity.agent_id],
        )?;
        Ok(())
    })?;
    let owner = host
        .inner
        .mutation_owners
        .current_owner(&identity.agent_id, identity.incarnation)?;
    let reservation = owner.reserve().await?;
    let (start, ready) = tokio::sync::oneshot::channel();
    let mut start = Some(start);
    let (release, resume) = std::sync::mpsc::channel();
    let db = host.runtime_db().clone();
    let writer = tokio::task::spawn_blocking(move || {
        db.transaction(|_| {
            if let Some(start) = start.take() {
                let _ = start.send(());
            }
            resume.recv()?;
            Ok(())
        })
    });
    ready.await?;
    for _ in 0..2 {
        let summary =
            tokio::time::timeout(Duration::from_secs(5), host.acquire_cold_summary(&identity))
                .await??;
        assert_eq!(summary.state.id, identity.agent_id);
    }
    assert!(host
        .try_get_loaded_runtime(&identity.agent_id)
        .await
        .is_none());
    release.send(())?;
    writer.await??;
    drop(reservation);
    Ok(())
}
