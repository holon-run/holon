struct SaturatedRuntimeReaders {
    release: Vec<std::sync::mpsc::Sender<()>>,
    workers: Vec<std::thread::JoinHandle<()>>,
}

impl Drop for SaturatedRuntimeReaders {
    fn drop(&mut self) {
        for release in self.release.drain(..) {
            let _ = release.send(());
        }
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

// The wall-clock heartbeat assertions below prove the async runtime stays
// responsive while runtime readers are saturated. The 150ms default holds
// deterministically on local runs, but shared CI runners can stretch a
// 20ms tokio sleep well past it under load without any semantic
// regression (#3947); CI scales the budget through this environment
// variable instead of weakening the assertions themselves.
#[cfg(holon_lib_test_shard = "d")]
fn saturation_heartbeat_budget() -> Duration {
    const DEFAULT_BUDGET_MS: u64 = 150;
    let budget_ms = std::env::var("HOLON_TEST_SATURATION_HEARTBEAT_BUDGET_MS")
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|ms| *ms > 0)
        .unwrap_or(DEFAULT_BUDGET_MS);
    Duration::from_millis(budget_ms)
}

fn saturate_runtime_readers(host: &RuntimeHost) -> SaturatedRuntimeReaders {
    let mut held = SaturatedRuntimeReaders {
        release: Vec::new(),
        workers: Vec::new(),
    };
    let (ready, acquired) = std::sync::mpsc::channel();
    let capacity = host.runtime_db().reader_pool_stats_for_tests().capacity;
    for _ in 0..capacity {
        let db = host.runtime_db().clone();
        let ready = ready.clone();
        let (release, released) = std::sync::mpsc::channel();
        held.release.push(release);
        held.workers.push(std::thread::spawn(move || {
            db.with_read(|_| {
                ready.send(()).unwrap();
                let _ = released.recv();
                Ok(())
            })
            .unwrap();
        }));
    }
    for _ in 0..capacity {
        acquired.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    held
}

#[cfg(holon_lib_test_shard = "d")]
fn saturate_runtime_preparation_reader(host: &RuntimeHost) -> SaturatedRuntimeReaders {
    let mut held = SaturatedRuntimeReaders {
        release: Vec::new(),
        workers: Vec::new(),
    };
    let (ready, acquired) = std::sync::mpsc::channel();
    let capacity = host
        .runtime_db()
        .preparation_pool_stats_for_tests()
        .capacity;
    for _ in 0..capacity {
        let db = host.runtime_db().clone();
        let ready = ready.clone();
        let (release, released) = std::sync::mpsc::channel();
        held.release.push(release);
        held.workers.push(std::thread::spawn(move || {
            db.read_for_preparation(|_| {
                ready.send(()).unwrap();
                let _ = released.recv();
                Ok(())
            })
            .unwrap();
        }));
    }
    for _ in 0..capacity {
        acquired.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    held
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn runtime_constructor_cancellation_retains_activation_guards() {
    let (_home, host, _task) = source_bound_invocation_fixture();
    let (started, constructed) = tokio::sync::oneshot::channel();
    let (release, released) = std::sync::mpsc::channel();
    *host.inner.runtime_constructor_gate.lock().unwrap() = Some((started, released));
    let activation_host = host.clone();
    let activation = tokio::spawn(async move {
        activation_host
            .get_or_create_agent("source-bound-child")
            .await
    });
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), constructed)
            .await
            .unwrap()
            .unwrap(),
        "source-bound-child"
    );
    activation.abort();
    assert!(activation.await.err().unwrap().is_cancelled());
    assert!(host.inner.bootstrap_handoff_lock.try_lock().is_err());
    assert!(host.inner.runtimes.try_read().is_ok());
    assert!(host
        .inner
        .runtimes
        .read()
        .await
        .constructing
        .contains_key("source-bound-child"));
    let next_host = host.clone();
    let next =
        tokio::spawn(async move { next_host.get_or_create_agent("source-bound-child").await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert!(!next.is_finished());
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(3), next)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    {
        let registry = host.inner.runtimes.read().await;
        assert!(registry.agents.contains_key("source-bound-child"));
        assert_eq!(
            registry.next_generation, 2,
            "must not construct a second runtime"
        );
    }
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn temporary_runtime_constructor_cancellation_archives_unclaimed_identity() {
    let (_home, host) = test_host();
    let (started, constructed) = tokio::sync::oneshot::channel();
    let (release, released) = std::sync::mpsc::channel();
    *host.inner.runtime_constructor_gate.lock().unwrap() = Some((started, released));
    let creation_host = host.clone();
    let creation = tokio::spawn(async move { creation_host.spawn_temporary_runtime("run").await });
    let agent_id = tokio::time::timeout(Duration::from_secs(3), constructed)
        .await
        .unwrap()
        .unwrap();
    creation.abort();
    assert!(creation.await.err().unwrap().is_cancelled());
    assert!(host.inner.bootstrap_handoff_lock.try_lock().is_err());
    assert!(host.inner.runtimes.try_read().is_ok());
    assert!(host
        .inner
        .runtimes
        .read()
        .await
        .constructing
        .contains_key(&agent_id));
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if host
                .agent_identity_record(&agent_id)
                .unwrap()
                .unwrap()
                .status
                == AgentRegistryStatus::Deleted
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert!(host.try_get_loaded_runtime(&agent_id).await.is_none());
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn temporary_runtime_unclaimed_handoff_archives_identity() {
    let (_home, host) = test_host();
    let creation_host = host.clone();
    let creation = tokio::spawn(async move {
        creation_host
            .spawn_temporary_runtime_owned("run", &CancellationToken::new())
            .await
    });
    tokio::time::timeout(Duration::from_secs(3), async {
        while !creation.is_finished() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    // Drop a completed, unconsumed task result, not only an in-flight request.
    let identities = host.runtime_db().agent_identities().latest_all().unwrap();
    let agent_id = identities
        .into_iter()
        .find(|identity| RuntimeHost::is_temporary_agent_id(&identity.agent_id))
        .unwrap()
        .agent_id;
    drop(creation);
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if host
                .agent_identity_record(&agent_id)
                .unwrap()
                .unwrap()
                .status
                == AgentRegistryStatus::Deleted
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    host.shutdown().await.unwrap();
}

async fn wait_for_runtime_operation_admission(host: &RuntimeHost, expected: usize) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while host.inner.runtime_operations.lock().unwrap().tasks.len() < expected {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("runtime operation was not admitted");
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn cancelled_activation_releases_bootstrap_wait() {
    let (_home, host, _task) = source_bound_invocation_fixture();
    host.inner
        .bootstrap_provider_active
        .store(true, Ordering::Release);
    let activation_host = host.clone();
    let activation = tokio::spawn(async move {
        activation_host
            .get_or_create_agent("source-bound-child")
            .await
    });
    wait_for_runtime_operation_admission(&host, 1).await;
    activation.abort();
    assert!(activation.await.err().unwrap().is_cancelled());
    tokio::time::timeout(Duration::from_secs(3), host.drain_runtime_operations())
        .await
        .expect("cancelled bootstrap wait must finish without onboarding");
    assert!(host.inner.bootstrap_provider_active.load(Ordering::Acquire));
    assert_eq!(host.inner.runtimes.read().await.next_generation, 1);
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn shutdown_cancels_activation_bootstrap_wait() {
    let (_home, host, _task) = source_bound_invocation_fixture();
    host.inner
        .bootstrap_provider_active
        .store(true, Ordering::Release);
    let bridge = host.bridge();
    let bridge_wait = bridge.wait_for_bootstrap_ready();
    tokio::pin!(bridge_wait);
    assert!(futures_util::poll!(&mut bridge_wait).is_pending());
    let activation_host = host.clone();
    let activation = tokio::spawn(async move {
        activation_host
            .get_or_create_agent("source-bound-child")
            .await
    });
    wait_for_runtime_operation_admission(&host, 1).await;
    tokio::time::timeout(Duration::from_secs(3), host.shutdown())
        .await
        .expect("shutdown must not wait for onboarding")
        .unwrap();
    let error = activation.await.unwrap().err().unwrap();
    assert!(error.downcast_ref::<RuntimeAdmissionClosed>().is_some());
    let error = bridge_wait.await.err().unwrap();
    assert!(error.downcast_ref::<RuntimeAdmissionClosed>().is_some());
    assert!(host.inner.bootstrap_provider_active.load(Ordering::Acquire));
    assert_eq!(host.inner.runtimes.read().await.next_generation, 1);
    assert!(host
        .inner
        .runtime_operations
        .lock()
        .unwrap()
        .tasks
        .is_empty());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn shutdown_drains_cancelled_cold_runtime_construction() {
    let (_home, host, _task) = source_bound_invocation_fixture();
    let (started, constructed) = tokio::sync::oneshot::channel();
    let (release, released) = std::sync::mpsc::channel();
    *host.inner.runtime_constructor_gate.lock().unwrap() = Some((started, released));
    let activation_host = host.clone();
    let activation = tokio::spawn(async move {
        activation_host
            .get_or_create_agent("source-bound-child")
            .await
    });
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), constructed)
            .await
            .unwrap()
            .unwrap(),
        "source-bound-child"
    );
    activation.abort();
    assert!(activation.await.err().unwrap().is_cancelled());
    let shutdown_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let shutdown = host.shutdown();
    tokio::pin!(shutdown);
    assert!(futures_util::poll!(&mut shutdown).is_pending());
    tokio::time::timeout_at(
        shutdown_deadline,
        host.inner.runtime_operations_token.cancelled(),
    )
    .await
    .unwrap();
    assert!(host.inner.runtime_operations_token.is_cancelled());
    assert!(host.inner.bootstrap_handoff_lock.try_lock().is_err());
    assert!(host.inner.runtimes.try_read().is_ok());
    assert!(host
        .inner
        .runtimes
        .read()
        .await
        .constructing
        .contains_key("source-bound-child"));
    release.send(()).unwrap();
    tokio::time::timeout_at(shutdown_deadline, &mut shutdown)
        .await
        .unwrap()
        .unwrap();
    let registry = host.inner.runtimes.read().await;
    assert_eq!(registry.phase, HostRuntimePhase::Closed);
    assert_eq!(registry.next_generation, 2);
    assert!(registry.agents.is_empty());
    assert!(host
        .inner
        .runtime_operations
        .lock()
        .unwrap()
        .tasks
        .is_empty());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn shutdown_drains_cancelled_temporary_runtime_construction() {
    let (_home, host) = test_host();
    let (started, constructed) = tokio::sync::oneshot::channel();
    let (release, released) = std::sync::mpsc::channel();
    *host.inner.runtime_constructor_gate.lock().unwrap() = Some((started, released));
    let creation_host = host.clone();
    let creation = tokio::spawn(async move { creation_host.spawn_temporary_runtime("run").await });
    let agent_id = tokio::time::timeout(Duration::from_secs(3), constructed)
        .await
        .unwrap()
        .unwrap();
    creation.abort();
    assert!(creation.await.err().unwrap().is_cancelled());
    let shutdown_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let shutdown = host.shutdown();
    tokio::pin!(shutdown);
    assert!(futures_util::poll!(&mut shutdown).is_pending());
    tokio::time::timeout_at(
        shutdown_deadline,
        host.inner.runtime_operations_token.cancelled(),
    )
    .await
    .unwrap();
    assert!(host.inner.runtime_operations_token.is_cancelled());
    assert!(host.inner.bootstrap_handoff_lock.try_lock().is_err());
    assert!(host.inner.runtimes.try_read().is_ok());
    assert!(host
        .inner
        .runtimes
        .read()
        .await
        .constructing
        .contains_key(&agent_id));
    release.send(()).unwrap();
    tokio::time::timeout_at(shutdown_deadline, &mut shutdown)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        host.agent_identity_record(&agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    assert!(host.try_get_loaded_runtime(&agent_id).await.is_none());
    assert!(host
        .inner
        .runtime_operations
        .lock()
        .unwrap()
        .tasks
        .is_empty());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn shutdown_drains_dropped_temporary_runtime_cleanup() {
    let (_home, host) = test_host();
    let pending = host
        .spawn_temporary_runtime_owned("run", &CancellationToken::new())
        .await
        .unwrap();
    let agent_id = pending.spawned.lock().unwrap().as_ref().unwrap().0.clone();
    let archive_lock = host.agent_bootstrap_lock(&agent_id);
    let archive = archive_lock.lock().await;
    drop(pending);
    let shutdown_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let shutdown = host.shutdown();
    tokio::pin!(shutdown);
    assert!(futures_util::poll!(&mut shutdown).is_pending());
    tokio::time::timeout_at(
        shutdown_deadline,
        host.inner.runtime_operations_token.cancelled(),
    )
    .await
    .unwrap();
    assert!(host.inner.runtime_operations_token.is_cancelled());
    assert_eq!(
        host.agent_identity_record(&agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active
    );
    drop(archive);
    tokio::time::timeout_at(shutdown_deadline, &mut shutdown)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        host.agent_identity_record(&agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    assert!(host
        .inner
        .runtime_operations
        .lock()
        .unwrap()
        .tasks
        .is_empty());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn shutdown_archives_unconsumed_temporary_runtime_handoff() {
    let (_home, host) = test_host();
    let pending = host
        .spawn_temporary_runtime_owned("run", &CancellationToken::new())
        .await
        .unwrap();
    let agent_id = pending.spawned.lock().unwrap().as_ref().unwrap().0.clone();
    tokio::time::timeout(Duration::from_secs(3), host.shutdown())
        .await
        .unwrap()
        .unwrap();
    assert!(pending.spawned.lock().unwrap().is_none());
    assert_eq!(
        host.agent_identity_record(&agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    assert!(host
        .inner
        .runtime_operations
        .lock()
        .unwrap()
        .tasks
        .is_empty());
    drop(pending);
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn shutdown_cancels_queued_runtime_construction() {
    let (_home, host, _task) = source_bound_invocation_fixture();
    let identities_before = host
        .runtime_db()
        .agent_identities()
        .latest_all()
        .unwrap()
        .len();
    let handoff = host.inner.bootstrap_handoff_lock.lock().await;
    let activation_host = host.clone();
    let activation = tokio::spawn(async move {
        activation_host
            .get_or_create_agent("source-bound-child")
            .await
    });
    let creation_host = host.clone();
    let creation = tokio::spawn(async move { creation_host.spawn_temporary_runtime("run").await });
    wait_for_runtime_operation_admission(&host, 2).await;
    // Neither operation has started constructing. Shutdown must finish even
    // while the handoff lock stays held.
    tokio::time::timeout(Duration::from_secs(3), host.shutdown())
        .await
        .expect("shutdown must cancel queued constructors")
        .unwrap();
    assert!(activation
        .await
        .unwrap()
        .err()
        .unwrap()
        .downcast_ref::<RuntimeAdmissionClosed>()
        .is_some());
    assert!(creation
        .await
        .unwrap()
        .err()
        .unwrap()
        .downcast_ref::<RuntimeAdmissionClosed>()
        .is_some());
    assert_eq!(host.inner.runtimes.read().await.next_generation, 1);
    assert_eq!(
        host.runtime_db()
            .agent_identities()
            .latest_all()
            .unwrap()
            .len(),
        identities_before
    );
    assert!(host
        .inner
        .runtime_operations
        .lock()
        .unwrap()
        .tasks
        .is_empty());
    drop(handoff);
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn runtime_activation_saturation_takes_over_asynchronously_and_bootstraps_after_release() {
    let (_home, host, _task) = source_bound_invocation_fixture();
    let held = saturate_runtime_readers(&host);
    let activation_host = host.clone();
    let activation = tokio::spawn(async move {
        activation_host
            .get_or_create_agent("source-bound-child")
            .await
    });
    let started = std::time::Instant::now();
    tokio::time::sleep(Duration::from_millis(20)).await;
    let heartbeat = started.elapsed();

    // Memory-first activation takes over asynchronously: saturated runtime
    // readers neither block nor fail the cold handoff. Database bootstrap
    // can still be waiting for a reader, so handoff does not imply a
    // completed bootstrap.
    let runtime = tokio::time::timeout(Duration::from_secs(3), activation)
        .await
        .expect("activation must take over while runtime readers are saturated")
        .unwrap()
        .expect("cold activation must return a handle under read saturation");
    let ordinary = host.runtime_db().reader_pool_stats_for_tests();
    assert_eq!(ordinary.current_connections, ordinary.capacity);
    assert_eq!(ordinary.idle_connections, 0);
    let preparation = host.runtime_db().preparation_pool_stats_for_tests();
    assert_eq!(
        preparation.capacity,
        crate::runtime_db::DEFAULT_PREPARATION_MAX_CONNECTIONS
    );
    assert!(preparation.current_connections > 0);
    assert!(preparation.current_connections <= preparation.capacity);
    assert!(
        heartbeat < saturation_heartbeat_budget(),
        "{heartbeat:?} exceeds saturation heartbeat budget"
    );
    drop(held);
    // Read saturation defers the takeover's database bootstrap instead of
    // failing it: once readers are released, the takeover converges to a
    // completed bootstrap, either on this handle or through a retryable
    // recovery rebuild. Explicit read deadlines remain covered by the
    // scoped reader-pool tests.
    let converged = 'converge: {
        match tokio::time::timeout(Duration::from_secs(2), runtime.wait_for_bootstrap()).await {
            Ok(Ok(())) => break 'converge true,
            Ok(Err(_)) | Err(_) => {}
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if let Some(loaded) = host.try_get_loaded_runtime("source-bound-child").await {
                let bootstrapped =
                    tokio::time::timeout(Duration::from_secs(1), loaded.wait_for_bootstrap())
                        .await
                        .map(|result| result.is_ok())
                        .unwrap_or(false);
                if bootstrapped {
                    break 'converge true;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        false
    };
    assert!(
        converged,
        "runtime bootstrap must converge after saturated readers are released"
    );
    let loaded = host
        .try_get_loaded_runtime("source-bound-child")
        .await
        .expect("completed takeover must expose the current loaded runtime");
    tokio::time::timeout(Duration::from_secs(1), loaded.wait_for_bootstrap())
        .await
        .expect("current runtime bootstrap must be complete")
        .expect("current runtime bootstrap must succeed");
    host.shutdown_runtime_recovery_coordinator().await;
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn invocation_activation_reader_pressure_and_target_deletion_preserve_cancellation() {
    for saturated in [false, true] {
        let (_home, host, task) = source_bound_invocation_fixture();
        let child_id = "source-bound-child";
        let prepared = crate::runtime::AgentMessageDeliveryService::prepare(
            AgentMessageSendRequest {
                target_agent_id: child_id.into(),
                content: MessageBody::Text {
                    text: "queued invocation".into(),
                },
                client_idempotency_key: task.id.clone(),
                correlation_id: Some(task.id.clone()),
                causation_id: None,
                requested_priority: Some(Priority::Normal),
                forward: false,
                reply_context_id: None,
            },
            AgentMessageCallerContext {
                caller_principal: format!("agent:{}", task.agent_id),
                caller_agent_id: Some(task.agent_id.clone()),
                principal_kind: AgentMessagePrincipalKind::SupervisingParent,
                route: "supervision_follow_up".into(),
                origin: MessageOrigin::Task {
                    task_id: task.id.clone(),
                },
                authority_class: AuthorityClass::OperatorInstruction,
                delivery_surface: MessageDeliverySurface::RuntimeSystem,
                admission_context: AdmissionContext::RuntimeOwned,
                current_turn_id: None,
                current_task_id: Some(task.id.clone()),
                current_work_item_id: None,
                inherited_routing_context: None,
                routing_activation_id: None,
            },
        )
        .unwrap();
        let now = Utc::now();
        let identity = host.agent_identity_record(child_id).unwrap().unwrap();
        let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
            agent_id: child_id.into(),
            identity_incarnation: identity.incarnation,
        };
        let mut command = crate::runtime_db::transitions::PreparedQueueTransition::new(
            crate::runtime_db::transitions::QueueTransitionCommand {
                agent_id: child_id.into(),
                operation: crate::runtime_db::transitions::QueueOperation::Admit,
                mutation: crate::runtime_db::transitions::QueueMutation::Upsert(
                    crate::types::QueueEntryRecord {
                        message_id: prepared.message.id.clone(),
                        agent_id: child_id.into(),
                        priority: Priority::Normal,
                        status: QueueEntryStatus::Queued,
                        created_at: now,
                        updated_at: now,
                    },
                ),
                scheduler_claim_work_item: None,
                agent_state: None,
                message_evidence: vec![prepared.message],
                transcript_entries: Vec::new(),
                turn_record: None,
                audit_events: Vec::new(),
                notify_scheduler: false,
                fault: None,
                brief_evidence: Vec::new(),
            },
        );
        command.delivery = Some(prepared.record);
        // Persist the original admission ACK without activating its cold target.
        let admission = crate::runtime_db::transitions::PreparedInputTransition::queue(
            scope.clone(),
            crate::ids::audit_event_id(),
            now,
            command,
        )
        .unwrap();
        let crate::runtime_db::transitions::InputMutationExecution::Committed { value, .. } = host
            .runtime_db()
            .transitions_in_scope(&scope)
            .commit_prepared_transition(&admission)
            .unwrap()
        else {
            panic!("original invocation admission must commit once");
        };
        let delivery = value.delivery_receipt.unwrap();
        assert!(host.try_get_loaded_runtime(child_id).await.is_none());
        let handoff = host.inner.bootstrap_handoff_lock.lock().await;
        let monitor_host = host.clone();
        let mut monitor = tokio::spawn(async move {
            monitor_host
                .await_invocation_delivery_terminal_result(
                    child_id,
                    &delivery.delivery_id,
                    &task.id,
                    false,
                )
                .await
        });
        // Activation starts only after a successful identity and pending-evidence read.
        tokio::time::timeout(Duration::from_secs(3), async {
            while host.inner.runtime_recovery_handle.lock().unwrap().is_none() {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .unwrap();
        if saturated {
            let held = saturate_runtime_readers(&host);
            // Ordinary saturation permits memory-first cold takeover.
            // Hold its preparation reader to keep construction pending
            // until the target's deletion fence is durable.
            let preparation = saturate_runtime_preparation_reader(&host);
            drop(handoff);
            tokio::time::sleep(Duration::from_millis(600)).await;
            if monitor.is_finished() {
                let completed = (&mut monitor).await;
                panic!("invocation monitor completed under reader pressure: {completed:?}");
            }
            assert!(!monitor.is_finished());
            assert_eq!(
                host.runtime_db()
                    .reader_pool_stats_for_tests()
                    .checkout_timeouts,
                0,
                "unscoped activation waits instead of exhausting an implicit checkout budget"
            );
            let (deleting_identity, _, _) = host
                .runtime_db()
                .agent_deletions()
                .begin(child_id, identity.revision, "test", false)
                .unwrap();
            host.cache_agent_identity(&deleting_identity).unwrap();
            drop(preparation);
            drop(held);
        } else {
            let (deleting_identity, _, _) = host
                .runtime_db()
                .agent_deletions()
                .begin(child_id, identity.revision, "test", false)
                .unwrap();
            host.cache_agent_identity(&deleting_identity).unwrap();
            drop(handoff);
        }
        let result = tokio::time::timeout(Duration::from_secs(3), monitor)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(result.status, TaskStatus::Cancelled);
        assert!(result.text.contains("target agent was deleted"));
        assert!(host.try_get_loaded_runtime(child_id).await.is_none());
        host.shutdown_runtime_recovery_coordinator().await;
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn blocked_cold_construction_does_not_block_peer_state_projection_or_agent_list() {
    let (_home, host, _task) = source_bound_invocation_fixture();
    let peer_id = "peer-loaded";
    host.create_public_named_agent(peer_id, None, None, None)
        .await
        .unwrap();
    let _peer_runtime = host.get_or_create_agent(peer_id).await.unwrap();

    let (started, constructed) = tokio::sync::oneshot::channel();
    let (release, released) = std::sync::mpsc::channel();
    *host.inner.runtime_constructor_gate.lock().unwrap() = Some((started, released));

    let activation_host = host.clone();
    let activation = tokio::spawn(async move {
        activation_host
            .get_or_create_agent("source-bound-child")
            .await
    });
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), constructed)
            .await
            .unwrap()
            .unwrap(),
        "source-bound-child"
    );

    // While cold construction of `source-bound-child` is blocked, `runtimes.read()`
    // remains uncontended so peer `/state` projections and `/list` complete immediately.
    assert!(host.inner.runtimes.try_read().is_ok());
    let peer_state = tokio::time::timeout(
        Duration::from_secs(2),
        host.operator_agent_state_projection(peer_id, 10, 10),
    )
    .await
    .expect("peer state projection must not stall behind another agent's construction")
    .unwrap();
    assert_eq!(peer_state.agent.agent.id, peer_id);

    let listed = tokio::time::timeout(Duration::from_secs(2), host.list_agent_entries())
        .await
        .expect("agent list must not stall behind another agent's construction")
        .unwrap();
    assert!(listed
        .iter()
        .any(|entry| entry.identity.agent_id == peer_id));

    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(3), activation)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_during_cold_construction_fences_runtime_start_and_allows_clean_recreation() {
    let (_home, host) = test_host();
    let agent_id = "delete-during-cold-construct";
    let created = host
        .create_public_named_agent(agent_id, None, None, None)
        .await
        .unwrap();
    assert_eq!(created.identity.incarnation, 1);

    // Unload the initial runtime so activation enters the cold construction path.
    host.unload_runtime(agent_id).await;
    assert!(host.try_get_loaded_runtime(agent_id).await.is_none());

    let (started, constructed) = tokio::sync::oneshot::channel();
    let (release, released) = std::sync::mpsc::channel();
    *host.inner.runtime_constructor_gate.lock().unwrap() = Some((started, released));

    let activation_host = host.clone();
    let activation =
        tokio::spawn(async move { activation_host.get_or_create_agent(agent_id).await });
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(3), constructed)
            .await
            .unwrap()
            .unwrap(),
        agent_id
    );
    assert!(
        !host.deletion_runtime_absent(agent_id).await,
        "constructing slot must count as runtime-present for deletion phase fences"
    );

    // Launch public deletion while construction is blocked: `begin_public_agent_deletion`
    // transitions the identity to `Deleting` and then waits in `drain_retired_runtime`
    // on the `constructing` slot before advancing deletion cleanup.
    let begin_host = host.clone();
    let mut begin_delete_task = tokio::spawn(async move {
        begin_host
            .begin_public_agent_deletion(agent_id, false, "operator")
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if host
                .agent_identity_record(agent_id)
                .unwrap()
                .unwrap()
                .status
                == AgentRegistryStatus::Deleting
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("identity must enter Deleting while construction is still in flight");
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(
        !begin_delete_task.is_finished(),
        "deletion drain must wait for in-flight construction to exit before returning"
    );

    // Release construction: post-construct short write lock sees Deleting / closed slot,
    // aborts before starting the runtime loop, and unblocks deletion to Deleted.
    release.send(()).unwrap();
    let activation_res = tokio::time::timeout(Duration::from_secs(3), activation)
        .await
        .unwrap()
        .unwrap();
    assert!(
        activation_res.is_err(),
        "constructed runtime must not start or register after identity entered Deleting"
    );
    assert!(host.try_get_loaded_runtime(agent_id).await.is_none());

    let (_deleting_identity, job, _) =
        tokio::time::timeout(Duration::from_secs(3), &mut begin_delete_task)
            .await
            .expect("begin_public_agent_deletion must unblock once constructing slot drains")
            .unwrap()
            .unwrap();
    host.execute_deletion_job(job).await.unwrap();
    assert_eq!(
        host.agent_identity_record(agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );

    // Same-name recreation succeeds cleanly at incarnation 2.
    let recreated = host
        .create_public_named_agent(agent_id, None, None, None)
        .await
        .unwrap();
    assert_eq!(recreated.identity.incarnation, 2);
    assert_eq!(recreated.identity.status, AgentRegistryStatus::Active);
    let _runtime_inc2 = host.get_or_create_agent(agent_id).await.unwrap();
    assert!(host.try_get_loaded_runtime(agent_id).await.is_some());
    host.shutdown().await.unwrap();
}
