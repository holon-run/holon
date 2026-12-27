#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn mutation_lookup_skips_unrelated_draining_generations() -> Result<()> {
    use crate::runtime::mutation_owner::{MutationOwnerRegistry, TEST_REJECTIONS};

    let (_home, host) = test_host();
    let bridge = host.bridge();
    let mut leases = Vec::new();
    for id in ["alpha", "beta", "gamma"] {
        host.create_named_agent(id, None).await?;
        let runtime = host.get_public_agent(id).await?;
        let generation = host.inner.runtimes.read().await.agents[id].generation;
        let lease = runtime.execution_admission_lease()?;
        let owner = bridge.mutation_owner_for(id, runtime.instance_incarnation())?;
        assert_eq!(owner.owner_epoch(), 2);
        host.unload_runtime(id).await;
        // A live admission prevents exit proof. The accepted mutation must
        // still find the original generation, even after active removal.
        let reservation = owner.reserve().await?;
        assert!(bridge.runtime_for_mutation(&reservation).await?.is_some());
        leases.push((id, generation, lease));
    }

    let foreign = MutationOwnerRegistry::default().claim("unrelated", 1)?;
    let reservation = foreign.reserve().await?;
    assert_eq!(reservation.owner_epoch(), 1);
    let before = TEST_REJECTIONS.get();
    for _ in 0..134 {
        assert!(bridge.runtime_for_mutation(&reservation).await?.is_none());
    }
    assert_eq!(TEST_REJECTIONS.get() - before, 0);
    for (id, generation, lease) in leases {
        {
            let registry = host.inner.runtimes.read().await;
            assert!(registry.unloading_mutations.contains_key(&generation));
            assert!(registry.unloading_exits.contains_key(&generation));
        }
        drop(lease);
        // A subsequent unload drives the draining instance to exit proof.
        host.unload_runtime(id).await;
        let registry = host.inner.runtimes.read().await;
        assert!(!registry.unloading_mutations.contains_key(&generation));
        assert!(!registry.unloading_exits.contains_key(&generation));
    }
    assert!(bridge.runtime_for_mutation(&reservation).await?.is_none());
    host.shutdown().await?;
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn unload_runtime_only_removes_targeted_agent() {
    let (_home, host) = test_host();
    host.create_named_agent("alpha", None).await.unwrap();
    host.create_named_agent("beta", None).await.unwrap();

    let alpha = host.get_public_agent("alpha").await.unwrap();
    let beta = host.get_public_agent("beta").await.unwrap();

    {
        let registry = host.inner.runtimes.read().await;
        assert!(registry.agents.contains_key("alpha"));
        assert!(registry.agents.contains_key("beta"));
    }

    host.unload_runtime("alpha").await;
    assert!(alpha.execution_admission_lease().is_err());
    assert!(beta.execution_admission_lease().is_ok());

    {
        let registry = host.inner.runtimes.read().await;
        assert!(!registry.agents.contains_key("alpha"));
        assert!(registry.agents.contains_key("beta"));
    }

    let beta_runtime = host.get_public_agent("beta").await.unwrap();
    assert_eq!(
        beta_runtime
            .agent_summary()
            .await
            .unwrap()
            .identity
            .agent_id,
        "beta"
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn unload_runtime_drains_owned_mutations_before_reactivation() {
    let (_home, host) = test_host();
    host.create_named_agent("alpha", None).await.unwrap();
    let runtime = host.get_public_agent("alpha").await.unwrap();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let finished = Arc::new(AtomicBool::new(false));
    let worker_finished = Arc::clone(&finished);
    runtime
        .spawn_owned_mutation(async move {
            let _ = started_tx.send(());
            let _ = release_rx.await;
            worker_finished.store(true, Ordering::Release);
        })
        .unwrap();
    started_rx.await.unwrap();

    let mut unload = tokio::spawn({
        let host = host.clone();
        async move { host.unload_runtime("alpha").await }
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(25), &mut unload)
            .await
            .is_err(),
        "unload must wait for the admitted mutation"
    );
    release_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), unload)
        .await
        .unwrap()
        .unwrap();

    assert!(finished.load(Ordering::Acquire));
    assert!(runtime.spawn_owned_mutation(async {}).is_err());
    let replacement = host.get_public_agent("alpha").await.unwrap();
    assert!(replacement.execution_admission_lease().is_ok());
    assert_eq!(replacement.agent_state().await.unwrap().id, "alpha");
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn temporary_runtime_restores_exact_known_facts_before_opening_the_gate() {
    let (_home, host) = test_host();
    let (agent_id, runtime, runtime_task) = host.spawn_temporary_runtime("run").await.unwrap();
    runtime.wait_for_bootstrap().await.unwrap();
    runtime_task.abort();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !runtime_task.is_finished() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let (expected, abort_token, message_id) = runtime
        .prepare_known_host_installation_fixture()
        .await
        .unwrap();
    assert!(!abort_token.is_cancelled());
    let owner = host
        .bridge()
        .mutation_owner_for(&agent_id, runtime.instance_incarnation())
        .unwrap();
    assert!(matches!(
        owner.capture(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
    {
        let registry = host.inner.runtimes.read().await;
        assert!(registry.agents.is_empty());
        assert!(registry.unloading_mutations.is_empty());
        assert!(registry.temporary_runtimes.contains_key(&agent_id));
    }
    let reservations = host
        .reserve_agent_mutations(&[agent_id.clone()])
        .await
        .unwrap();
    let (state, queue_len, abort_handle_absent) = runtime.host_installation_snapshot().await;
    assert_eq!(state, expected);
    assert_eq!(
        queue_len, 0,
        "saved temporary queue must install before Ready"
    );
    assert!(abort_handle_absent);
    assert!(
        abort_token.is_cancelled(),
        "saved deferred abort must execute"
    );
    assert_eq!(owner.capture().unwrap().unwrap().state.as_ref(), &expected);
    assert_eq!(
        host.runtime_db()
            .queue_entries()
            .latest(&message_id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Aborted
    );
    drop(reservations);
    host.cleanup_temporary_runtime(agent_id, runtime, runtime_task)
        .await
        .unwrap();
    host.shutdown().await.unwrap();
}

async fn retiring_runtime_keeps_exact_known_installation_target(shutdown: bool) {
    let (_home, host) = test_host();
    let runtime = host.default_runtime().await.unwrap();
    let agent_id = host.config().default_agent_id.clone();
    host.inner.runtimes.read().await.agents[&agent_id]
        .task
        .abort();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !host.inner.runtimes.read().await.agents[&agent_id]
            .task
            .is_finished()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let (expected, abort_token, message_id) = runtime
        .prepare_known_host_installation_fixture()
        .await
        .unwrap();
    assert!(!abort_token.is_cancelled());
    let owner = host
        .inner
        .mutation_owners
        .current_owner(&agent_id, runtime.instance_incarnation())
        .unwrap();
    let blocker = owner.reserve().await.unwrap();
    let started = Arc::new(Notify::new());
    let recovered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let operation = tokio::spawn({
        let host = host.clone();
        let runtime = runtime.clone();
        let agent_id = agent_id.clone();
        let started = started.clone();
        let recovered = recovered.clone();
        let release = release.clone();
        let expected = expected.clone();
        let abort_token = abort_token.clone();
        async move {
            let worker_host = host.clone();
            host.run_owned_external_mutation(async move {
                started.notify_one();
                let reservations = worker_host.reserve_agent_mutations(&[agent_id]).await?;
                let (state, queue_len, abort_handle_absent) =
                    runtime.host_installation_snapshot().await;
                assert_eq!(state, expected);
                assert_eq!(
                    queue_len, 0,
                    "saved runtime queue must install before Ready"
                );
                assert!(abort_handle_absent);
                assert!(
                    abort_token.is_cancelled(),
                    "saved deferred abort must execute"
                );
                recovered.notify_one();
                release.notified().await;
                drop(reservations);
                Ok(())
            })
            .await
        }
    });
    started.notified().await;
    let retirement = tokio::spawn({
        let host = host.clone();
        let agent_id = agent_id.clone();
        async move {
            if shutdown {
                host.shutdown().await
            } else {
                host.unload_runtime(&agent_id).await;
                Ok(())
            }
        }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let registry = host.inner.runtimes.read().await;
            if !registry.agents.contains_key(&agent_id)
                && !registry.unloading_mutations.is_empty()
                && (!shutdown || registry.phase == HostRuntimePhase::Closing)
            {
                break;
            }
            drop(registry);
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(host
        .bridge()
        .runtime_for_mutation(&blocker)
        .await
        .unwrap()
        .is_some());
    drop(blocker);
    tokio::time::timeout(Duration::from_secs(5), recovered.notified())
        .await
        .unwrap();
    assert_eq!(owner.capture().unwrap().unwrap().state.as_ref(), &expected);
    assert_eq!(
        host.runtime_db()
            .queue_entries()
            .recent(Some(&agent_id), 100)
            .unwrap()
            .into_iter()
            .find(|record| record.message_id == message_id)
            .unwrap()
            .status,
        crate::types::QueueEntryStatus::Aborted
    );
    assert!(!retirement.is_finished());
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), operation)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), retirement)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(host
        .inner
        .runtimes
        .read()
        .await
        .unloading_mutations
        .is_empty());
    if !shutdown {
        host.shutdown().await.unwrap();
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn host_shutdown_restores_exact_known_facts_before_opening_the_gate() {
    retiring_runtime_keeps_exact_known_installation_target(true).await;
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn unload_runtime_restores_exact_known_facts_before_opening_the_gate() {
    retiring_runtime_keeps_exact_known_installation_target(false).await;
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn accepted_retirement_drains_its_instance_while_host_is_closing() {
    let (_home, host) = test_host();
    host.create_named_agent("closing-retirement", None)
        .await
        .unwrap();
    let runtime = host.get_public_agent("closing-retirement").await.unwrap();
    let incarnation = runtime.instance_incarnation();
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let drained = Arc::new(Notify::new());
    let finish = Arc::new(Notify::new());
    let operation = tokio::spawn({
        let host = host.clone();
        let worker = host.clone();
        let started = started.clone();
        let release = release.clone();
        let drained = drained.clone();
        let finish = finish.clone();
        async move {
            host.run_owned_external_mutation(async move {
                started.notify_one();
                release.notified().await;
                worker
                    .drain_retired_runtime("closing-retirement", incarnation)
                    .await?;
                drained.notify_one();
                finish.notified().await;
                Ok(())
            })
            .await
        }
    });
    started.notified().await;
    operation.abort();
    let _ = operation.await;
    let shutdown = tokio::spawn({
        let host = host.clone();
        async move { host.shutdown().await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while host.inner.runtimes.read().await.phase == HostRuntimePhase::Open {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), drained.notified())
        .await
        .unwrap();
    assert!(runtime.execution_admission_lease().is_err());
    assert!(runtime.spawn_owned_mutation(async {}).is_err());
    assert!(
        !shutdown.is_finished(),
        "Host still owns the accepted cleanup worker"
    );
    finish.notify_one();
    tokio::time::timeout(Duration::from_secs(5), shutdown)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn successful_retirement_retry_releases_previously_failed_generation() {
    let (_home, host) = test_host();
    host.create_named_agent("retry-retirement", None)
        .await
        .unwrap();
    let runtime = host.get_public_agent("retry-retirement").await.unwrap();
    let failed = Arc::new(Notify::new());
    runtime
        .spawn_owned_mutation({
            let failed = failed.clone();
            async move {
                failed.notify_one();
                panic!("fixture mutation worker failure");
            }
        })
        .unwrap();
    failed.notified().await;
    assert!(host
        .drain_retired_runtime("retry-retirement", runtime.instance_incarnation())
        .await
        .is_err());
    assert!(!host
        .inner
        .runtimes
        .read()
        .await
        .unloading_mutations
        .is_empty());
    host.drain_retired_runtime("retry-retirement", runtime.instance_incarnation())
        .await
        .unwrap();
    let registry = host.inner.runtimes.read().await;
    assert!(registry.unloading_mutations.is_empty());
    assert!(registry.unloading_exits.is_empty());
    drop(registry);
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn retirement_of_old_incarnation_does_not_drain_current_instance() {
    let (_home, host) = test_host();
    host.create_named_agent("current-retirement", None)
        .await
        .unwrap();
    let runtime = host.get_public_agent("current-retirement").await.unwrap();
    host.drain_retired_runtime("current-retirement", runtime.instance_incarnation() + 1)
        .await
        .unwrap();
    assert!(runtime.execution_admission_lease().is_ok());
    assert!(host
        .inner
        .runtimes
        .read()
        .await
        .agents
        .contains_key("current-retirement"));
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn host_shutdown_keeps_serve_maintenance_lease_until_external_mutations_drain() {
    let (_home, host) = canonical_test_host();
    let lease_path = host.config().runtime_db_maintenance_lock_path();
    let lease = crate::runtime_db::RuntimeDbLock::try_lock(&lease_path).unwrap();
    host.adopt_runtime_db_maintenance_lease(lease)
        .await
        .unwrap();
    assert!(crate::runtime_db::RuntimeDbLock::try_lock(&lease_path).is_err());
    host.spawn_daemon_runtime_db_retention();
    host.shutdown_daemon_runtime_db_retention().await;
    assert!(crate::runtime_db::RuntimeDbLock::try_lock(&lease_path).is_err());

    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let operation = tokio::spawn({
        let host = host.clone();
        let started = started.clone();
        let release = release.clone();
        async move {
            host.run_owned_external_mutation(async move {
                started.notify_one();
                release.notified().await;
                Ok(())
            })
            .await
        }
    });
    started.notified().await;
    operation.abort();
    let _ = operation.await;
    let mut shutdown = tokio::spawn({
        let host = host.clone();
        async move { host.shutdown().await }
    });
    while host.inner.runtimes.read().await.phase == HostRuntimePhase::Open {
        tokio::task::yield_now().await;
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(10), &mut shutdown)
            .await
            .is_err()
    );
    assert!(crate::runtime_db::RuntimeDbLock::try_lock(&lease_path).is_err());
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), shutdown)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(crate::runtime_db::RuntimeDbLock::try_lock(&lease_path).is_ok());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn host_model_migration_cancelled_caller_keeps_cold_owner_write_visible_to_shutdown() {
    let (_home, host) = canonical_test_host();
    let agent_id = "cold-model-migration";
    let mut state = AgentState::new(agent_id);
    state.turn_index = 17;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&state)
        .unwrap();
    let mut payload = serde_json::to_value(&state).unwrap();
    payload["model_override"] = json!("openai/gpt-5.4");
    host.runtime_db()
        .connection()
        .unwrap()
        .execute(
            "UPDATE agent_states SET payload_json = ?1 WHERE agent_id = ?2",
            rusqlite::params![serde_json::to_string(&payload).unwrap(), agent_id],
        )
        .unwrap();
    let owner = host
        .inner
        .mutation_owners
        .current_owner(agent_id, 1)
        .unwrap();
    let reservation = owner.reserve().await.unwrap();
    let operation = tokio::spawn({
        let host = host.clone();
        async move { host.migrate_model_config_routes(true).await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if !host
                .inner
                .external_mutation_tasks
                .lock()
                .unwrap()
                .is_empty()
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    operation.abort();
    let _ = operation.await;
    let mut shutdown = tokio::spawn({
        let host = host.clone();
        async move { host.shutdown().await }
    });
    while host.inner.runtimes.read().await.phase == HostRuntimePhase::Open {
        tokio::task::yield_now().await;
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(10), &mut shutdown)
            .await
            .is_err()
    );
    drop(reservation);
    tokio::time::timeout(Duration::from_secs(5), shutdown)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let migrated = host
        .runtime_db()
        .agent_states()
        .latest(agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(migrated.turn_index, 17);
    assert_eq!(
        migrated.model_override.unwrap().as_string(),
        crate::config::ModelRouteRef::parse_compatible("openai/gpt-5.4")
            .unwrap()
            .as_string()
    );
    assert!(host.inner.runtimes.read().await.agents.is_empty());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn host_shutdown_drains_owned_mutations_before_closing() {
    let (_home, host) = test_host();
    let runtime = host.default_runtime().await.unwrap();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let finished = Arc::new(AtomicBool::new(false));
    let worker_finished = Arc::clone(&finished);
    runtime
        .spawn_owned_mutation(async move {
            let _ = started_tx.send(());
            let _ = release_rx.await;
            worker_finished.store(true, Ordering::Release);
        })
        .unwrap();
    started_rx.await.unwrap();

    let mut shutdown = tokio::spawn({
        let host = host.clone();
        async move { host.shutdown().await }
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(25), &mut shutdown)
            .await
            .is_err(),
        "shutdown must wait for the admitted mutation"
    );
    release_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), shutdown)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    assert!(finished.load(Ordering::Acquire));
    assert!(runtime.spawn_owned_mutation(async {}).is_err());
    assert_eq!(
        host.inner.runtimes.read().await.phase,
        HostRuntimePhase::Closed
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn host_shutdown_cancelled_caller_keeps_shared_mutation_drain() {
    let (_home, host) = test_host();
    let runtime = host.default_runtime().await.unwrap();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let finished = Arc::new(AtomicBool::new(false));
    let worker_finished = Arc::clone(&finished);
    runtime
        .spawn_owned_mutation(async move {
            let _ = started_tx.send(());
            let _ = release_rx.await;
            worker_finished.store(true, Ordering::Release);
        })
        .unwrap();
    started_rx.await.unwrap();

    let first = tokio::spawn({
        let host = host.clone();
        async move { host.shutdown().await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while host.inner.runtimes.read().await.phase != HostRuntimePhase::Closing {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());

    let mut second = Box::pin(host.shutdown());
    assert!(
        tokio::time::timeout(Duration::from_millis(25), &mut second)
            .await
            .is_err(),
        "a later caller must await the same unfinished mutation drain"
    );
    assert!(!finished.load(Ordering::Acquire));
    release_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), second)
        .await
        .unwrap()
        .unwrap();
    assert!(finished.load(Ordering::Acquire));
    assert_eq!(
        host.inner.runtimes.read().await.phase,
        HostRuntimePhase::Closed
    );
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn unload_runtime_cancelled_caller_keeps_mutations_visible_to_shutdown() {
    let (_home, host) = test_host();
    host.create_named_agent("alpha", None).await.unwrap();
    let runtime = host.get_public_agent("alpha").await.unwrap();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let finished = Arc::new(AtomicBool::new(false));
    let worker_finished = Arc::clone(&finished);
    runtime
        .spawn_owned_mutation(async move {
            let _ = started_tx.send(());
            let _ = release_rx.await;
            worker_finished.store(true, Ordering::Release);
        })
        .unwrap();
    started_rx.await.unwrap();

    let unload = tokio::spawn({
        let host = host.clone();
        async move { host.unload_runtime("alpha").await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while host
            .inner
            .runtimes
            .read()
            .await
            .unloading_mutations
            .is_empty()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    unload.abort();
    assert!(unload.await.unwrap_err().is_cancelled());
    assert!(runtime.spawn_owned_mutation(async {}).is_err());
    assert!(!host
        .inner
        .runtimes
        .read()
        .await
        .agents
        .contains_key("alpha"));

    let mut shutdown = Box::pin(host.shutdown());
    assert!(
        tokio::time::timeout(Duration::from_millis(25), &mut shutdown)
            .await
            .is_err(),
        "shutdown must inherit the cancelled unload's admitted mutations"
    );
    assert!(!finished.load(Ordering::Acquire));
    release_tx.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), shutdown)
        .await
        .unwrap()
        .unwrap();
    assert!(finished.load(Ordering::Acquire));
    let registry = host.inner.runtimes.read().await;
    assert_eq!(registry.phase, HostRuntimePhase::Closed);
    assert!(registry.unloading_mutations.is_empty());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn unload_runtime_cancelled_caller_releases_completed_generation() {
    let (_home, host) = test_host();
    host.create_named_agent("alpha", None).await.unwrap();
    let runtime = host.get_public_agent("alpha").await.unwrap();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    runtime
        .spawn_owned_mutation(async move {
            let _ = started_tx.send(());
            let _ = release_rx.await;
        })
        .unwrap();
    started_rx.await.unwrap();

    let unload = tokio::spawn({
        let host = host.clone();
        async move { host.unload_runtime("alpha").await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while host
            .inner
            .runtimes
            .read()
            .await
            .unloading_mutations
            .is_empty()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    unload.abort();
    assert!(unload.await.unwrap_err().is_cancelled());
    release_tx.send(()).unwrap();

    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let released = host
                .inner
                .runtimes
                .read()
                .await
                .unloading_mutations
                .is_empty();
            if released && runtime.strong_handle_count() == 1 {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("cancelled unload must release the old runtime without Host shutdown");
    assert_eq!(
        host.inner.runtimes.read().await.phase,
        HostRuntimePhase::Open
    );
    let replacement = host.get_public_agent("alpha").await.unwrap();
    assert!(replacement.execution_admission_lease().is_ok());
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn host_shutdown_concurrent_callers_share_failure() {
    let (_home, host) = test_host();
    let runtime = host.default_runtime().await.unwrap();
    runtime
        .spawn_owned_mutation(async { panic!("controlled mutation failure") })
        .unwrap();

    let (first, second) = tokio::join!(host.shutdown(), host.shutdown());
    let first = first.unwrap_err();
    let second = second.unwrap_err();
    assert_eq!(first.to_string(), second.to_string());
    assert!(first
        .chain()
        .any(|error| error.is::<tokio::task::JoinError>()));
    let repeated = host.shutdown().await.unwrap_err();
    assert_eq!(first.to_string(), repeated.to_string());
    assert_eq!(
        host.inner.runtimes.read().await.phase,
        HostRuntimePhase::Closed
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn host_shutdown_preserves_public_agent_durable_status() {
    let (_home, host) = test_host();
    let storage = AppStorage::new_for_agent(
        host.agent_data_dir(&host.config().default_agent_id),
        &host.config().default_agent_id.clone(),
        host.runtime_db().clone(),
    )
    .unwrap();
    let mut state = AgentState::new(&host.config().default_agent_id);
    state.status = AgentStatus::Stopped;
    storage.write_agent_for_fixture(&state).unwrap();

    let _runtime = host.default_runtime().await.unwrap();
    host.shutdown().await.unwrap();

    let persisted = storage.read_agent().unwrap().unwrap();
    assert_eq!(persisted.status, AgentStatus::Stopped);
    let events = storage.read_recent_events(16).unwrap();
    assert!(events
        .iter()
        .any(|event| event.kind == "runtime_service_shutdown_requested"));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn host_shutdown_aborts_active_run_with_daemon_shutdown_reason() {
    let home = tempdir().unwrap();
    write_test_model_config(home.path());
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    config.user_home_dir = Some(home.path().to_path_buf());
    let agent_id = config.default_agent_id.clone();
    let started = Arc::new(Notify::new());
    let provider = Arc::new(BlockingProvider {
        started: started.clone(),
    });
    let host = RuntimeHost::new_with_provider(config, provider).unwrap();
    let runtime = host.default_runtime().await.unwrap();
    let started_wait = started.notified();

    runtime
        .enqueue(MessageEnvelope::new(
            &agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "block until daemon shutdown".into(),
            },
        ))
        .await
        .unwrap();
    let started = tokio::time::timeout(Duration::from_secs(5), started_wait).await;
    assert!(
        started.is_ok(),
        "provider turn should start; state: {:?}; queue: {:?}; events: {:?}",
        runtime.agent_state().await.unwrap(),
        runtime.storage().latest_queue_entries().unwrap(),
        runtime.storage().read_recent_events(12).unwrap(),
    );

    tokio::time::timeout(Duration::from_secs(5), host.shutdown())
        .await
        .expect("host shutdown should be bounded")
        .unwrap();

    let storage = host.agent_storage(&agent_id).unwrap();
    let persisted = storage.read_agent().unwrap().unwrap();
    assert_eq!(persisted.status, AgentStatus::AwakeIdle);
    assert_eq!(persisted.current_run_id, None);
    let terminal = persisted
        .last_turn_terminal
        .expect("aborted run should persist a terminal record");
    assert_eq!(terminal.kind, TurnTerminalKind::Interrupted);
    assert_eq!(terminal.reason.as_deref(), Some("daemon_shutdown"));
    let events = storage.read_recent_events(32).unwrap();
    assert!(events.iter().any(|event| {
        event.kind == "runtime_service_shutdown_requested"
            && event.data.get("aborted_run_id").is_some()
    }));
    assert!(events.iter().any(|event| {
        event.kind == "current_run_aborted"
            && event.data.get("reason").and_then(Value::as_str) == Some("daemon_shutdown")
    }));
    assert!(events.iter().any(|event| {
        event.kind == "message_processing_aborted"
            && event.data.get("reason").and_then(Value::as_str) == Some("daemon_shutdown")
    }));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn host_shutdown_awaits_runtime_task_after_abort() {
    let (_home, host) = test_host();
    let agent_id = host.config().default_agent_id.clone();
    let _runtime = host.default_runtime().await.unwrap();
    let aborted = Arc::new(AtomicBool::new(false));
    let replacement_task = {
        let aborted = aborted.clone();
        tokio::spawn(async move {
            let _abort_observed = AbortObserved(aborted);
            std::future::pending::<()>().await;
        })
    };

    let old_task = {
        let mut registry = host.inner.runtimes.write().await;
        let entry = registry
            .agents
            .get_mut(&agent_id)
            .expect("default runtime should be loaded");
        std::mem::replace(&mut entry.task, replacement_task)
    };
    old_task.abort();
    let _ = old_task.await;

    host.shutdown().await.unwrap();

    assert!(
        aborted.load(Ordering::SeqCst),
        "host shutdown should await the aborted runtime task"
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn host_shutdown_does_not_repoll_completed_tasks_after_grace_timeout() {
    let (_home, host) = test_host();
    host.default_runtime().await.unwrap();
    append_public_identity(&host, "shutdown-peer");
    host.get_or_create_agent("shutdown-peer").await.unwrap();

    let completed_task = tokio::spawn(async {});
    while !completed_task.is_finished() {
        tokio::task::yield_now().await;
    }
    let aborted = Arc::new(AtomicBool::new(false));
    let (started, started_rx) = tokio::sync::oneshot::channel();
    let pending_task = {
        let aborted = aborted.clone();
        tokio::spawn(async move {
            let _abort_observed = AbortObserved(aborted);
            started.send(()).unwrap();
            std::future::pending::<()>().await;
        })
    };
    started_rx.await.unwrap();

    let original_tasks = {
        let mut registry = host.inner.runtimes.write().await;
        let mut entries = registry.agents.values_mut();
        assert_eq!(entries.len(), 2);
        vec![
            std::mem::replace(&mut entries.next().unwrap().task, completed_task),
            std::mem::replace(&mut entries.next().unwrap().task, pending_task),
        ]
    };
    for task in original_tasks {
        task.abort();
        let _ = task.await;
    }

    host.shutdown().await.unwrap();

    assert!(
        aborted.load(Ordering::SeqCst),
        "the pending runtime task must be aborted and joined after the grace timeout"
    );
    let registry = host.inner.runtimes.read().await;
    assert_eq!(registry.phase, HostRuntimePhase::Closed);
    assert!(registry.agents.is_empty());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn daemon_style_shutdown_does_not_strand_public_agent_on_restart() {
    let (_home, host) = test_host();
    let config = host.config().as_ref().clone();
    let agent_id = config.default_agent_id.clone();
    let runtime = host.default_runtime().await.unwrap();

    runtime
        .enqueue(MessageEnvelope::new(
            &agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "before shutdown".into(),
            },
        ))
        .await
        .unwrap();
    wait_for_brief_count(&runtime, 1).await;

    host.shutdown().await.unwrap();

    let persisted = host
        .agent_storage(&agent_id)
        .unwrap()
        .read_agent()
        .unwrap()
        .unwrap();
    assert_ne!(persisted.status, AgentStatus::Stopped);

    let restarted =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("ok"))).unwrap();
    let runtime2 = restarted.default_runtime().await.unwrap();
    runtime2
        .enqueue(MessageEnvelope::new(
            &agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "after restart".into(),
            },
        ))
        .await
        .unwrap();
    wait_for_brief_count(&runtime2, 2).await;

    let final_state = runtime2.agent_state().await.unwrap();
    assert_ne!(final_state.status, AgentStatus::Stopped);
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn explicit_agent_stop_remains_durable_across_restart() {
    let (_home, host) = test_host();
    let config = host.config().as_ref().clone();
    let runtime = host.default_runtime().await.unwrap();
    runtime.control(ControlAction::Stop).await.unwrap();
    host.unload_runtime(&config.default_agent_id).await;

    let restarted =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("ok"))).unwrap();
    let stopped = restarted.default_runtime().await.unwrap();
    assert_eq!(
        stopped.agent_state().await.unwrap().status,
        AgentStatus::Stopped
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn stop_releases_active_workspace_occupancy() {
    let (_home, host) = test_host();
    let workspace_home = tempdir().unwrap();
    let workspace_path = workspace_home.path().to_path_buf();
    let workspace = host.ensure_workspace_entry(workspace_path.clone()).unwrap();
    let runtime = host.default_runtime().await.unwrap();
    runtime.attach_workspace(&workspace).await.unwrap();
    runtime
        .enter_workspace(
            &workspace,
            WorkspaceProjectionKind::CanonicalRoot,
            WorkspaceAccessMode::ExclusiveWrite,
            Some(workspace_path.clone()),
            None,
        )
        .await
        .unwrap();

    let active_entry = runtime
        .agent_state()
        .await
        .unwrap()
        .active_workspace_entry
        .expect("workspace entry should be active");
    assert!(
        active_entry.occupancy_id.is_none(),
        "#5844: entering a workspace must not write legacy occupancy"
    );
    assert!(
        host.workspace_occupancies().unwrap().is_empty(),
        "#5844: workspace_occupancies table must remain unwritten"
    );
    runtime.control(ControlAction::Stop).await.unwrap();

    let stopped = runtime.agent_state().await.unwrap();
    assert_eq!(stopped.status, AgentStatus::Stopped);
    // Without a legacy occupancy_id, Stop preserves the selected workspace entry
    // cleanly without mutating `workspace_occupancies`, and peers are not blocked.
    assert_eq!(
        stopped
            .active_workspace_entry
            .as_ref()
            .map(|entry| (&entry.workspace_id, &entry.occupancy_id)),
        Some((&workspace.workspace_id, &None)),
    );
    assert!(
        host.workspace_occupancies().unwrap().is_empty(),
        "stop must not write legacy workspace_occupancies rows"
    );

    host.create_named_agent("peer", None).await.unwrap();
    let peer = host.get_public_agent("peer").await.unwrap();
    peer.attach_workspace(&workspace).await.unwrap();
    peer.enter_workspace(
        &workspace,
        WorkspaceProjectionKind::CanonicalRoot,
        WorkspaceAccessMode::ExclusiveWrite,
        Some(workspace_path),
        None,
    )
    .await
    .unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn start_respawns_stopped_persistent_agent_runtime_loop() {
    let (_home, host) = test_host();
    let agent_id = host.config().default_agent_id.clone();
    let runtime = host.default_runtime().await.unwrap();
    runtime.control(ControlAction::Stop).await.unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let finished = {
            let registry = host.inner.runtimes.read().await;
            registry
                .agents
                .get(&agent_id)
                .map(|entry| entry.task.is_finished())
                .unwrap_or(false)
        };
        if finished {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for stopped runtime task to exit"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let started = host
        .control_public_agent(&agent_id, ControlAction::Start)
        .await
        .unwrap();
    assert!(runtime.execution_admission_lease().is_err());
    assert!(started.execution_admission_lease().is_ok());
    started
        .enqueue(MessageEnvelope::new(
            &agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "start me".into(),
            },
        ))
        .await
        .unwrap();
    wait_for_brief_count(&started, 1).await;

    let registry = host.inner.runtimes.read().await;
    let entry = registry
        .agents
        .get(&agent_id)
        .expect("expected live runtime entry");
    assert!(
        !entry.task.is_finished(),
        "start should restore a live runtime loop"
    );
    drop(registry);

    let briefs = started.storage().read_recent_briefs(10).unwrap();
    assert!(briefs.iter().any(|brief| brief.text.contains("done")));
    let events = started.storage().read_recent_events(100).unwrap();
    assert!(events.iter().any(|event| {
        event.kind == "message_acknowledged"
            && event.data["summary"].as_str() == Some("Queued work: start me")
    }));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn runtime_loop_failure_recovers_and_replays_canonical_claim_without_host_access() {
    let (_home, host) = canonical_test_host();
    let agent_id = host.config().default_agent_id.clone();
    let runtime = host.default_runtime().await.unwrap();
    runtime.inject_runtime_loop_failure_after_next_claim();
    let message = runtime
        .enqueue(MessageEnvelope::new(
            &agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "recover claimed message".into(),
            },
        ))
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let events = runtime.storage().read_recent_events(32).unwrap();
        let task_finished = host
            .inner
            .runtimes
            .read()
            .await
            .agents
            .get(&agent_id)
            .is_some_and(|entry| entry.task.is_finished());
        if task_finished
            && events
                .iter()
                .any(|event| event.kind == "agent_runtime_loop_failed")
            && runtime
                .storage()
                .latest_queue_entries()
                .unwrap()
                .iter()
                .any(|entry| {
                    entry.message_id == message.id && entry.status == QueueEntryStatus::Dequeued
                })
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for runtime loop failure event"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let state = runtime.agent_state().await.unwrap();
    let failure = state
        .last_runtime_failure
        .expect("runtime loop failure should be visible in agent state");
    assert!(failure
        .summary
        .contains("injected agent runtime loop failure after queue claim"));
    assert!(runtime
        .storage()
        .read_recent_events(32)
        .unwrap()
        .iter()
        .all(|event| {
            event.kind != "queue_claim_released_for_runtime_restart"
                || event.data["message_id"] != message.id
        }));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let queue_replayed = runtime
            .storage()
            .latest_queue_entries()
            .unwrap()
            .iter()
            .any(|entry| {
                entry.message_id == message.id && entry.status == QueueEntryStatus::Processed
            });
        let events = runtime.storage().read_recent_events(64).unwrap();
        let recovery_recorded = events.iter().any(|event| {
            event.kind == "scheduler_bootstrap_claim_recovered"
                && event.data["message_id"].as_str() == Some(message.id.as_str())
                && event.data["recovery_outcome"].as_str()
                    == Some("attempt_interrupted_for_reentry")
        });
        let replay_started = events.iter().any(|event| {
            event.kind == "turn_replay_started"
                && event.data["message_id"].as_str() == Some(message.id.as_str())
        });
        let recovered = events.iter().any(|event| {
            event.kind == "runtime_loop_recovered"
                && event.data["failed_generation"].as_u64() == Some(1)
                && event.data["recovered_generation"].as_u64() == Some(2)
        });
        let brief_delivered = runtime
            .storage()
            .read_recent_briefs(10)
            .unwrap()
            .iter()
            .any(|brief| brief.related_message_id.as_deref() == Some(message.id.as_str()));
        if queue_replayed && recovery_recorded && replay_started && recovered && brief_delivered {
            break;
        }
        if tokio::time::Instant::now() >= deadline {
            let queue = runtime.storage().latest_queue_entries().unwrap();
            let briefs = runtime.storage().read_recent_briefs(10).unwrap();
            let task_finished = host
                .inner
                .runtimes
                .read()
                .await
                .agents
                .get(&agent_id)
                .is_none_or(|entry| entry.task.is_finished());
            panic!(
                "timed out waiting for automatic canonical claim reconciliation and replay: \
                     queue={queue:?}, events={events:?}, briefs={briefs:?}, \
                     task_finished={task_finished}"
            );
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let registry = host.inner.runtimes.read().await;
    let entry = registry
        .agents
        .get(&agent_id)
        .expect("rebuilt runtime should be registered");
    assert!(
        !entry.task.is_finished(),
        "automatic recovery should start a fresh runtime loop"
    );
    let recovered = entry
        .runtime
        .storage()
        .read_recent_events(64)
        .unwrap()
        .into_iter()
        .find(|event| event.kind == "runtime_loop_recovered")
        .expect("original recovery Audit");
    host.runtime_db()
        .transaction(|tx| {
            let qualified: usize = tx.query_row(
                "SELECT COUNT(*) FROM audit_events
                     WHERE agent_id=?1 AND audit_event_id=?2
                       AND identity_incarnation>0 AND current_read_revision>0",
                rusqlite::params![agent_id, recovered.id],
                |row| row.get(0),
            )?;
            assert_eq!(qualified, 1);
            let receipt: usize = tx.query_row(
                "SELECT COUNT(*) FROM input_mutation_receipts
                     WHERE command_nonce=?1 AND family='audit'",
                [&recovered.id],
                |row| row.get(0),
            )?;
            assert_eq!(receipt, 0);
            Ok(())
        })
        .unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn runtime_reader_pressure_reconciles_started_operator_dispatch() {
    for after_provider in [false, true] {
        check_operator_dispatch_reader_pressure(after_provider, false).await;
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn cold_startup_reader_pressure_reconciles_started_operator_dispatch() {
    for after_provider in [false, true] {
        check_operator_dispatch_reader_pressure(after_provider, true).await;
    }
}

#[cfg(holon_lib_test_shard = "d")]
async fn check_operator_dispatch_reader_pressure(after_provider: bool, cold_restart: bool) {
    let (_home, mut host) = canonical_test_host();
    let agent_id = host.config().default_agent_id.clone();
    let runtime = host.default_runtime().await.unwrap();
    if cold_restart {
        runtime.wait_for_bootstrap().await.unwrap();
        host.shutdown_runtime_recovery_coordinator().await;
        host.runtime_db()
                .connection()
                .unwrap()
                .execute_batch(
                    "DROP TABLE IF EXISTS current_read_qualification; DROP TABLE IF EXISTS current_read_revisions;",
                )
                .unwrap();
    }
    runtime.inject_operator_dispatch_reader_failure(after_provider);
    let message = runtime
        .enqueue(MessageEnvelope::new(
            &agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "recover the actual started turn".into(),
            },
        ))
        .await
        .unwrap();
    drop(runtime);
    if cold_restart {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if host
                    .inner
                    .runtimes
                    .read()
                    .await
                    .agents
                    .get(&agent_id)
                    .is_some_and(|entry| *entry.phase.borrow() == AgentRuntimePhase::Terminated)
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("original loop must fail before restart");
        assert_eq!(
            host.runtime_db()
                .queue_entries()
                .latest(&message.id)
                .unwrap()
                .unwrap()
                .status,
            QueueEntryStatus::Dequeued,
        );
        let storage = host.agent_storage(&agent_id).unwrap();
        let turn = storage.read_recent_turns(1).unwrap().pop().unwrap();
        assert!(turn.terminal.is_none());
        assert!(turn.produced_brief_ids.is_empty());
        assert!(storage.read_recent_briefs(5).unwrap().iter().all(|brief| {
            brief.related_message_id.as_deref() != Some(message.id.as_str())
                || !matches!(brief.kind, BriefKind::Result | BriefKind::Failure)
        }));
        drop(storage);
        host = restart_fixture_host(host).await;
        host.recover_orphaned_queue_claims_at_startup()
            .await
            .unwrap();
    }
    let storage = host.agent_storage(&agent_id).unwrap();
    let expected_status = if after_provider {
        QueueEntryStatus::Quarantined
    } else {
        QueueEntryStatus::Processed
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let events = loop {
        let entry = host
            .runtime_db()
            .queue_entries()
            .latest(&message.id)
            .unwrap();
        let events = storage.read_recent_events(128).unwrap();
        if entry
            .as_ref()
            .is_some_and(|entry| entry.status == expected_status)
            && (cold_restart
                || events
                    .iter()
                    .any(|event| event.kind == "runtime_loop_recovered"))
        {
            break events;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "recovery did not reach {expected_status:?}: {entry:?}, events={:?}",
            events
                .iter()
                .map(|event| event.kind.as_str())
                .collect::<Vec<_>>(),
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let mut turns = storage.read_recent_turns(5).unwrap();
    turns.retain(|turn| {
        turn.trigger
            .as_ref()
            .and_then(|trigger| trigger.message_id.as_deref())
            == Some(message.id.as_str())
    });
    turns.sort_by_key(|turn| turn.turn_index);
    assert_eq!(turns.len(), if after_provider { 1 } else { 2 });
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "provider_round_completed"
                && turns
                    .iter()
                    .any(|t| event.data["turn_index"] == t.turn_index))
            .count(),
        1,
        "provider must run only once for the operator dispatch"
    );
    if cold_restart {
        let reviews = storage
            .read_recent_messages(10)
            .unwrap()
            .into_iter()
            .filter(|m| m.source_refs.get("source_message_id") == Some(&message.id))
            .count();
        assert_eq!(reviews, usize::from(after_provider));
    }
    let original = &turns[0];
    assert_eq!(
        original.terminal.as_ref().map(|terminal| terminal.kind),
        Some(crate::types::TurnTerminalKind::Interrupted)
    );
    let reason = original
        .terminal
        .as_ref()
        .and_then(|terminal| terminal.reason.as_deref());
    if cold_restart {
        assert!(reason.is_some_and(|reason| reason.starts_with("startup_recovery/")));
    } else {
        assert_eq!(
            reason,
            Some(if after_provider {
                "runtime_recovery_operator_dispatch_uncertain"
            } else {
                "interrupted_queue_claim_reentry"
            })
        );
    }
    if !after_provider {
        assert_ne!(original.run_id, turns[1].run_id);
        assert_eq!(
            turns[1].terminal.as_ref().map(|terminal| terminal.kind),
            Some(crate::types::TurnTerminalKind::Completed)
        );
    }
    host.runtime_db()
        .with_read(|connection| {
            let checkpoint: String = connection.query_row(
                "SELECT state FROM dispatch_memory_checkpoints WHERE agent_id=?1 AND turn_id=?2",
                rusqlite::params![agent_id, original.turn_id],
                |row| row.get(0),
            )?;
            assert_eq!(checkpoint, "done");
            Ok(())
        })
        .unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn non_retryable_runtime_loop_failure_does_not_trigger_automatic_recovery() {
    let (_home, host) = canonical_test_host();
    let agent_id = host.config().default_agent_id.clone();
    let runtime = host.default_runtime().await.unwrap();
    runtime.inject_non_retryable_runtime_loop_failure_after_next_claim();
    runtime
        .enqueue(MessageEnvelope::new(
            &agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "do not automatically recover".into(),
            },
        ))
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let finished = host
            .inner
            .runtimes
            .read()
            .await
            .agents
            .get(&agent_id)
            .is_some_and(|entry| entry.task.is_finished());
        if finished {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for non-retryable runtime failure"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    tokio::time::sleep(Duration::from_millis(100)).await;
    let registry = host.inner.runtimes.read().await;
    let entry = registry
        .agents
        .get(&agent_id)
        .expect("failed runtime entry should remain registered");
    assert_eq!(entry.generation, 1);
    assert!(
        entry.task.is_finished(),
        "non-retryable failures should not spawn a fresh runtime"
    );
    assert!(!registry.recovering.contains_key(&agent_id));
    drop(registry);
    assert!(runtime
        .storage()
        .read_recent_events(64)
        .unwrap()
        .iter()
        .all(|event| event.kind != "runtime_loop_recovered"));
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn runtime_host_new_builds_provider_from_valid_config() {
    let fixture = provider_test_config(Some("anthropic-token"));
    let host = RuntimeHost::new(fixture.config);
    assert!(host.is_ok());
}

#[cfg(holon_lib_test_shard = "d")]
#[test]
fn runtime_host_new_fails_when_no_configured_provider_is_available() {
    let _env_lock = crate::test_env::lock_env();
    let original_bootstrap = std::env::var_os("HOLON_BOOTSTRAP");
    std::env::remove_var("HOLON_BOOTSTRAP");
    let fixture = provider_test_config(None);
    let result = RuntimeHost::new(fixture.config);
    match original_bootstrap {
        Some(value) => std::env::set_var("HOLON_BOOTSTRAP", value),
        None => std::env::remove_var("HOLON_BOOTSTRAP"),
    }
    let err = result
        .err()
        .expect("missing provider auth should fail host construction");
    assert!(err
        .to_string()
        .contains("no available providers for configured model chain"));
    assert!(err
        .to_string()
        .contains("anthropic@default/claude-sonnet-5"));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn agent_lookup_visibility_and_local_status_gates() {
    let (_home, host) = test_host();
    let default_id = host.config().default_agent_id.clone();

    let private_child = AgentIdentityRecord::new(
        "child_private_1",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(default_id.clone()),
        Some("task-1".into()),
    );
    host.append_agent_identity(&private_child).unwrap();
    host.runtime_db()
        .agent_identities()
        .upsert(&private_child)
        .unwrap();
    let child_storage = host.agent_storage("child_private_1").unwrap();
    let mut child_state = AgentState::new("child_private_1");
    child_state.status = AgentStatus::AwakeRunning;
    child_storage.write_agent_for_fixture(&child_state).unwrap();

    let mut archived_child = AgentIdentityRecord::new(
        "child_archived_1",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(default_id.clone()),
        Some("task-1".into()),
    );
    archived_child.status = AgentRegistryStatus::Deleted;
    host.append_agent_identity(&archived_child).unwrap();
    host.runtime_db()
        .agent_identities()
        .upsert(&archived_child)
        .unwrap();

    let err = host
        .get_public_agent("child_private_1")
        .await
        .err()
        .expect("case=public_rejects_private_child: private child should be rejected");
    match err {
        PublicAgentError::Private { agent_id } => {
            assert_eq!(agent_id, "child_private_1", "case=public_rejects_private_child");
        }
        other => panic!("case=public_rejects_private_child: expected Private error, got: {other}"),
    }

    let private_runtime = host
        .get_agent_for_local_status("child_private_1")
        .await
        .expect("case=local_status_accepts_private_child: private child should be accessible");
    let private_summary = private_runtime.agent_summary().await.unwrap();
    assert_eq!(
        private_summary.identity.agent_id, "child_private_1",
        "case=local_status_accepts_private_child"
    );
    assert_eq!(
        private_summary.identity.visibility,
        AgentVisibility::Private,
        "case=local_status_accepts_private_child"
    );
    assert_eq!(
        private_summary.identity.kind,
        AgentKind::Child,
        "case=local_status_accepts_private_child"
    );

    let err = host
        .get_agent_for_local_status("child_archived_1")
        .await
        .err()
        .expect("case=local_status_rejects_deleted: archived agent should be rejected");
    match err {
        PublicAgentError::Deleted { agent_id } => {
            assert_eq!(agent_id, "child_archived_1", "case=local_status_rejects_deleted");
        }
        other => panic!("case=local_status_rejects_deleted: expected Deleted error, got: {other}"),
    }

    let err = host
        .get_agent_for_local_status("nonexistent_agent")
        .await
        .err()
        .expect("case=local_status_rejects_unknown: unknown agent should be rejected");
    match err {
        PublicAgentError::NotFound { agent_id } => {
            assert_eq!(agent_id, "nonexistent_agent", "case=local_status_rejects_unknown");
        }
        other => panic!("case=local_status_rejects_unknown: expected NotFound error, got: {other}"),
    }

    let public_runtime = host
        .get_agent_for_local_status(&default_id)
        .await
        .expect("case=local_status_accepts_public: public agent should be accessible");
    let public_summary = public_runtime.agent_summary().await.unwrap();
    assert_eq!(
        public_summary.identity.agent_id, default_id,
        "case=local_status_accepts_public"
    );
    assert_eq!(
        public_summary.identity.visibility,
        AgentVisibility::Public,
        "case=local_status_accepts_public"
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn restarted_agent_first_prompt_waits_for_pending_prior_mutation_reconciliation_without_runtime_failure(
) -> Result<()> {
    use crate::runtime::http_test_support::queue_mutation_witness;
    use crate::runtime::mutation_owner::{
        MutationOwner, MutationReservation, WitnessUnknownResolution,
    };
    use crate::runtime::resident_input_evidence::InputEvidenceScope;

    let home = tempdir()?;
    write_test_model_config(home.path());
    let agent_id = "lifecycle-reconcile-restart";

    // Phase 1: create named agent, complete an initial turn, then shut down host.
    let before_restart_turn = {
        let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
        config.user_home_dir = Some(home.path().to_path_buf());
        let host =
            RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("before-restart")))?;
        host.create_named_agent(agent_id, None).await?;
        let runtime = host.get_public_agent(agent_id).await?;
        let message = runtime
            .enqueue(MessageEnvelope::new(
                agent_id.to_owned(),
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: Some("operator".into()),
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Interject,
                MessageBody::Text {
                    text: "first turn before restart".into(),
                },
            ))
            .await?;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let processed = runtime
                .storage()
                .latest_queue_entries()?
                .iter()
                .any(|entry| {
                    entry.message_id == message.id && entry.status == QueueEntryStatus::Processed
                });
            if processed {
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for pre-restart turn"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let turn_index = runtime.agent_state().await?.turn_index;
        assert!(turn_index >= 1, "expected pre-restart turn to complete");
        host.shutdown().await?;
        turn_index
    };

    // Phase 2: restart host on the same home, plant a pending prior mutation
    // awaiting reconciliation right before bootstrap runs, and submit the first
    // post-restart prompt.
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
    config.user_home_dir = Some(home.path().to_path_buf());
    let host =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("after-restart")))?;
    let hold = host.hold_runtime_bootstrap_for_test(agent_id);
    let runtime = host.get_agent_for_operator_prompt(agent_id).await?;
    let incarnation = runtime.instance_incarnation();
    let owner = host
        .inner
        .mutation_owners
        .current_owner(agent_id, incarnation)?;
    let scope = InputEvidenceScope {
        agent_id: agent_id.to_owned(),
        identity_incarnation: incarnation,
    };
    let witness = queue_mutation_witness("restart-prior-reconcile", scope, runtime.now())?;
    let key = {
        let mut reservations = MutationOwner::reserve_all(vec![owner.clone()]).await?;
        MutationReservation::begin_all_with_witness(
            &mut reservations,
            "restart-prior-reconcile".into(),
            witness.clone(),
        )?
        .remove(0)
    };
    // Drop reservation with unfinished witness -> NeedsReconcile (retryable=true).
    assert!(matches!(
        owner.capture(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));

    let resolver = tokio::spawn({
        let owner = owner.clone();
        let witness = witness.clone();
        let key = key.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            witness.finish_original_attempt();
            let mut reservations = MutationOwner::reserve_all(vec![owner])
                .await
                .expect("reserve owner for reconciliation completion");
            let resolution =
                MutationReservation::resolve_input_unknown(&mut reservations, &key, &witness, None)
                    .expect("resolve pending prior mutation witness");
            assert_eq!(resolution, WitnessUnknownResolution::NotCommitted);
        }
    });

    hold.release();
    tokio::time::timeout(Duration::from_secs(5), runtime.wait_for_bootstrap())
        .await
        .expect("wait_for_bootstrap timed out")?;
    resolver.await?;

    let prompt = runtime
        .enqueue(MessageEnvelope::new(
            agent_id.to_owned(),
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: Some("operator".into()),
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Interject,
            MessageBody::Text {
                text: "first prompt after restart".into(),
            },
        ))
        .await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let processed = runtime
            .storage()
            .latest_queue_entries()?
            .iter()
            .any(|entry| {
                entry.message_id == prompt.id && entry.status == QueueEntryStatus::Processed
            });
        if processed {
            break;
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for post-restart turn; state={:?}",
            runtime.agent_state().await?
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let after_state = runtime.agent_state().await?;
    assert!(
        after_state.turn_index > before_restart_turn,
        "post-restart turn should advance turn_index: before={before_restart_turn}, after={}",
        after_state.turn_index
    );
    assert!(
        after_state.last_runtime_failure.is_none(),
        "transient prior mutation reconciliation must not record last_runtime_failure: {:?}",
        after_state.last_runtime_failure
    );
    let loop_failures: Vec<_> = runtime
        .storage()
        .read_recent_events(64)?
        .into_iter()
        .filter(|event| event.kind == "agent_runtime_loop_failed")
        .collect();
    assert!(
        loop_failures.is_empty(),
        "transient prior mutation reconciliation must not emit agent_runtime_loop_failed: {loop_failures:?}"
    );

    host.shutdown().await?;
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn restarted_agent_bootstrap_surfaces_unrecoverable_and_timed_out_reconciliation_failures(
) -> Result<()> {
    use crate::runtime::http_test_support::queue_mutation_witness;
    use crate::runtime::mutation_owner::{
        MutationOwner, MutationReservation, WitnessUnknownResolution,
    };
    use crate::runtime::resident_input_evidence::InputEvidenceScope;

    // Subcase A: unrecoverable prior mutation (no witness / no known commit)
    // fails immediately without waiting out the reconciliation bound and does
    // not arm automatic retryable recovery.
    {
        let (_home, host) = test_host();
        let agent_id = "unrecoverable-prior-reconcile";
        host.create_named_agent(agent_id, None).await?;
        host.unload_runtime(agent_id).await;
        let hold = host.hold_runtime_bootstrap_for_test(agent_id);
        let runtime = host.get_agent_for_operator_prompt(agent_id).await?;
        let owner = host
            .inner
            .mutation_owners
            .current_owner(agent_id, runtime.instance_incarnation())?;
        {
            let mut reservations = MutationOwner::reserve_all(vec![owner]).await?;
            MutationReservation::begin_all(&mut reservations, "unrecoverable-prior".into())?;
        }

        let started = std::time::Instant::now();
        hold.release();
        let err = tokio::time::timeout(Duration::from_secs(2), runtime.wait_for_bootstrap())
            .await
            .expect("unrecoverable reconciliation must fail promptly")
            .expect_err("unrecoverable prior mutation must fail bootstrap");
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "unrecoverable failure must not wait for the bounded retryable window: {:?}",
            started.elapsed()
        );
        assert!(
            err.to_string().contains("runtime commit outcome is unknown"),
            "unexpected bootstrap error: {err:#}"
        );
        assert!(runtime.bootstrap_failed());

        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let terminated = host
                .inner
                .runtimes
                .read()
                .await
                .agents
                .get(agent_id)
                .is_some_and(|entry| *entry.phase.borrow() == AgentRuntimePhase::Terminated);
            if terminated {
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for unrecoverable runtime loop to terminate"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
        assert!(
            !host
                .inner
                .runtimes
                .read()
                .await
                .recovering
                .contains_key(agent_id),
            "non-retryable reconciliation failure must not arm automatic recovery"
        );
        // Shutdown also observes the deliberately unresolved unknown commit.
        assert!(host.shutdown().await.is_err());
    }

    // Subcase B: retryable `NeedsReconcile` that persists past the bounded wait
    // still fails bootstrap, preserves `retryable=true` so host recovery arms,
    // and recovers cleanly once the stuck witness resolves.
    {
        let (_home, host) = test_host();
        let agent_id = "timed-out-prior-reconcile";
        host.create_named_agent(agent_id, None).await?;
        host.unload_runtime(agent_id).await;
        let hold = host.hold_runtime_bootstrap_for_test(agent_id);
        let runtime = host.get_agent_for_operator_prompt(agent_id).await?;
        runtime.set_bootstrap_reconcile_wait_timeout_for_test(Some(Duration::from_millis(80)));
        let incarnation = runtime.instance_incarnation();
        let owner = host
            .inner
            .mutation_owners
            .current_owner(agent_id, incarnation)?;
        let scope = InputEvidenceScope {
            agent_id: agent_id.to_owned(),
            identity_incarnation: incarnation,
        };
        let witness = queue_mutation_witness("stuck-prior-reconcile", scope, runtime.now())?;
        let key = {
            let mut reservations = MutationOwner::reserve_all(vec![owner.clone()]).await?;
            MutationReservation::begin_all_with_witness(
                &mut reservations,
                "stuck-prior-reconcile".into(),
                witness.clone(),
            )?
            .remove(0)
        };

        let started = std::time::Instant::now();
        hold.release();
        let err = tokio::time::timeout(Duration::from_secs(2), runtime.wait_for_bootstrap())
            .await
            .expect("bounded reconciliation wait must terminate")
            .expect_err("stuck NeedsReconcile must fail bootstrap after bound");
        assert!(
            started.elapsed() >= Duration::from_millis(60),
            "bounded wait should wait before surfacing NeedsReconcile: {:?}",
            started.elapsed()
        );
        assert!(
            err.to_string().contains("requires reconciliation"),
            "unexpected bootstrap error: {err:#}"
        );
        assert!(runtime.bootstrap_failed());

        // Host recovery coordinator must recognize `NeedsReconcile` as retryable.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let recovering_retryable = host
                .inner
                .runtimes
                .read()
                .await
                .recovering
                .get(agent_id)
                .is_some_and(|claim| claim.retryable);
            if recovering_retryable {
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for retryable recovery claim"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        // Resolve the witness and verify automatic recovery rebuilds a healthy runtime.
        witness.finish_original_attempt();
        {
            let mut reservations = MutationOwner::reserve_all(vec![owner]).await?;
            let resolution =
                MutationReservation::resolve_input_unknown(&mut reservations, &key, &witness, None)?;
            assert_eq!(resolution, WitnessUnknownResolution::NotCommitted);
        }
        host.notify_runtime_recovery(agent_id).await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            let healthy = {
                let registry = host.inner.runtimes.read().await;
                !registry.recovering.contains_key(agent_id)
                    && registry
                        .agents
                        .get(agent_id)
                        .is_some_and(|entry| entry.accepts_host_access() && !entry.runtime.bootstrap_failed())
            };
            if healthy {
                break;
            }
            anyhow::ensure!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for retryable NeedsReconcile host recovery"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        host.shutdown().await?;
    }

    Ok(())
}
