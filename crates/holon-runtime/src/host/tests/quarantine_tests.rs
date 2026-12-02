use super::*;
use crate::{daemon::read_quarantine_report, startup::StartupObservation};

fn reject_constructor(host: &RuntimeHost, agent_id: &str) {
    let incarnation = host.active_agent_identity(agent_id).unwrap().incarnation;
    host.inner.test_constructor_outcomes.lock().unwrap().insert(
        agent_id.to_owned(),
        crate::runtime::AgentConstructorQuarantine {
            agent_id: agent_id.to_owned(),
            incarnation,
        }
        .into(),
    );
}

#[tokio::test]
async fn quarantine_startup_recovery_continues_past_isolated_candidate() {
    let (_home, host) = canonical_test_host();
    for id in ["a-healthy", "b-isolated", "c-healthy"] {
        seed_observed_startup_owner(&host, id).await;
    }
    let host = restart_fixture_host(host).await;
    let observation = StartupObservation::with_id("startup_synthetic_recovery".into());
    host.begin_quarantine_report(&observation).await;
    let before = host
        .agent_storage("b-isolated")
        .unwrap()
        .latest_task_record("task-b-isolated")
        .unwrap();
    reject_constructor(&host, "b-isolated");
    host.recover_startup_observed(&observation).await.unwrap();
    for id in ["a-healthy", "c-healthy"] {
        assert!(host.try_get_loaded_runtime(id).await.is_some(), "{id}");
    }
    assert!(host.try_get_loaded_runtime("b-isolated").await.is_none());
    let after = host
        .agent_storage("b-isolated")
        .unwrap()
        .latest_task_record("task-b-isolated")
        .unwrap();
    assert_eq!(
        before.unwrap().status,
        after.unwrap().status,
        "skipped constructor must not fabricate a task transition"
    );
    let report = serde_json::to_value(read_quarantine_report(host.config().as_ref())).unwrap();
    assert_eq!(report["status"], "available", "{report}");
    assert_eq!(
        report["summary"]["current"]["startup_id"],
        "startup_synthetic_recovery"
    );
    assert_eq!(
        report["summary"]["current"]["entries"][0]["agent_id"],
        "b-isolated"
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn quarantine_default_first_activation_binds_first_and_unknown_failure_aborts_startup() {
    for (isolated, already_isolated) in [(true, false), (true, true), (false, false)] {
        let (_home, host) = canonical_test_host();
        let agent_id = host.config().default_agent_id.clone();
        let previous = StartupObservation::with_id("startup_previous_default".into());
        host.begin_quarantine_report(&previous).await;
        host.publish_quarantine_report().await;
        let host = restart_fixture_host(host).await;
        let observation = StartupObservation::with_id("startup_synthetic_default".into());
        host.begin_quarantine_report(&observation).await;
        host.recover_startup_observed(&observation).await.unwrap();
        assert!(host.try_get_loaded_runtime(&agent_id).await.is_none());
        let bind_observed = Arc::new(AtomicBool::new(false));
        let observation = observation.with_test_hook({
            let bind_observed = bind_observed.clone();
            Arc::new(move |_, phase| {
                if phase == "bind" {
                    bind_observed.store(true, Ordering::SeqCst);
                }
                Box::pin(async { Ok(()) })
            })
        });
        if isolated {
            reject_constructor(&host, &agent_id);
            if already_isolated {
                let error = host.default_runtime().await.err().unwrap();
                assert!(error.downcast_ref::<AgentQuarantined>().is_some());
            }
        } else {
            host.inner.test_constructor_outcomes.lock().unwrap().insert(
                agent_id.clone(),
                anyhow!("synthetic unclassified constructor failure"),
            );
        }
        // #4713 listen-first: the listener binds before default-agent
        // preparation, so binding itself always succeeds.
        let listener = host
            .bind_primary_listener_for_serve(&observation, "127.0.0.1:0")
            .await
            .expect("listen-first bind must not wait for default activation");
        assert!(bind_observed.load(Ordering::SeqCst));
        let default_activation = host
            .prepare_default_runtime_for_serve_observed(&observation)
            .await;
        if isolated {
            default_activation.expect("certified local failure must not abort startup after bind");
            host.publish_quarantine_report().await;
        } else {
            assert!(default_activation
                .err()
                .expect("unclassified failure must abort startup after bind")
                .to_string()
                .contains("unclassified"));
        }
        let report = serde_json::to_value(read_quarantine_report(host.config().as_ref())).unwrap();
        assert_eq!(report["status"], "available", "{report}");
        let entries = report["summary"]["current"]["entries"].as_array().unwrap();
        if isolated {
            assert!(listener.local_addr().unwrap().ip().is_loopback());
            assert_eq!(
                report["summary"]["current"]["startup_id"],
                observation.startup_id
            );
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0]["agent_id"], agent_id);
        } else {
            assert_eq!(
                report["summary"]["current"]["startup_id"],
                previous.startup_id
            );
            assert!(entries.is_empty());
        }
        drop(listener);
        assert!(host.try_get_loaded_runtime(&agent_id).await.is_none());
        host.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn quarantine_retries_only_on_demand_and_serializes_concurrent_requests() {
    let (_home, host) = canonical_test_host();
    let deadline = Duration::from_secs(15);
    let agent_id = host.config().default_agent_id.clone();
    let incarnation = host.active_agent_identity(&agent_id).unwrap().incarnation;
    let demand = RuntimeActivationReason::OperatorControl;
    reject_constructor(&host, &agent_id);
    let error = host.activate_agent(&agent_id, demand).await.err().unwrap();
    assert!(error.downcast_ref::<AgentQuarantined>().is_some());

    reject_constructor(&host, &agent_id);
    let generation = host.inner.runtimes.read().await.next_generation;
    let error = host.activate_agent(&agent_id, demand).await.err().unwrap();
    assert!(error.downcast_ref::<AgentQuarantined>().is_some());
    assert_eq!(host.inner.runtimes.read().await.next_generation, generation);

    // Backdate only the synthetic host admission record, not the storage fixture.
    async fn expire(host: &RuntimeHost, agent_id: &str, incarnation: u64) {
        let mut registry = host.inner.runtimes.write().await;
        let generation = registry.next_generation - 1;
        registry.quarantines.record(
            agent_id,
            incarnation,
            generation,
            crate::daemon::QuarantineStage::StorageConstructor,
            crate::daemon::QuarantineReason::ProjectionChanged,
            tokio::time::Instant::now() - Duration::from_secs(15),
        );
    }
    expire(&host, &agent_id, incarnation).await;
    let error = host
        .activate_agent(&agent_id, RuntimeActivationReason::SchedulerDispatch)
        .await
        .err()
        .unwrap();
    assert!(error.downcast_ref::<AgentQuarantined>().is_some());

    let (first, second) = tokio::time::timeout(deadline, async {
        tokio::join!(
            host.activate_agent(&agent_id, demand),
            host.activate_agent(&agent_id, demand),
        )
    })
    .await
    .expect("concurrent requests did not settle after the synthetic rejection");
    for result in [first, second] {
        assert!(result
            .err()
            .unwrap()
            .downcast_ref::<AgentQuarantined>()
            .is_some());
    }
    assert_eq!(
        host.inner.runtimes.read().await.next_generation,
        generation + 1
    );
    assert!(host.try_get_loaded_runtime(&agent_id).await.is_none());

    expire(&host, &agent_id, incarnation).await;
    tokio::time::timeout(deadline, host.drain_runtime_operations())
        .await
        .expect("previous activation requests did not drain");
    // The default agent bypasses bootstrap readiness. Hold the handoff lock
    // to prevent the admitted retry from reaching construction.
    let handoff = host.inner.bootstrap_handoff_lock.lock().await;
    let activation_host = host.clone();
    let activation_id = agent_id.clone();
    let activation =
        tokio::spawn(async move { activation_host.activate_agent(&activation_id, demand).await });
    wait_for_runtime_operation_admission(&host, 1).await;
    activation.abort();
    assert!(activation.await.err().unwrap().is_cancelled());
    tokio::time::timeout(deadline, host.drain_runtime_operations())
        .await
        .expect("cancelled activation did not drain with the handoff held");
    drop(handoff);
    assert_eq!(
        host.inner.runtimes.read().await.next_generation,
        generation + 1
    );

    let error = host
        .activate_agent_observed_for_incarnation(
            &agent_id,
            RuntimeActivationReason::ExternalIngress,
            None,
            Some(incarnation + 1),
        )
        .await
        .err()
        .unwrap();
    assert!(error.downcast_ref::<RuntimeError>().is_some());
    assert_eq!(
        host.inner.runtimes.read().await.next_generation,
        generation + 1
    );

    let (first, second) = tokio::time::timeout(deadline, async {
        tokio::join!(
            host.activate_agent(&agent_id, demand),
            host.activate_agent(&agent_id, demand),
        )
    })
    .await
    .expect("concurrent requests did not settle after successful construction");
    let first = first.unwrap();
    let second = second.unwrap();
    tokio::time::timeout(deadline, async {
        first.wait_for_bootstrap().await.unwrap();
        second.wait_for_bootstrap().await.unwrap();
    })
    .await
    .expect("installed runtime did not finish bootstrap");
    assert_eq!(
        host.inner.runtimes.read().await.next_generation,
        generation + 2
    );
    assert!(!host.agent_is_quarantined(&agent_id, incarnation).await);
    tokio::time::timeout(deadline, host.shutdown())
        .await
        .expect("host did not shut down")
        .unwrap();
}

fn local_missing_start_hook(
    agent_id: &str,
    incarnation: u64,
) -> Arc<crate::startup::StartupTestHook> {
    let agent_id = agent_id.to_owned();
    Arc::new(move |observation, phase| {
        let agent_id = agent_id.clone();
        Box::pin(async move {
            if phase == "runtime.bootstrap.tasks"
                && observation.agent_id.as_deref() == Some(agent_id.as_str())
            {
                return Err(crate::runtime::AgentLocalMissingStart {
                    agent_id,
                    incarnation,
                }
                .into());
            }
            Ok(())
        })
    })
}

#[tokio::test]
async fn quarantine_startup_recovery_isolates_certified_local_missing_start() {
    let (_home, host) = canonical_test_host();
    for id in ["a-healthy", "b-local-missing", "c-healthy"] {
        seed_observed_startup_owner(&host, id).await;
    }
    let isolated = "b-local-missing";
    let incarnation = host.active_agent_identity(isolated).unwrap().incarnation;
    let host = restart_fixture_host(host).await;
    let observation = StartupObservation::with_id("startup_local_missing_start".into())
        .with_test_hook(local_missing_start_hook(isolated, incarnation));
    host.begin_quarantine_report(&observation).await;
    host.recover_startup_observed(&observation).await.unwrap();
    for id in ["a-healthy", "c-healthy"] {
        assert!(host.try_get_loaded_runtime(id).await.is_some(), "{id}");
    }
    assert!(host.try_get_loaded_runtime(isolated).await.is_none());
    assert!(host.agent_is_quarantined(isolated, incarnation).await);
    let report = serde_json::to_value(read_quarantine_report(host.config().as_ref())).unwrap();
    assert_eq!(
        report["summary"]["current"]["entries"][0]["stage"],
        "startup_recovery"
    );
    assert_eq!(
        report["summary"]["current"]["entries"][0]["reason"],
        "dispatch_memory_missing_start"
    );
    // A non-compliant activation still sees isolation and never retries.
    let generation = host.inner.runtimes.read().await.next_generation;
    let error = host
        .activate_agent(isolated, RuntimeActivationReason::SchedulerDispatch)
        .await
        .err()
        .unwrap();
    assert!(error.downcast_ref::<AgentQuarantined>().is_some());
    assert_eq!(host.inner.runtimes.read().await.next_generation, generation);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn quarantine_default_certified_local_missing_start_can_bind() {
    let (_home, host) = canonical_test_host();
    let agent_id = host.config().default_agent_id.clone();
    let incarnation = host.active_agent_identity(&agent_id).unwrap().incarnation;
    let host = restart_fixture_host(host).await;
    let observation = StartupObservation::with_id("startup_default_local_missing".into())
        .with_test_hook(local_missing_start_hook(&agent_id, incarnation));
    host.begin_quarantine_report(&observation).await;
    let listener = host
        .bind_primary_listener_for_serve(&observation, "127.0.0.1:0")
        .await
        .expect("certified local failure must still bind the daemon");
    assert!(listener.local_addr().unwrap().ip().is_loopback());
    host.prepare_default_runtime_for_serve_observed(&observation)
        .await
        .expect("certified local failure must not abort startup after bind");
    assert!(host.agent_is_quarantined(&agent_id, incarnation).await);
    let report = serde_json::to_value(read_quarantine_report(host.config().as_ref())).unwrap();
    assert_eq!(
        report["summary"]["current"]["entries"][0]["stage"],
        "startup_recovery"
    );
    assert!(host.try_get_loaded_runtime(&agent_id).await.is_none());
    host.shutdown().await.unwrap();
}

// Non-bootstrap mode: no onboarding deadlock exists, so an unclassified
// activation or bootstrap-gate failure still aborts serve startup, now after
// the listen-first bind instead of before it (#4713).
#[tokio::test]
async fn quarantine_default_unclassified_bootstrap_failure_still_aborts_startup_after_bind() {
    let (_home, host) = canonical_test_host();
    let host = restart_fixture_host(host).await;
    let observation = StartupObservation::with_id("startup_default_unclassified".into())
        .with_test_hook(Arc::new(|_, phase| {
            Box::pin(async move {
                if phase == "runtime.bootstrap.tasks" {
                    anyhow::bail!("fixture unclassified bootstrap failure");
                }
                Ok(())
            })
        }));
    host.begin_quarantine_report(&observation).await;
    let listener = host
        .bind_primary_listener_for_serve(&observation, "127.0.0.1:0")
        .await
        .expect("listen-first bind must not wait for the default agent");
    let error = host
        .prepare_default_runtime_for_serve_observed(&observation)
        .await
        .err()
        .expect("unclassified bootstrap failure must abort startup after bind");
    assert!(error.to_string().contains("unclassified"), "{error:#}");
    drop(listener);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn bootstrap_recovered_default_owner_does_not_block_serve_bind() {
    let (_home, host) = canonical_test_host();
    let agent_id = host.config().default_agent_id.clone();
    // Seed durable startup-recovery ownership for the *default* agent, which
    // is the one activation path exempt from the pre-bind readiness gate.
    {
        let runtime = host.default_runtime().await.unwrap();
        crate::runtime::tests::support::persist_timer_creation_for_restart(
            &runtime,
            &startup_timer_fixture(
                "timer-bootstrap-default",
                &agent_id,
                TimerStatus::Active,
                None,
                Some(Utc::now() + chrono::Duration::hours(1)),
            ),
        )
        .await
        .unwrap();
        crate::runtime::tests::support::persist_task_transition(
            &runtime,
            &TaskRecord {
                id: "task-bootstrap-default".into(),
                agent_id: agent_id.clone(),
                kind: TaskKind::CommandTask,
                status: TaskStatus::Running,
                created_at: Utc::now(),
                updated_at: Utc::now(),
                parent_message_id: None,
                work_item_id: None,
                summary: None,
                detail: None,
                recovery: None,
            },
            "startup_original_task_fixture",
        )
        .await
        .unwrap();
        drop(runtime);
        host.unload_runtime(&agent_id).await;
    }
    let host = restart_fixture_host(host).await;
    host.inner
        .bootstrap_provider_active
        .store(true, std::sync::atomic::Ordering::Release);
    let observation = StartupObservation::with_id("startup_bootstrap_recovered_default".into());
    host.begin_quarantine_report(&observation).await;
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        host.recover_startup_observed(&observation),
    )
    .await
    .expect("startup recovery must not wait for bootstrap readiness before serve binds")
    .expect("startup recovery must succeed");
    assert!(
        host.try_get_loaded_runtime(&agent_id).await.is_some(),
        "recovered default owner stays activated while its gate is deferred"
    );
    let listener = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        host.bind_primary_listener_for_serve(&observation, "127.0.0.1:0"),
    )
    .await
    .expect("serve bind must not wait for the deferred default gate")
    .expect("bootstrap serve bind must succeed");
    assert!(listener.local_addr().unwrap().ip().is_loopback());
    // #4713: default-agent preparation runs after the listen-first bind; in
    // bootstrap mode it defers the blocking bootstrap-gate wait, so it must
    // not block either.
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        host.prepare_default_runtime_for_serve_observed(&observation),
    )
    .await
    .expect("default preparation must not wait for the deferred bootstrap gate")
    .expect("bootstrap default preparation must succeed");
    // Onboarding publishes the provider through the now-bound listener.
    host.inner
        .bootstrap_provider_active
        .store(false, std::sync::atomic::Ordering::Release);
    host.inner.bootstrap_ready_notify.notify_waiters();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let runtime = host.try_get_loaded_runtime(&agent_id).await.unwrap();
        runtime.wait_for_bootstrap().await.unwrap();
    })
    .await
    .expect("deferred default gate must resume once a provider is published");
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn bootstrap_default_activation_does_not_block_serve_bind() {
    let (_home, host) = canonical_test_host();
    // Bootstrap mode with a durable Active default agent but no usable
    // provider: the default agent can only be released through onboarding,
    // which needs the HTTP listener bound here. #4713: activation runs after
    // the listen-first bind; only the blocking bootstrap-gate wait is
    // deferred.
    host.inner
        .bootstrap_provider_active
        .store(true, std::sync::atomic::Ordering::Release);
    let observation = StartupObservation::with_id("startup_bootstrap_bind".into());
    host.begin_quarantine_report(&observation).await;

    let listener = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        host.bind_primary_listener_for_serve(&observation, "127.0.0.1:0"),
    )
    .await
    .expect("serve bind must not wait for bootstrap default activation")
    .expect("bootstrap serve bind must succeed");
    assert!(listener.local_addr().unwrap().ip().is_loopback());
    assert!(
        host.bootstrap_mode_active(),
        "binding must not publish a provider by itself"
    );
    // #4713: default activation now runs after the bind and defers the
    // blocking bootstrap-gate wait to the published-provider path.
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        host.prepare_default_runtime_for_serve_observed(&observation),
    )
    .await
    .expect("default activation must not wait for the bootstrap gate after bind")
    .expect("bootstrap default activation must succeed");

    // Publishing a provider through onboarding releases the deferred
    // activation instead of dropping it.
    host.inner
        .bootstrap_provider_active
        .store(false, std::sync::atomic::Ordering::Release);
    host.inner.bootstrap_ready_notify.notify_waiters();
    let agent_id = host.config().default_agent_id.clone();
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if let Some(runtime) = host.try_get_loaded_runtime(&agent_id).await {
                runtime.wait_for_bootstrap().await.unwrap();
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("deferred default activation must resume once a provider is published");
    host.shutdown().await.unwrap();
}

// Bootstrap mode defers only the bootstrap gate. Activation and construction
// failures still abort serve startup after the listen-first bind, so a
// broken default agent never silently serves (#4713).
#[tokio::test]
async fn bootstrap_mode_activation_failure_still_aborts_startup_after_bind() {
    let (_home, host) = canonical_test_host();
    host.inner
        .bootstrap_provider_active
        .store(true, std::sync::atomic::Ordering::Release);
    let agent_id = host.config().default_agent_id.clone();
    host.inner.test_constructor_outcomes.lock().unwrap().insert(
        agent_id,
        anyhow!("synthetic unclassified constructor failure"),
    );
    let observation = StartupObservation::with_id("startup_bootstrap_activation_failure".into());
    host.begin_quarantine_report(&observation).await;
    let listener = host
        .bind_primary_listener_for_serve(&observation, "127.0.0.1:0")
        .await
        .expect("listen-first bind must not wait for the default agent");
    let error = host
        .prepare_default_runtime_for_serve_observed(&observation)
        .await
        .err()
        .expect("bootstrap mode must still abort startup on an activation failure");
    assert!(error.to_string().contains("unclassified"), "{error:#}");
    drop(listener);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn offline_canonical_sqlite_edits_without_refreeze_activate_without_quarantine_and_run_followup_turn(
) {
    use crate::types::WorkItemPlanStatus;

    let (_home, host) = canonical_test_host();
    let config = host.config().as_ref().clone();
    let agent_id = config.default_agent_id.clone();

    let runtime = host.default_runtime().await.unwrap();
    let mut first_prompt = MessageEnvelope::new(
        agent_id.clone(),
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("operator-4707".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "turn before offline sqlite edit".into(),
        },
    );
    first_prompt.id = "msg-4707-turn-1".into();
    runtime.enqueue(first_prompt).await.unwrap();
    wait_for_agent_inputs_settled(&runtime).await;

    let work = runtime
        .create_work_item(
            "initial work objective".into(),
            Some(WorkItemPlanStatus::Ready),
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    let timer = runtime
        .schedule_timer(3_600_000, None, Some("initial timer instruction".into()))
        .await
        .unwrap();
    let turns = runtime.storage().read_recent_turns(1).unwrap();
    assert_eq!(turns.len(), 1);
    let first_turn_id = turns[0].turn_id.clone();

    drop(runtime);
    host.shutdown().await.unwrap();
    drop(host);

    // Offline canonical SQLite edits without running any refreeze helper.
    let db_path = config.runtime_db_path();
    {
        let connection = rusqlite::Connection::open(&db_path).unwrap();
        assert_eq!(
            connection
                .execute(
                    "UPDATE turn_records
                     SET payload_json = json_set(payload_json, '$.terminal.reason', 'offline-turn-edit')
                     WHERE turn_id = ?1",
                    [&first_turn_id],
                )
                .unwrap(),
            1
        );
        assert_eq!(
            connection
                .execute(
                    "UPDATE work_items
                     SET objective = 'offline-edited-work-objective',
                         payload_json = json_set(payload_json, '$.objective', 'offline-edited-work-objective')
                     WHERE work_item_id = ?1",
                    [&work.id],
                )
                .unwrap(),
            1
        );
        assert_eq!(
            connection
                .execute(
                    "UPDATE timers
                     SET summary = 'offline-edited-timer',
                         payload_json = json_set(payload_json, '$.instruction', 'offline-edited-timer')
                     WHERE timer_id = ?1",
                    [&timer.id],
                )
                .unwrap(),
            1
        );
    }

    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    let incarnation = host.active_agent_identity(&agent_id).unwrap().incarnation;
    let observation = StartupObservation::with_id("startup_4707_offline_edit".into());
    host.begin_quarantine_report(&observation).await;
    host.recover_startup_observed(&observation).await.unwrap();
    let runtime = host.default_runtime().await.unwrap();
    host.publish_quarantine_report().await;

    assert!(!host.agent_is_quarantined(&agent_id, incarnation).await);
    let report = serde_json::to_value(read_quarantine_report(host.config().as_ref())).unwrap();
    assert!(report["summary"]["current"]["entries"]
        .as_array()
        .unwrap()
        .is_empty());

    let built = runtime
        .preview_prompt(
            "inspect post-edit context".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();
    assert!(!built.context_sections.is_empty());
    assert_eq!(
        runtime
            .latest_work_item(&work.id)
            .await
            .unwrap()
            .unwrap()
            .objective,
        "offline-edited-work-objective"
    );
    assert_eq!(
        runtime
            .latest_timer(&timer.id)
            .await
            .unwrap()
            .unwrap()
            .content
            .instruction
            .as_deref(),
        Some("offline-edited-timer")
    );

    let mut second_prompt = MessageEnvelope::new(
        agent_id,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("operator-4707".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "followup turn after offline sqlite edit".into(),
        },
    );
    second_prompt.id = "msg-4707-turn-2".into();
    runtime.enqueue(second_prompt).await.unwrap();
    wait_for_agent_inputs_settled(&runtime).await;
    assert_eq!(
        runtime
            .runtime_db()
            .queue_entries()
            .latest("msg-4707-turn-2")
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Processed
    );

    let updated_work = runtime
        .update_work_item_fields(
            work.id.clone(),
            Some("post-restart-work-objective".into()),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(updated_work.objective, "post-restart-work-objective");

    drop(runtime);
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn concurrent_work_and_scheduling_canonical_drift_reloads_and_retries_without_aborting() {
    use crate::types::WorkItemPlanStatus;

    let (_home, host) = canonical_test_host();
    let runtime = host.default_runtime().await.unwrap();
    let work = runtime
        .create_work_item(
            "warm work objective".into(),
            Some(WorkItemPlanStatus::Ready),
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    let timer = runtime
        .schedule_timer(3_600_000, None, Some("warm timer instruction".into()))
        .await
        .unwrap();

    // Mutate canonical SQLite rows behind the warm resident Work and Scheduling domains
    // without publishing a new Work observation or refreshing `scheduling_domain_records`.
    runtime
        .runtime_db()
        .transaction(|tx| {
            assert_eq!(
                tx.execute(
                    "UPDATE work_items
                     SET blocked_by = 'concurrent-canonical-blocker',
                         payload_json = json_set(payload_json, '$.blocked_by', 'concurrent-canonical-blocker')
                     WHERE work_item_id = ?1",
                    [&work.id],
                )?,
                1
            );
            assert_eq!(
                tx.execute(
                    "UPDATE timers
                     SET summary = 'concurrent-canonical-timer',
                         payload_json = json_set(payload_json, '$.instruction', 'concurrent-canonical-timer')
                     WHERE timer_id = ?1",
                    [&timer.id],
                )?,
                1
            );
            Ok(())
        })
        .unwrap();

    let updated_work = runtime
        .update_work_item_fields(
            work.id.clone(),
            Some("retried-work-objective".into()),
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(updated_work.objective, "retried-work-objective");
    assert_eq!(
        updated_work.blocked_by.as_deref(),
        Some("concurrent-canonical-blocker"),
        "Work reload-and-retry must preserve concurrent canonical fields"
    );

    let cancelled_timer = runtime.cancel_timer(&timer.id).await.unwrap();
    assert_eq!(cancelled_timer.status, TimerStatus::Cancelled);
    assert_eq!(
        cancelled_timer.content.instruction.as_deref(),
        Some("concurrent-canonical-timer"),
        "Scheduling reload-and-retry must preserve concurrent canonical fields"
    );

    drop(runtime);
    host.shutdown().await.unwrap();
}
