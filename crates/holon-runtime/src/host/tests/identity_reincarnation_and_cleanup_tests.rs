async fn identity_owner_deleted_fixture(host: &RuntimeHost, agent_id: &str) -> RuntimeHandle {
    host.create_public_named_agent(agent_id, None, None, None)
        .await
        .unwrap();
    let old = host.get_public_agent(agent_id).await.unwrap();
    let (_, job, _) = host
        .begin_public_agent_deletion(agent_id, false, "owner-fixture")
        .await
        .unwrap();
    host.execute_deletion_job(job).await.unwrap();
    old
}

async fn identity_owner_private_fixture(host: &RuntimeHost, agent_id: &str) -> RuntimeHandle {
    let identity = AgentIdentityRecord::new(
        agent_id,
        AgentKind::Named,
        AgentVisibility::Private,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PrivateChild,
        None,
        None,
    );
    host.runtime_db()
        .agent_identities()
        .upsert(&identity)
        .unwrap();
    host.cache_agent_identity(&identity).unwrap();
    let runtime = host.get_or_create_agent(agent_id).await.unwrap();
    runtime.wait_for_bootstrap().await.unwrap();
    runtime
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn reincarnation_waits_for_old_owner_outside_global_handoff() {
    let (_home, host) = test_host();
    let agent_id = "owner-reincarnation-race";
    let old = identity_owner_deleted_fixture(&host, agent_id).await;
    let owner = host.bridge().mutation_owner_for(agent_id, 1).unwrap();
    let reservation = owner.reserve().await.unwrap();
    let bootstrap_lock = host.agent_bootstrap_lock(agent_id);
    let initial_handoff = host.inner.bootstrap_handoff_lock.lock().await;
    let create = {
        let host = host.clone();
        tokio::spawn(async move {
            host.create_public_named_agent(agent_id, None, None, None)
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while bootstrap_lock.try_lock().is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    // The worker queued on this handoff after taking its bootstrap lock.
    // Our following lock request must pass only after it releases the handoff.
    drop(initial_handoff);
    let handoff = tokio::time::timeout(
        Duration::from_secs(5),
        host.inner.bootstrap_handoff_lock.lock(),
    )
    .await
    .unwrap();
    assert!(!create.is_finished());
    assert_eq!(
        host.runtime_db()
            .agent_identities()
            .latest(agent_id)
            .unwrap()
            .unwrap()
            .incarnation,
        1
    );
    drop(handoff);
    drop(reservation);
    let recreated = tokio::time::timeout(Duration::from_secs(10), create)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(recreated.identity.incarnation, 2);
    let current = host.get_public_agent(agent_id).await.unwrap();
    let state = current.agent_state().await.unwrap();
    assert!(old
        .update_agent_state(|state| {
            state.total_input_tokens = 999_999;
            Ok(())
        })
        .await
        .is_err());
    assert_eq!(
        host.runtime_db().agent_states().latest(agent_id).unwrap(),
        Some(state)
    );
    assert!(
        owner.capture().unwrap().is_none(),
        "old namespace must not publish a successor State"
    );
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn reincarnation_rejects_unknown_old_scope_without_creating_home() {
    let (_home, host) = test_host();
    let agent_id = "owner-reincarnation-unknown";
    let _old = identity_owner_deleted_fixture(&host, agent_id).await;
    let before = host.runtime_db().agent_states().latest(agent_id).unwrap();
    let owner = host.bridge().mutation_owner_for(agent_id, 1).unwrap();
    let key = {
        let mut reservation = owner.reserve().await.unwrap();
        reservation.begin(ids::audit_event_id()).unwrap()
    };
    assert!(!host.agent_data_dir(agent_id).exists());
    assert!(host
        .create_public_named_agent(agent_id, None, None, None)
        .await
        .is_err());
    let identity = host
        .runtime_db()
        .agent_identities()
        .latest(agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(identity.incarnation, 1);
    assert_eq!(identity.status, AgentRegistryStatus::Deleted);
    assert_eq!(
        host.runtime_db().agent_states().latest(agent_id).unwrap(),
        before
    );
    assert!(!host.agent_data_dir(agent_id).exists());
    assert!(
        matches!(owner.capture(), Err(MutationOwnerError::NeedsReconcile(pending)) if pending == key)
    );
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn archive_known_publication_fault_still_drains_instance_and_home() {
    let (_home, host) = test_host();
    let agent_id = "owner-private-known";
    let runtime = identity_owner_private_fixture(&host, agent_id).await;
    let before = host
        .runtime_db()
        .agent_identities()
        .latest(agent_id)
        .unwrap()
        .unwrap();
    host.fail_next_external_mutation_publication();
    tokio::time::timeout(
        Duration::from_secs(10),
        host.archive_private_agent(agent_id),
    )
    .await
    .unwrap()
    .unwrap();
    let identity = host
        .runtime_db()
        .agent_identities()
        .latest(agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(identity.status, AgentRegistryStatus::Deleted);
    assert_eq!(
        identity.revision,
        before.revision + 1,
        "known recovery must not repeat tombstone SQL"
    );
    assert!(host.try_get_loaded_runtime(agent_id).await.is_none());
    assert!(!runtime.accepts_execution_admission());
    assert!(!host.agent_data_dir(agent_id).exists());
    assert!(host
        .bridge()
        .mutation_owner_for(agent_id, 1)
        .unwrap()
        .capture()
        .is_ok());
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn cancelled_private_archive_finishes_drain_while_host_is_closing() {
    let (_home, host) = test_host();
    let agent_id = "owner-private-cancel";
    let runtime = identity_owner_private_fixture(&host, agent_id).await;
    let release = Arc::new(Notify::new());
    runtime
        .spawn_owned_mutation({
            let release = release.clone();
            async move { release.notified().await }
        })
        .unwrap();
    let owner = host.bridge().mutation_owner_for(agent_id, 1).unwrap();
    let reservation = owner.reserve().await.unwrap();
    let bootstrap_lock = host.agent_bootstrap_lock(agent_id);
    let archive = {
        let host = host.clone();
        tokio::spawn(async move { host.archive_private_agent(agent_id).await })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while bootstrap_lock.try_lock().is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    archive.abort();
    assert!(archive.await.unwrap_err().is_cancelled());
    let shutdown = {
        let host = host.clone();
        tokio::spawn(async move { host.shutdown().await })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if host.inner.runtimes.read().await.phase == HostRuntimePhase::Closing {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    drop(reservation);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if host
                .runtime_db()
                .agent_identities()
                .latest(agent_id)
                .unwrap()
                .unwrap()
                .status
                == AgentRegistryStatus::Deleted
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!shutdown.is_finished());
    assert!(
        host.agent_data_dir(agent_id).exists(),
        "home must outlive accepted mutations"
    );
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(10), shutdown)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!host.agent_data_dir(agent_id).exists());
    assert!(!runtime.accepts_execution_admission());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn public_deletion_known_publication_fault_still_drains_instance() {
    let (_home, host) = test_host();
    let agent_id = "owner-public-known";
    host.create_public_named_agent(agent_id, None, None, None)
        .await
        .unwrap();
    let runtime = host.get_public_agent(agent_id).await.unwrap();
    host.fail_next_external_mutation_publication();
    let (identity, job, created) = host
        .begin_public_agent_deletion(agent_id, false, "owner-known-fixture")
        .await
        .unwrap();
    assert!(created);
    assert_eq!(identity.status, AgentRegistryStatus::Deleting);
    assert_eq!(
        host.runtime_db()
            .agent_deletions()
            .latest_for_agent(agent_id)
            .unwrap(),
        Some(job)
    );
    assert!(host.try_get_loaded_runtime(agent_id).await.is_none());
    assert!(!runtime.accepts_execution_admission());
    assert!(host
        .bridge()
        .mutation_owner_for(agent_id, 1)
        .unwrap()
        .capture()
        .is_ok());
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn cancelled_temporary_cleanup_retains_instance_responsibility() {
    let (_home, host) = test_host();
    let (agent_id, runtime, runtime_task) = host.spawn_temporary_runtime("run").await.unwrap();
    runtime.wait_for_bootstrap().await.unwrap();
    let release = Arc::new(Notify::new());
    runtime
        .spawn_owned_mutation({
            let release = release.clone();
            async move { release.notified().await }
        })
        .unwrap();
    let cleanup = {
        let host = host.clone();
        let agent_id = agent_id.clone();
        let runtime = runtime.clone();
        tokio::spawn(async move {
            host.cleanup_temporary_runtime(agent_id, runtime, runtime_task)
                .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while host
            .inner
            .external_mutation_tasks
            .lock()
            .unwrap()
            .iter()
            .all(|task| task.is_finished())
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    cleanup.abort();
    assert!(cleanup.await.unwrap_err().is_cancelled());
    let shutdown = {
        let host = host.clone();
        tokio::spawn(async move { host.shutdown().await })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if host.inner.runtimes.read().await.phase == HostRuntimePhase::Closing {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!shutdown.is_finished());
    assert!(host.agent_data_dir(&agent_id).exists());
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(10), shutdown)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        host.runtime_db()
            .agent_identities()
            .latest(&agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    assert!(!host.agent_data_dir(&agent_id).exists());
    assert!(!runtime.accepts_execution_admission());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn temporary_cleanup_after_closing_keeps_host_exit_responsibility() {
    let (_home, host) = test_host();
    let (agent_id, runtime, runtime_task) = host.spawn_temporary_runtime("run").await.unwrap();
    runtime.wait_for_bootstrap().await.unwrap();
    let scheduler = runtime_task.abort_handle();
    assert!(host
        .inner
        .runtimes
        .read()
        .await
        .temporary_runtimes
        .contains_key(&agent_id));
    let release = Arc::new(Notify::new());
    runtime
        .spawn_owned_mutation({
            let release = release.clone();
            async move { release.notified().await }
        })
        .unwrap();
    let shutdown = {
        let host = host.clone();
        tokio::spawn(async move { host.shutdown().await })
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        while host.inner.runtimes.read().await.phase == HostRuntimePhase::Open {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(host
        .cleanup_temporary_runtime(agent_id.clone(), runtime.clone(), runtime_task)
        .await
        .is_err());
    assert!(!shutdown.is_finished());
    assert!(host.agent_data_dir(&agent_id).exists());
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(10), shutdown)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(scheduler.is_finished());
    assert!(!runtime.accepts_execution_admission());
    assert_eq!(
        host.runtime_db()
            .agent_identities()
            .latest(&agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    assert!(host.agent_data_dir(&agent_id).exists());
    assert!(host
        .inner
        .runtimes
        .read()
        .await
        .temporary_runtimes
        .is_empty());
    let identity_count = host
        .runtime_db()
        .agent_identities()
        .latest_all()
        .unwrap()
        .len();
    assert!(host.spawn_temporary_runtime("run").await.is_err());
    assert_eq!(
        host.runtime_db()
            .agent_identities()
            .latest_all()
            .unwrap()
            .len(),
        identity_count
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn temporary_cleanup_success_releases_host_entry_before_shutdown() {
    let (_home, host) = test_host();
    let (agent_id, runtime, runtime_task) = host.spawn_temporary_runtime("run").await.unwrap();
    runtime.wait_for_bootstrap().await.unwrap();
    assert!(host
        .inner
        .runtimes
        .read()
        .await
        .temporary_runtimes
        .contains_key(&agent_id));
    host.cleanup_temporary_runtime(agent_id.clone(), runtime, runtime_task)
        .await
        .unwrap();
    assert!(host
        .inner
        .runtimes
        .read()
        .await
        .temporary_runtimes
        .is_empty());
    assert!(!host.agent_data_dir(&agent_id).exists());
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn temporary_shutdown_preserves_unknown_from_late_accepted_host_writer() {
    let (_home, host) = test_host();
    let (agent_id, runtime, runtime_task) = host.spawn_temporary_runtime("run").await.unwrap();
    runtime.wait_for_bootstrap().await.unwrap();
    let scheduler = runtime_task.abort_handle();
    let owner = host
        .bridge()
        .mutation_owner_for(&agent_id, runtime.instance_incarnation())
        .unwrap();
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (key_tx, key_rx) = oneshot::channel();
    let caller = tokio::spawn({
        let host = host.clone();
        let agent_id = agent_id.clone();
        let started = started.clone();
        let release = release.clone();
        async move {
            let worker_host = host.clone();
            host.run_owned_external_mutation(async move {
                    started.notify_one();
                    release.notified().await;
                    assert_eq!(
                        worker_host.runtime_db().agent_identities().latest(&agent_id)?.unwrap().status,
                        AgentRegistryStatus::Deleted
                    );
                    let mut reservations = worker_host
                        .reserve_agent_mutations(&[agent_id.clone()])
                        .await?;
                    let before_payload: String = worker_host.runtime_db().connection()?.query_row(
                        "SELECT payload_json FROM agent_states WHERE agent_id = ?1",
                        [&agent_id],
                        |row| row.get(0),
                    )?;
                    let mut candidate: AgentState = serde_json::from_str(&before_payload)?;
                    candidate.total_input_tokens += 1;
                    let result = worker_host
                        .commit_external_agent_states(
                            &mut reservations,
                            vec![candidate.clone()],
                            "fixture-late-temporary-writer".into(),
                            || {
                                // Match the real model-migration State CAS:
                                // an accepted Host writer may finish after retirement.
                                worker_host.runtime_db().transaction(|tx| {
                                    let changed = tx.execute(
                                        "UPDATE agent_states
                                         SET payload_json = json_set(payload_json, '$.total_input_tokens', ?1)
                                         WHERE agent_id = ?2 AND payload_json = ?3",
                                        rusqlite::params![candidate.total_input_tokens, agent_id, before_payload],
                                    )?;
                                    anyhow::ensure!(changed == 1, "fixture State CAS must commit");
                                    Ok(())
                                })?;
                                Err::<(), _>(crate::runtime_db::persistence::mark_persistence_failure(
                                    anyhow!("fixture lost late Host State acknowledgment"),
                                    crate::runtime_db::PersistenceCertainty::Indeterminate,
                                    crate::runtime_db::persistence::PersistenceFailurePhase::Commit,
                                    None,
                                ))
                            },
                        )
                        .await;
                    let recovery = reservations[0].recovery()?.context("fixture recovery is missing")?;
                    let _ = key_tx.send((recovery.key, candidate));
                    result
                })
                .await
        }
    });
    started.notified().await;
    let shutdown = tokio::spawn({
        let host = host.clone();
        async move { host.shutdown().await }
    });
    // The first drain and metadata publication completed; shutdown must
    // still await the accepted Host writer before releasing this instance.
    let retired_identity = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let identity = host
                .runtime_db()
                .agent_identities()
                .latest(&agent_id)
                .unwrap()
                .unwrap();
            let closing = host.inner.runtimes.read().await.phase == HostRuntimePhase::Closing;
            if closing && identity.status == AgentRegistryStatus::Deleted && owner.capture().is_ok()
            {
                break identity;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(!shutdown.is_finished());
    release.notify_one();
    let (key, committed_state) = tokio::time::timeout(Duration::from_secs(5), key_rx)
        .await
        .unwrap()
        .unwrap();
    let caller_error = tokio::time::timeout(Duration::from_secs(5), caller)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(
        crate::runtime_db::persistence_certainty(&caller_error),
        Some(crate::runtime_db::PersistenceCertainty::Indeterminate)
    );
    let shutdown_error = tokio::time::timeout(Duration::from_secs(5), shutdown)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert!(
        format!("{shutdown_error:#}").contains(&key.operation_id),
        "shutdown must report the original unresolved operation: {shutdown_error:#}"
    );
    assert!(scheduler.is_finished());
    assert!(!runtime.accepts_execution_admission());
    assert!(host.agent_data_dir(&agent_id).exists());
    assert_eq!(
        host.runtime_db().agent_states().latest(&agent_id).unwrap(),
        Some(committed_state),
        "the late State SQL really committed despite its missing ACK"
    );
    assert_eq!(
        host.runtime_db()
            .agent_identities()
            .latest(&agent_id)
            .unwrap(),
        Some(retired_identity)
    );
    assert!(matches!(owner.capture(),
            Err(MutationOwnerError::NeedsReconcile(pending)) if pending == key));
    let reservation = owner.reserve().await.unwrap();
    let recovery = reservation.recovery().unwrap().unwrap();
    assert_eq!(recovery.key, key);
    assert!(recovery.known.is_none());
    let registry = host.inner.runtimes.read().await;
    assert_eq!(registry.phase, HostRuntimePhase::Closed);
    assert!(registry.temporary_runtimes.contains_key(&agent_id));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn temporary_cleanup_unknown_outcome_preserves_identity_and_home() {
    let (_home, host) = test_host();
    let (agent_id, runtime, runtime_task) = host.spawn_temporary_runtime("run").await.unwrap();
    runtime.wait_for_bootstrap().await.unwrap();
    let owner = host.bridge().mutation_owner_for(&agent_id, 1).unwrap();
    let key = {
        let mut reservation = owner.reserve().await.unwrap();
        reservation.begin(ids::audit_event_id()).unwrap()
    };
    assert!(host
        .cleanup_temporary_runtime(agent_id.clone(), runtime.clone(), runtime_task)
        .await
        .is_err());
    assert!(host.agent_data_dir(&agent_id).exists());
    assert_eq!(
        host.runtime_db()
            .agent_identities()
            .latest(&agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active
    );
    assert!(!runtime.accepts_execution_admission());
    assert!(
        matches!(owner.capture(), Err(MutationOwnerError::NeedsReconcile(pending)) if pending == key)
    );
    assert!(host
        .inner
        .runtimes
        .read()
        .await
        .temporary_runtimes
        .contains_key(&agent_id));
    assert!(host.shutdown().await.is_err());
    assert!(host.agent_data_dir(&agent_id).exists());
    assert_eq!(
        host.runtime_db()
            .agent_identities()
            .latest(&agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active
    );
    assert!(
        matches!(owner.capture(), Err(MutationOwnerError::NeedsReconcile(pending)) if pending == key)
    );
    assert!(host
        .inner
        .runtimes
        .read()
        .await
        .temporary_runtimes
        .contains_key(&agent_id));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn archive_private_agent_aborts_pending_queue_entries() {
    let (_home, host) = test_host();
    let parent_id = "archive-queue-parent";

    // Create parent agent.
    let parent = AgentIdentityRecord::new(
        parent_id,
        AgentKind::Default,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&parent).unwrap();
    host.runtime_db()
        .agent_identities()
        .upsert(&parent)
        .unwrap();

    // Create a private child with queued entries.
    let child_id = "archive-queue-child";
    let child = AgentIdentityRecord::new(
        child_id,
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_id.to_string()),
        Some("task-queue-1".to_string()),
    );
    host.append_agent_identity(&child).unwrap();
    host.runtime_db().agent_identities().upsert(&child).unwrap();
    host.runtime_db()
        .agent_canonical_relations()
        .upsert_supervision(
            &supervised_creation_records(&child, parent_id, "task-queue-1", None)
                .supervision
                .unwrap(),
        )
        .unwrap();

    let now = Utc::now();
    host.runtime_db()
        .queue_entries()
        .upsert(&QueueEntryRecord {
            message_id: "msg-queued-orphan-1".into(),
            agent_id: child_id.into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Queued,
            created_at: now,
            updated_at: now,
        })
        .unwrap();
    host.runtime_db()
        .queue_entries()
        .upsert(&QueueEntryRecord {
            message_id: "msg-interrupted-orphan-1".into(),
            agent_id: child_id.into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Interrupted,
            created_at: now,
            updated_at: now,
        })
        .unwrap();

    // Archive the private child agent.
    host.archive_private_agent(child_id).await.unwrap();

    // Verify queued entries were aborted.
    assert_eq!(
        host.runtime_db()
            .queue_entries()
            .latest("msg-queued-orphan-1")
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Aborted
    );
    assert_eq!(
        host.runtime_db()
            .queue_entries()
            .latest("msg-interrupted-orphan-1")
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Aborted
    );
    assert_eq!(
        host.runtime_db()
            .agent_canonical_relations()
            .latest(child_id)
            .unwrap()
            .unwrap()
            .supervision
            .unwrap()
            .state,
        AgentSupervisionState::Closed
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_pipeline_aborts_pending_queue_entries() {
    let (_home, host) = test_host();

    // Create a public self-owned agent with queued entries.
    let agent = AgentIdentityRecord::new(
        "delete-queue-me",
        AgentKind::Default,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&agent).unwrap();
    host.runtime_db().agent_identities().upsert(&agent).unwrap();

    let now = Utc::now();
    host.runtime_db()
        .queue_entries()
        .upsert(&QueueEntryRecord {
            message_id: "msg-queued-delete-1".into(),
            agent_id: "delete-queue-me".into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Queued,
            created_at: now,
            updated_at: now,
        })
        .unwrap();

    // Inspect terminalization before the private rows are purged.
    let (_, job, _) = host
        .begin_public_agent_deletion_with_archive("delete-queue-me", false, "operator", true)
        .await
        .unwrap();
    pause_deletion_before_private_purge(&host, job).await;

    // Verify the queued entry was aborted.
    assert_eq!(
        host.runtime_db()
            .queue_entries()
            .latest("msg-queued-delete-1")
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Aborted
    );
    resume_deletion_after_archive_failure(&host, "delete-queue-me").await;
    assert!(host
        .runtime_db()
        .queue_entries()
        .latest("msg-queued-delete-1")
        .unwrap()
        .is_none());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn runtime_entry_fixture_inspection_observes_without_activation() {
    let (_home, host) = test_host();
    let agent_id = host.config().default_agent_id.clone();
    assert!(!host.has_runtime_entry_for_fixture(&agent_id).await);
    assert!(!host.has_runtime_entry_for_fixture("missing").await);
    assert!(host.inner.runtimes.read().await.agents.is_empty());

    let _runtime = host.default_runtime().await.expect("load actual runtime");
    assert!(host.has_runtime_entry_for_fixture(&agent_id).await);
    assert!(!host.has_runtime_entry_for_fixture("missing").await);
    assert_eq!(host.inner.runtimes.read().await.agents.len(), 1);
    host.shutdown().await.expect("shutdown host");
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn read_only_host_methods_do_not_activate_runtime() {
    let (_home, host) = test_host();
    let agent_id = host.config().default_agent_id.clone();

    let _storage = host
        .operator_agent_read_storage(&agent_id)
        .expect("read storage");
    assert!(host.inner.runtimes.read().await.agents.is_empty());

    let loaded = host.try_get_loaded_runtime(&agent_id).await;
    assert!(loaded.is_none());
    assert!(host.inner.runtimes.read().await.agents.is_empty());

    let summary = host
        .local_agent_summary(&agent_id)
        .await
        .expect("local agent summary");
    assert_eq!(summary.agent.id, agent_id);
    assert_eq!(
        summary.loaded_agents_md.user_global_status,
        crate::types::AgentsMdLoadStatus::NotEvaluated
    );
    assert_eq!(
        summary.loaded_agents_md.agent_status,
        crate::types::AgentsMdLoadStatus::NotEvaluated
    );
    assert_eq!(
        summary.loaded_agents_md.workspace_status,
        crate::types::AgentsMdLoadStatus::NotEvaluated
    );
    assert!(host.inner.runtimes.read().await.agents.is_empty());

    let _worktree_summary = host
        .public_agent_worktree_summary(&agent_id)
        .expect("worktree summary");
    assert!(host.inner.runtimes.read().await.agents.is_empty());

    let _inspection = host
        .public_agent_scheduler_repair_inspection(&agent_id)
        .expect("scheduler repair inspection");
    assert!(host.inner.runtimes.read().await.agents.is_empty());
}
