async fn seed_observed_startup_owner(host: &RuntimeHost, agent_id: &str) {
    host.create_named_agent(agent_id, None).await.unwrap();
    // `create_named_agent` only bootstraps newly created agents; an
    // existing identity (the default agent in `canonical_test_host`)
    // needs an explicit activation before the fixture can seed state.
    let runtime = match host.try_get_loaded_runtime(agent_id).await {
        Some(runtime) => runtime,
        None => host
            .activate_agent(agent_id, RuntimeActivationReason::AgentLifecycle)
            .await
            .unwrap(),
    };
    crate::runtime::tests::support::persist_timer_creation_for_restart(
        &runtime,
        &startup_timer_fixture(
            &format!("timer-{agent_id}"),
            agent_id,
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
            id: format!("task-{agent_id}"),
            agent_id: agent_id.into(),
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
    host.unload_runtime(agent_id).await;
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_runs_slow_owners_with_bounded_concurrency() {
    let (_home, host) = canonical_test_host();
    for agent_id in ["a-slow", "b-slow", "c-fast"] {
        seed_observed_startup_owner(&host, agent_id).await;
    }
    let host = restart_fixture_host(host).await;
    let a_reached = Arc::new(Notify::new());
    let b_reached = Arc::new(Notify::new());
    let a_release = Arc::new(Notify::new());
    let b_release = Arc::new(Notify::new());
    let observed = Arc::new(Mutex::new(Vec::new()));
    let observation = crate::startup::StartupObservation::with_id("startup-multi".into())
        .with_test_hook(Arc::new({
            let (a_reached, b_reached, a_release, b_release, observed) = (
                a_reached.clone(),
                b_reached.clone(),
                a_release.clone(),
                b_release.clone(),
                observed.clone(),
            );
            move |observation, phase| {
                let (a_reached, b_reached, a_release, b_release, observed) = (
                    a_reached.clone(),
                    b_reached.clone(),
                    a_release.clone(),
                    b_release.clone(),
                    observed.clone(),
                );
                Box::pin(async move {
                    if phase == "runtime.bootstrap.tasks" {
                        let agent_id = observation.agent_id.unwrap();
                        observed
                            .lock()
                            .unwrap()
                            .push((agent_id.clone(), observation.generation));
                        match agent_id.as_str() {
                            "a-slow" => {
                                a_reached.notify_one();
                                a_release.notified().await;
                            }
                            "b-slow" => {
                                b_reached.notify_one();
                                b_release.notified().await;
                            }
                            _ => {}
                        }
                    }
                    Ok(())
                })
            }
        }));
    let recovery = host.recover_startup_observed(&observation);
    tokio::pin!(recovery);
    // #4713: recovery admits obligated candidates with bounded
    // concurrency, so both slow owners reach their bootstrap gate in
    // parallel instead of strictly one after another.
    tokio::select! {
        reached = tokio::time::timeout(Duration::from_secs(30), a_reached.notified()) => reached.unwrap(),
        result = &mut recovery => panic!("returned before first bootstrap gate: {result:?}"),
    }
    assert!(host.try_get_loaded_runtime("a-slow").await.is_some());
    // Both slow owners are admitted without waiting for the first to
    // release, which is exactly the bounded-concurrency contract.
    tokio::time::timeout(Duration::from_secs(30), b_reached.notified())
        .await
        .expect("second slow owner must reach its gate concurrently");
    assert!(host.try_get_loaded_runtime("b-slow").await.is_some());
    a_release.notify_one();
    b_release.notify_one();
    tokio::time::timeout(Duration::from_secs(30), recovery)
        .await
        .unwrap()
        .unwrap();
    let observed = observed.lock().unwrap().clone();
    // All three obligated owners are recovered; concurrency does not
    // reorder recovery, it only overlaps the bootstrap waits.
    let mut recovered = observed
        .iter()
        .map(|(id, _)| id.as_str())
        .collect::<Vec<_>>();
    recovered.sort_unstable();
    assert_eq!(recovered, ["a-slow", "b-slow", "c-fast"]);
    for (agent_id, generation) in observed {
        assert_eq!(
            generation,
            Some(host.inner.runtimes.read().await.agents[&agent_id].generation)
        );
        let task = host
            .agent_storage(&agent_id)
            .unwrap()
            .latest_task_record(&format!("task-{agent_id}"))
            .unwrap()
            .unwrap();
        assert_eq!(task.status, TaskStatus::Interrupted);
    }
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_failure_summary_preserves_pending_candidates_and_error() {
    const CHILD_TEST: &str = "HOLON_STARTUP_SUMMARY_CHILD_TEST";
    let thread = std::thread::current();
    let test_name = thread.name().expect("named libtest thread");
    if std::env::var(CHILD_TEST).as_deref() != Ok(test_name) {
        // Callsite interest is process-global even with a local subscriber.
        // Isolate this log assertion from unrelated startup recovery tests.
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([test_name, "--exact", "--nocapture", "--test-threads=1"])
            .env(CHILD_TEST, test_name)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "isolated {test_name} failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        return;
    }
    use tracing::instrument::WithSubscriber;
    #[derive(Clone)]
    struct Writer(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Writer {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let (_home, host) = canonical_test_host();
    for agent_id in ["a-done", "b-failed", "c-pending"] {
        seed_observed_startup_owner(&host, agent_id).await;
    }
    let host = restart_fixture_host(host).await;
    let output = Arc::new(Mutex::new(Vec::new()));
    let writer = output.clone();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer(move || Writer(writer.clone()))
        .finish();
    let observation = crate::startup::StartupObservation::with_id("startup-failure".into())
        .with_test_hook(Arc::new(|observation, phase| {
            Box::pin(async move {
                if observation.agent_id.as_deref() == Some("b-failed")
                    && phase == "runtime.bootstrap.tasks"
                {
                    return Err(anyhow!("injected bootstrap task failure"));
                }
                Ok(())
            })
        }));
    let error = tokio::time::timeout(
        Duration::from_secs(30),
        host.recover_startup_observed(&observation)
            .with_subscriber(subscriber),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("injected bootstrap task failure"),
        "{error:#}"
    );
    // #4713: obligated recovery admits candidates with bounded
    // concurrency, so all three candidates here are admitted before the
    // injected failure drains the in-flight set. The hard failure still
    // propagates to the caller and stops *new* admission.
    let output = String::from_utf8(output.lock().unwrap().clone()).unwrap();
    let summary = output
        .lines()
        .find(|line| line.contains("startup agent recovery summary"))
        .unwrap_or_else(|| {
            panic!("startup agent recovery summary missing; captured output:\n{output}")
        });
    for field in [
        "startup-failure",
        "candidates=3",
        "failed=1",
        "outcome=\"error\"",
    ] {
        assert!(summary.contains(field), "{summary}");
    }
    let discovery = output
        .lines()
        .find(|line| line.contains("startup recovery candidates discovered"))
        .unwrap_or_else(|| {
            panic!("startup recovery discovery missing; captured output:\n{output}")
        });
    for field in [
        "tasks=3",
        "timers=3",
        "candidates=3",
        "duplicates_removed=3",
    ] {
        assert!(discovery.contains(field), "{discovery}");
    }
    assert!(!output.contains("startup runtime state recovery completed"));
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_activates_active_task_owners_and_waits_for_bootstrap() {
    let (_home, mut host) = canonical_test_host();
    let agent_id = "startup-task-owner";
    host.create_named_agent(agent_id, None).await.unwrap();
    let runtime = host.get_public_agent(agent_id).await.unwrap();
    let storage = host.agent_storage(agent_id).unwrap();
    crate::runtime::tests::support::persist_task_transition(
        &runtime,
        &TaskRecord {
            id: "task-startup-owner".into(),
            agent_id: agent_id.into(),
            kind: crate::types::TaskKind::CommandTask,
            status: TaskStatus::Running,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            parent_message_id: None,
            work_item_id: None,
            summary: Some("startup owner task".into()),
            detail: None,
            recovery: None,
        },
        "startup_original_task_fixture",
    )
    .await
    .unwrap();
    drop(runtime);
    host.unload_runtime(agent_id).await;

    assert!(host.try_get_loaded_runtime(agent_id).await.is_none());
    // Startup recovery runs on a new Host before any runtime activation.
    host = restart_fixture_host(host).await;
    host.recover_orphaned_queue_claims_at_startup()
        .await
        .unwrap();

    let task = storage
        .latest_task_record("task-startup-owner")
        .unwrap()
        .unwrap();
    assert_eq!(task.status, TaskStatus::Interrupted);
    let message_id = format!("message:task-restart:{}", task.id);
    assert!(storage.read_message_by_id(&message_id).unwrap().is_some());
    assert!(
        host.try_get_loaded_runtime(agent_id).await.is_some(),
        "startup owner must remain loaded; state={:?}; events={:?}",
        storage.read_agent(),
        storage.read_recent_events(40),
    );
}

struct QueuedStartupProvider(Arc<std::sync::atomic::AtomicUsize>);

#[async_trait]
impl AgentProvider for QueuedStartupProvider {
    async fn complete_turn(
        &self,
        request: ProviderTurnRequest,
    ) -> anyhow::Result<ProviderTurnResponse> {
        self.0.fetch_add(1, Ordering::SeqCst);
        StubProvider::new("queued input completed")
            .complete_turn(request)
            .await
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_discovers_queued_only_owner_without_new_ingress() {
    let (_home, host) = canonical_test_host();
    let config = host.config().as_ref().clone();
    let agent_id = "startup-queued-only-owner";
    assert_ne!(agent_id, config.default_agent_id);
    host.create_named_agent(agent_id, None).await.unwrap();
    if let Some(runtime) = host.try_get_loaded_runtime(agent_id).await {
        runtime.wait_for_bootstrap().await.unwrap();
        wait_for_agent_inputs_settled(&runtime).await;
    }
    host.unload_runtime(agent_id).await;

    // Persist real admissions without starting a runtime loop, as if the
    // process exited between enqueue commit and the first queue claim.
    let runtime = host.construct_runtime(agent_id, None, None).unwrap();
    let mut message_ids = Vec::new();
    for text in ["first durable input", "second durable input"] {
        let message = MessageEnvelope::new(
            agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text { text: text.into() },
        );
        message_ids.push(message.id.clone());
        runtime.enqueue(message).await.unwrap();
    }
    let storage = runtime.storage();
    let initial_briefs = storage.read_recent_briefs(16).unwrap().len();
    assert_eq!(runtime.agent_state().await.unwrap().pending, 2);
    assert!(host.try_get_loaded_runtime(agent_id).await.is_none());
    assert!(storage.latest_active_task_records(10).unwrap().is_empty());
    assert!(storage
        .active_wait_conditions_for_agent(agent_id)
        .unwrap()
        .is_empty());
    assert!(host
        .runtime_db()
        .timers()
        .active_owner_agent_ids()
        .unwrap()
        .is_empty());
    let execution = host
        .runtime_db()
        .transitions()
        .load_execution_protocol_state_if_initialized(agent_id)
        .unwrap();
    assert!(execution.is_none_or(|state| state.open_attempt().is_none()));
    for message_id in &message_ids {
        assert_eq!(
            host.runtime_db()
                .queue_entries()
                .latest(message_id)
                .unwrap()
                .unwrap()
                .status,
            QueueEntryStatus::Queued
        );
        assert!(host
            .runtime_db()
            .provider_queue_parking(agent_id, message_id)
            .unwrap()
            .is_none());
    }
    drop(runtime);
    drop(host);

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let restarted = RuntimeHost::new_with_provider(
        config.clone(),
        Arc::new(QueuedStartupProvider(calls.clone())),
    )
    .unwrap();
    restarted
        .recover_orphaned_queue_claims_at_startup()
        .await
        .unwrap();
    let runtime = restarted
        .try_get_loaded_runtime(agent_id)
        .await
        .expect("startup must discover durable queued inputs without new ingress");
    wait_for_agent_inputs_settled(&runtime).await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        runtime.storage().read_recent_briefs(16).unwrap().len(),
        initial_briefs + 2
    );
    for message_id in &message_ids {
        assert_eq!(
            restarted
                .runtime_db()
                .queue_entries()
                .latest(message_id)
                .unwrap()
                .unwrap()
                .status,
            QueueEntryStatus::Processed
        );
    }
    assert_eq!(runtime.agent_state().await.unwrap().pending, 0);
    drop(runtime);
    restarted.shutdown().await.unwrap();
    drop(restarted);
    let restarted =
        RuntimeHost::new_with_provider(config, Arc::new(QueuedStartupProvider(calls.clone())))
            .unwrap();
    restarted
        .recover_orphaned_queue_claims_at_startup()
        .await
        .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    restarted.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_queued_only_preserves_lifecycle_and_business_blockers() {
    for boundary in ["stopped", "deleted", "blocked"] {
        let (_home, host) = canonical_test_host();
        let config = host.config().as_ref().clone();
        let agent_id = format!("startup-queued-{boundary}");
        host.create_named_agent(&agent_id, None).await.unwrap();
        if let Some(runtime) = host.try_get_loaded_runtime(&agent_id).await {
            runtime.wait_for_bootstrap().await.unwrap();
            wait_for_agent_inputs_settled(&runtime).await;
        }
        host.unload_runtime(&agent_id).await;
        let runtime = host.construct_runtime(&agent_id, None, None).unwrap();
        let storage = host.agent_storage(&agent_id).unwrap();
        let message = MessageEnvelope::new(
            &agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "durable input before lifecycle change".into(),
            },
        );
        let message_id = message.id.clone();
        runtime.enqueue(message).await.unwrap();
        let mut blocked = WorkItemRecord::new(
            &agent_id,
            "independent business responsibility",
            WorkItemState::Open,
        );
        blocked.blocked_by = Some("independent business gate".into());
        match boundary {
            "stopped" => {
                runtime
                    .control(crate::types::ControlAction::Stop)
                    .await
                    .unwrap();
            }
            "deleted" => {
                let mut identity = host.agent_identity_record(&agent_id).unwrap().unwrap();
                identity.status = AgentRegistryStatus::Deleted;
                identity.deleted_at = Some(Utc::now());
                host.runtime_db()
                    .agent_identities()
                    .upsert(&identity)
                    .unwrap();
            }
            "blocked" => storage.append_work_item(&blocked).unwrap(),
            _ => unreachable!(),
        }
        drop(runtime);
        drop(host);

        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for pass in 0..2 {
            let restarted = RuntimeHost::new_with_provider(
                config.clone(),
                Arc::new(QueuedStartupProvider(calls.clone())),
            )
            .unwrap();
            restarted
                .recover_orphaned_queue_claims_at_startup()
                .await
                .unwrap();
            let loaded = restarted.try_get_loaded_runtime(&agent_id).await;
            if boundary == "blocked" {
                if pass == 0 {
                    let runtime = loaded.expect("queued input must load its active owner");
                    wait_for_agent_inputs_settled(&runtime).await;
                } else {
                    assert!(loaded.is_none(), "settled input must not be replayed");
                }
                let preserved = restarted
                    .runtime_db()
                    .work_items()
                    .latest(&blocked.id)
                    .unwrap()
                    .unwrap();
                assert_eq!(preserved.state, WorkItemState::Open);
                assert_eq!(preserved.blocked_by, blocked.blocked_by);
                assert_eq!(preserved.revision, blocked.revision);
                assert_eq!(calls.load(Ordering::SeqCst), 1);
            } else {
                assert_eq!(calls.load(Ordering::SeqCst), 0, "{boundary}");
                assert!(loaded.is_none(), "{boundary}");
                if boundary == "stopped" {
                    let state = storage.read_agent().unwrap().unwrap();
                    assert_eq!(state.status, AgentStatus::Stopped);
                    assert_eq!(state.pending, 0);
                }
                assert_eq!(
                    restarted
                        .runtime_db()
                        .queue_entries()
                        .latest(&message_id)
                        .unwrap()
                        .unwrap()
                        .status,
                    if boundary == "stopped" {
                        QueueEntryStatus::Aborted
                    } else {
                        QueueEntryStatus::Queued
                    },
                    "{boundary}"
                );
            }
            restarted.shutdown().await.unwrap();
        }
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_replays_interrupted_operator_prompt_while_work_item_waits_external() {
    let (_home, host) = canonical_test_host();
    let config = host.config().as_ref().clone();
    let agent_id = "startup-interrupted-prompt";
    host.create_named_agent(agent_id, None).await.unwrap();
    host.unload_runtime(agent_id).await;
    let storage = host.agent_storage(agent_id).unwrap();
    let mut work_item = WorkItemRecord::new(agent_id, "wait for review", WorkItemState::Open);
    work_item.id = "work-startup-external".into();
    let now = Utc::now();
    let wait = WaitConditionRecord {
        id: "wait-startup-external".into(),
        agent_id: agent_id.into(),
        work_item_id: Some(work_item.id.clone()),
        status: WaitConditionStatus::Active,
        kind: WaitConditionKind::External,
        source: Some("github".into()),
        subject_ref: Some("github:holon-run/holon#2528".into()),
        waiting_for: "review".into(),
        wake_sources: vec![WakeSource::ExternalIngress {
            external_trigger_id: Some("trigger-startup-external".into()),
        }],
        continuation: None,
        created_at: now,
        updated_at: now,
        expires_at: None,
        resolved_at: None,
        cancelled_at: None,
        turn_id: None,
        trigger_message_id: None,
        triggered_at: None,
    };
    let mut state = storage.read_agent().unwrap().unwrap();
    state.current_work_item_id = Some(work_item.id.clone());
    let mut message = MessageEnvelope::new(
        agent_id,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "resume after restart".into(),
        },
    );
    message.id = "msg-startup-interrupted-prompt".into();
    message.turn_id = Some("turn-startup-interrupted-prompt".into());
    // This Fresh identity was already created and unloaded. Seed the
    // interrupted input through one actual write/qualification transaction.
    host.runtime_db()
            .transaction(|tx| {
                let identity =
                    crate::runtime_db::context_inputs::ContextDurableRead::new(tx, agent_id)
                        .scope_facts()?
                        .identity
                        .expect("fixture identity");
                let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
                    agent_id: agent_id.into(),
                    identity_incarnation: identity.incarnation,
                };
                let work_keys = [
                    crate::runtime::resident_work::WorkKey::new(
                        crate::runtime::resident_work::WorkFamily::Work,
                        &work_item.id,
                    ),
                    crate::runtime::resident_work::WorkKey::new(
                        crate::runtime::resident_work::WorkFamily::Wait,
                        &wait.id,
                    ),
                ]
                .into_iter()
                .collect();
                let work_proof = crate::runtime_db::work_snapshot::prepare_work_write_tx(
                    tx, &scope, &work_keys,
                )?;
                assert!(crate::runtime_db::repositories::insert_new_work_item_tx(
                    tx, &work_item,
                )?);
                let writes = crate::runtime_db::repositories::upsert_wait_condition_with_writes_tx(
                    tx, &wait,
                )?;
                assert!(writes.primary_applied);
                assert_eq!(writes.wait_ids, [wait.id.clone()].into_iter().collect());
                let work_execution = crate::domain::execution_protocol::WorkItemExecutionRecord {
                    source_revision: work_item.revision,
                    state: crate::domain::execution_protocol::WorkItemExecutionState::Waiting {
                        generation: work_item.revision.max(1),
                        wait: crate::domain::execution_protocol::WaitReference {
                            wait_id: wait.id.clone(),
                        },
                    },
                };
                let mut protocol =
                    crate::domain::execution_protocol::ExecutionProtocolState::empty(agent_id);
                protocol
                    .work_items
                    .insert(work_item.id.clone(), work_execution.clone());
                crate::runtime_db::transitions::persist_state_tx(tx, &protocol)?;
                let actual = crate::runtime_db::evidence::append_message_tx(tx, &message)?.0;
                crate::runtime_db::repositories::upsert_queue_entry_tx(
                    tx,
                    &QueueEntryRecord {
                        message_id: actual.id.clone(),
                        agent_id: agent_id.into(),
                        priority: actual.priority.clone(),
                        status: QueueEntryStatus::Interrupted,
                        created_at: actual.created_at,
                        updated_at: now,
                    },
                )?;
                state.pending = 1;
                crate::runtime_db::evidence::upsert_agent_state_tx(tx, &state)?;
                crate::runtime_db::input_evidence_snapshot::register_committed_input_evidence_tx(
                    tx,
                    &scope,
                    &[
                        crate::runtime_db::input_evidence_snapshot::CanonicalInputEvidence::Message(
                            actual,
                        ),
                        crate::runtime_db::input_evidence_snapshot::CanonicalInputEvidence::WorkExecution {
                            work_item_id: work_item.id.clone(),
                            record: work_execution,
                        },
                    ],
                )?;
                let limits = host.inner.input_evidence_budget.limits();
                        crate::runtime_db::work_snapshot::register_work_writes_tx(
                    tx,
                    &work_proof,
                    &work_keys,
                    &Default::default(),
                    &state,
                    &crate::runtime_db::work_snapshot::WorkDomainLoadRequest {
                        capture: crate::runtime::resident_work::WorkCaptureRequest::current(),
                        record_limit: usize::try_from(limits.record_limit)?,
                        byte_limit: usize::try_from(
                            limits
                                .history_per_agent_bytes
                                .checked_add(limits.pending_per_agent_bytes)
                                .expect("fixture Work byte limit"),
                        )?,
                    },
                )?;
                Ok(())
            })
            .unwrap();

    assert!(storage.latest_active_task_records(10).unwrap().is_empty());
    assert!(host.try_get_loaded_runtime(agent_id).await.is_none());
    drop(storage);
    drop(host);

    let started = Arc::new(Notify::new());
    let started_wait = started.notified();
    tokio::pin!(started_wait);
    started_wait.as_mut().enable();
    let restarted = RuntimeHost::new_with_provider(
        config,
        Arc::new(BlockingProvider {
            started: started.clone(),
        }),
    )
    .unwrap();
    assert!(restarted
        .recover_orphaned_queue_claims_at_startup()
        .await
        .unwrap()
        .is_empty());
    tokio::time::timeout(Duration::from_secs(5), &mut started_wait)
            .await
            .unwrap_or_else(|error| {
                let storage = restarted.agent_storage(agent_id).unwrap();
                panic!(
                    "startup recovery should replay the interrupted prompt: {error}; state={:?}; events={:?}",
                    storage.read_agent(),
                    storage.read_recent_events(60),
                );
            });

    let runtime = restarted
        .try_get_loaded_runtime(agent_id)
        .await
        .expect("startup recovery should keep the interrupted prompt owner active");
    assert!(runtime
        .storage()
        .read_recent_events(100)
        .unwrap()
        .iter()
        .any(|event| {
            event.kind == "turn_replay_started"
                && event.data["source_turn_id"] == "turn-startup-interrupted-prompt"
        }));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_converges_stopped_task_owner_without_reentry() {
    let (_home, mut host) = canonical_test_host();
    let agent_id = "stopped-task-owner";
    host.create_named_agent(agent_id, None).await.unwrap();
    let runtime = host.get_public_agent(agent_id).await.unwrap();
    let storage = host.agent_storage(agent_id).unwrap();
    crate::runtime::tests::support::persist_task_transition(
        &runtime,
        &TaskRecord {
            id: "task-stopped-owner".into(),
            agent_id: agent_id.into(),
            kind: crate::types::TaskKind::CommandTask,
            status: TaskStatus::Running,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            parent_message_id: None,
            work_item_id: None,
            summary: Some("stopped owner task".into()),
            detail: None,
            recovery: None,
        },
        "startup_original_task_fixture",
    )
    .await
    .unwrap();
    drop(runtime);
    host.unload_runtime(agent_id).await;
    let mut state = storage.read_agent().unwrap().unwrap();
    state.status = AgentStatus::Stopped;
    storage.write_agent_for_fixture(&state).unwrap();

    // Startup recovery runs on a new Host before any runtime activation.
    host = restart_fixture_host(host).await;
    host.recover_orphaned_queue_claims_at_startup()
        .await
        .unwrap();

    let task = storage
        .latest_task_record("task-stopped-owner")
        .unwrap()
        .unwrap();
    assert_eq!(task.status, TaskStatus::Interrupted);
    assert_eq!(
        task.detail
            .as_ref()
            .and_then(|detail| detail["interrupted_reason"].as_str()),
        Some("agent_stopped")
    );
    let result_message_id = task
        .parent_message_id
        .as_deref()
        .expect("agent stop should atomically persist a TaskResult");
    assert_eq!(
        storage
            .read_message_by_id(result_message_id)
            .unwrap()
            .expect("agent stop TaskResult")
            .kind,
        MessageKind::TaskResult
    );
    assert!(storage
        .read_message_by_id("message:task-restart:task-stopped-owner")
        .unwrap()
        .is_none());
}

fn startup_timer_fixture(
    id: &str,
    agent_id: &str,
    status: TimerStatus,
    interval_ms: Option<u64>,
    next_fire_at: Option<chrono::DateTime<Utc>>,
) -> TimerRecord {
    TimerRecord {
        id: id.into(),
        agent_id: agent_id.into(),
        created_at: Utc::now(),
        duration_ms: 60_000,
        interval_ms,
        repeat: interval_ms.is_some(),
        status,
        content: holon_domain::TimerContent::from_legacy_summary(Some(
            "startup timer summary".into(),
        )),
        next_fire_at,
        last_fired_at: None,
        fire_count: 0,
        paused_remaining_ms: None,
        schedule_generation: 0,
        calendar: None,
    }
}

fn assert_startup_timer_tick_count(storage: &AppStorage, timer_id: &str, expected: usize) {
    let ticks = storage
            .read_recent_messages(200)
            .unwrap()
            .iter()
            .filter(|message| {
                message.kind == MessageKind::TimerTick
                    && matches!(&message.origin, MessageOrigin::Timer { timer_id: origin } if origin == timer_id)
            })
            .count();
    assert_eq!(
        ticks, expected,
        "timer {timer_id} should have produced exactly {expected} TimerTick message(s)"
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_activates_timer_only_owner_and_resolves_waiting_timer() {
    let (_home, host) = canonical_test_host();
    let config = host.config().as_ref().clone();
    let agent_id = "startup-timer-owner";
    host.create_named_agent(agent_id, None).await.unwrap();
    if let Some(runtime) = host.try_get_loaded_runtime(agent_id).await {
        runtime.wait_for_bootstrap().await.unwrap();
        wait_for_agent_inputs_settled(&runtime).await;
    }
    host.unload_runtime(agent_id).await;
    // Persist through the runtime APIs without starting a scheduler.
    // Otherwise creating the runnable work item can enqueue a work-queue
    // tick before its wait is registered, defeating the timer-only fixture.
    let runtime = host.construct_runtime(agent_id, None, None).unwrap();
    let storage = host.agent_storage(agent_id).unwrap();
    let work_item =
        Box::pin(runtime.create_work_item("wait for timer".into(), None, None, Vec::new()))
            .await
            .unwrap();
    let now = Utc::now();
    // The timer is created already overdue. Overdue state comes from
    // wall-clock time passing while the agent is unloaded, not from a
    // record rewrite: the timers upsert guard rejects writes whose
    // effective updated_at (next_fire_at) moves backwards.
    crate::runtime::tests::support::persist_timer_creation_for_restart(
        &runtime,
        &startup_timer_fixture(
            "timer-startup-owner-1",
            agent_id,
            TimerStatus::Active,
            None,
            Some(now - chrono::Duration::minutes(30)),
        ),
    )
    .await
    .unwrap();
    // Register the wait through the runtime API so the durable wait
    // condition and its timer wake binding are real, rather than a
    // hand-written condition that skips wake admission state.
    // Execution-protocol Waiting authority for the registered
    // condition is seeded below.
    let registration = runtime
        .register_wait_for(
            agent_id,
            Some(work_item.id.clone()),
            crate::runtime::WaitForWakeKind::Timer,
            Some("timer-startup-owner-1".into()),
            "timer catch-up".into(),
            None,
        )
        .await
        .unwrap();
    // register_wait_for only records execution-protocol Waiting
    // authority when a live execution attempt settles with a Wait
    // outcome. Seed the same protocol state for the registered
    // condition, mirroring what a waiting turn persists, so the
    // recovered TimerTick can claim this work item back into an
    // execution.
    let registered_work_item = host
        .runtime_db()
        .work_items()
        .latest(&work_item.id)
        .unwrap()
        .unwrap();
    drop(runtime);
    assert!(host.try_get_loaded_runtime(agent_id).await.is_none());
    crate::runtime::tests::support::seed_waiting_work_execution_for_unloaded_host(
        &storage,
        &registered_work_item,
        &registration.condition.id,
    );

    // The timer is the only recovery signal: no queue or task candidates exist.
    assert!(storage.latest_queue_entries().unwrap().is_empty());
    assert!(storage.latest_active_task_records(10).unwrap().is_empty());
    assert!(host
        .runtime_db()
        .queue_entries()
        .recovery_candidate_agent_ids()
        .unwrap()
        .is_empty());
    assert!(host
        .runtime_db()
        .tasks()
        .active_owner_agent_ids()
        .unwrap()
        .is_empty());
    assert!(host.try_get_loaded_runtime(agent_id).await.is_none());
    drop(storage);
    drop(host);

    let restarted =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    assert!(restarted
        .recover_orphaned_queue_claims_at_startup()
        .await
        .unwrap()
        .is_empty());

    assert!(
        restarted.try_get_loaded_runtime(agent_id).await.is_some(),
        "startup recovery should activate the timer-only owner; state={:?}; events={:?}",
        restarted.runtime_db().agent_states().latest(agent_id),
        restarted
            .agent_storage(agent_id)
            .unwrap()
            .read_recent_events(30),
    );
    let storage = restarted.agent_storage(agent_id).unwrap();
    let timer = storage
        .latest_timer_record("timer-startup-owner-1")
        .unwrap()
        .unwrap();
    assert_eq!(timer.status, TimerStatus::Completed);
    assert_eq!(timer.fire_count, 1);
    assert_startup_timer_tick_count(&storage, "timer-startup-owner-1", 1);

    let mut resolved = false;
    for _ in 0..100 {
        if storage
            .active_wait_conditions_for_agent(agent_id)
            .unwrap()
            .is_empty()
        {
            resolved = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        resolved,
        "the recovered TimerTick should resolve the waiting timer condition"
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_discovers_timer_only_owner_without_wait_records() {
    let (_home, mut host) = canonical_test_host();
    let agent_id = "startup-timer-no-wait";
    host.create_named_agent(agent_id, None).await.unwrap();
    let storage = host.agent_storage(agent_id).unwrap();
    let overdue = Utc::now() - chrono::Duration::minutes(5);
    crate::runtime::tests::support::persist_timer_creation_for_restart(
        &host
            .try_get_loaded_runtime(agent_id)
            .await
            .expect("original Timer creation owner must be loaded"),
        &startup_timer_fixture(
            "timer-startup-no-wait-1",
            agent_id,
            TimerStatus::Active,
            None,
            Some(overdue),
        ),
    )
    .await
    .unwrap();
    host.unload_runtime(agent_id).await;

    assert!(host.try_get_loaded_runtime(agent_id).await.is_none());
    // Startup recovery runs on a new Host before any runtime activation.
    host = restart_fixture_host(host).await;
    host.recover_orphaned_queue_claims_at_startup()
        .await
        .unwrap();

    assert!(host.try_get_loaded_runtime(agent_id).await.is_some());
    let timer = storage
        .latest_timer_record("timer-startup-no-wait-1")
        .unwrap()
        .unwrap();
    assert_eq!(timer.status, TimerStatus::Completed);
    assert_eq!(timer.fire_count, 1);
    assert_startup_timer_tick_count(&storage, "timer-startup-no-wait-1", 1);
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_activates_wait_recheck_only_owner() {
    let (_home, host) = canonical_test_host();
    let config = host.config().as_ref().clone();
    let agent_id = "startup-wait-recheck-owner";
    host.create_named_agent(agent_id, None).await.unwrap();
    let runtime = host
        .try_get_loaded_runtime(agent_id)
        .await
        .expect("created agent runtime should stay loaded");
    let registration = runtime
        .register_wait_for(
            agent_id,
            None,
            crate::runtime::WaitForWakeKind::OperatorInput,
            None,
            "waiting for operator input".into(),
            Some(0),
        )
        .await
        .unwrap();
    let condition = registration.condition;
    assert!(condition.recheck_at().is_some());
    assert_eq!(
        host.runtime_db()
            .wait_conditions()
            .recheck_owner_agent_ids()
            .unwrap(),
        vec![agent_id.to_string()]
    );
    host.unload_runtime(agent_id).await;
    assert!(host.try_get_loaded_runtime(agent_id).await.is_none());
    drop(host);

    let restarted =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    restarted
        .recover_orphaned_queue_claims_at_startup()
        .await
        .unwrap();

    let runtime = restarted
        .try_get_loaded_runtime(agent_id)
        .await
        .expect("startup recovery should activate the wait-recheck-only owner");
    let expected_message_id = crate::ids::wait_recheck_message_id(
        &condition.id,
        &condition.recheck_at().unwrap().to_rfc3339(),
    );
    let mut recheck_enqueued = false;
    for _ in 0..100 {
        if runtime
            .storage()
            .read_recent_events(100)
            .unwrap()
            .iter()
            .any(|event| {
                event.kind == "wait_condition_recheck_enqueued"
                    && event.data["wait_id"] == condition.id
                    && event.data["message_id"] == expected_message_id
            })
        {
            recheck_enqueued = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        recheck_enqueued,
        "startup recovery should emit the deterministic wait recheck"
    );
    let restarted = restart_fixture_host(restarted).await;
    restarted
        .recover_orphaned_queue_claims_at_startup()
        .await
        .unwrap();
    let recheck_events = runtime
        .storage()
        .read_recent_events(200)
        .unwrap()
        .into_iter()
        .filter(|event| {
            event.kind == "wait_condition_recheck_enqueued"
                && event.data["wait_id"] == condition.id
                && event.data["message_id"] == expected_message_id
        })
        .count();
    assert_eq!(
        recheck_events, 1,
        "repeated startup recovery must not enqueue a duplicate wait recheck"
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_preserves_but_does_not_activate_stopped_wait_recheck_owner() {
    let (_home, host) = canonical_test_host();
    let agent_id = "startup-stopped-wait-recheck";
    host.create_named_agent(agent_id, None).await.unwrap();
    let runtime = host
        .try_get_loaded_runtime(agent_id)
        .await
        .expect("created agent runtime should stay loaded");
    let registration = runtime
        .register_wait_for(
            agent_id,
            None,
            crate::runtime::WaitForWakeKind::OperatorInput,
            None,
            "stopped wait recheck".into(),
            Some(0),
        )
        .await
        .unwrap();
    host.unload_runtime(agent_id).await;
    let storage = host.agent_storage(agent_id).unwrap();
    let mut state = storage.read_agent().unwrap().unwrap();
    state.status = AgentStatus::Stopped;
    storage.write_agent_for_fixture(&state).unwrap();

    let host = restart_fixture_host(host).await;
    host.recover_orphaned_queue_claims_at_startup()
        .await
        .unwrap();

    assert!(host.try_get_loaded_runtime(agent_id).await.is_none());
    let condition = host
        .runtime_db()
        .wait_conditions()
        .latest_for_agent(agent_id)
        .unwrap()
        .into_iter()
        .find(|condition| condition.id == registration.condition.id)
        .unwrap();
    assert_eq!(condition.status, crate::types::WaitConditionStatus::Active);
    assert!(host
        .agent_storage(agent_id)
        .unwrap()
        .read_recent_messages(20)
        .unwrap()
        .iter()
        .all(|message| message.id
            != crate::ids::wait_recheck_message_id(
                &condition.id,
                &condition.recheck_at().unwrap().to_rfc3339(),
            )));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_overdue_repeating_timer_fires_once_and_keeps_cadence() {
    let (_home, mut host) = canonical_test_host();
    let agent_id = "startup-timer-repeating";
    host.create_named_agent(agent_id, None).await.unwrap();
    let storage = host.agent_storage(agent_id).unwrap();
    // Overdue by five hourly periods; recovery must catch up once, not replay all.
    let overdue = Utc::now() - chrono::Duration::hours(5);
    crate::runtime::tests::support::persist_timer_creation_for_restart(
        &host
            .try_get_loaded_runtime(agent_id)
            .await
            .expect("original Timer creation owner must be loaded"),
        &startup_timer_fixture(
            "timer-startup-repeating-1",
            agent_id,
            TimerStatus::Active,
            Some(3_600_000),
            Some(overdue),
        ),
    )
    .await
    .unwrap();
    host.unload_runtime(agent_id).await;

    assert!(host.try_get_loaded_runtime(agent_id).await.is_none());
    // Startup recovery runs on a new Host before any runtime activation.
    host = restart_fixture_host(host).await;
    host.recover_orphaned_queue_claims_at_startup()
        .await
        .unwrap();

    let timer = storage
        .latest_timer_record("timer-startup-repeating-1")
        .unwrap()
        .unwrap();
    assert_eq!(timer.status, TimerStatus::Active);
    assert_eq!(timer.fire_count, 1);
    assert!(timer
        .next_fire_at
        .is_some_and(|next_fire_at| next_fire_at > Utc::now()));
    assert_startup_timer_tick_count(&storage, "timer-startup-repeating-1", 1);
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_keeps_terminal_timer_owner_and_unrelated_agents_unloaded() {
    let (_home, mut host) = canonical_test_host();
    let terminal_agent_id = "startup-timer-terminal";
    let unrelated_agent_id = "startup-agent-no-timer";
    for agent_id in [terminal_agent_id, unrelated_agent_id] {
        host.create_named_agent(agent_id, None).await.unwrap();
        host.unload_runtime(agent_id).await;
    }
    let storage = host.agent_storage(terminal_agent_id).unwrap();
    let future = Utc::now() + chrono::Duration::hours(1);
    host.runtime_db()
        .timers()
        .upsert(&startup_timer_fixture(
            "timer-terminal-completed",
            terminal_agent_id,
            TimerStatus::Completed,
            None,
            None,
        ))
        .unwrap();
    host.runtime_db()
        .timers()
        .upsert(&startup_timer_fixture(
            "timer-terminal-cancelled",
            terminal_agent_id,
            TimerStatus::Cancelled,
            None,
            Some(future),
        ))
        .unwrap();

    // Startup recovery runs on a new Host before any runtime activation.
    host = restart_fixture_host(host).await;
    host.recover_orphaned_queue_claims_at_startup()
        .await
        .unwrap();

    assert!(host
        .try_get_loaded_runtime(terminal_agent_id)
        .await
        .is_none());
    assert!(host
        .try_get_loaded_runtime(unrelated_agent_id)
        .await
        .is_none());
    assert_startup_timer_tick_count(&storage, "timer-terminal-completed", 0);
    assert_startup_timer_tick_count(&storage, "timer-terminal-cancelled", 0);
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_skips_stopped_timer_only_owner() {
    let (_home, mut host) = canonical_test_host();
    let agent_id = "startup-timer-stopped";
    host.create_named_agent(agent_id, None).await.unwrap();
    host.unload_runtime(agent_id).await;
    let storage = host.agent_storage(agent_id).unwrap();
    let mut state = storage.read_agent().unwrap().unwrap();
    state.status = AgentStatus::Stopped;
    storage.write_agent_for_fixture(&state).unwrap();
    let overdue = Utc::now() - chrono::Duration::minutes(15);
    host.runtime_db()
        .timers()
        .upsert(&startup_timer_fixture(
            "timer-startup-stopped-1",
            agent_id,
            TimerStatus::Active,
            None,
            Some(overdue),
        ))
        .unwrap();
    host.runtime_db()
        .queue_entries()
        .upsert(&QueueEntryRecord {
            message_id: "message-startup-stopped-queued-1".into(),
            agent_id: agent_id.into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Queued,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        })
        .unwrap();
    state.pending = 1;
    storage.write_agent_for_fixture(&state).unwrap();

    // Startup recovery runs on a new Host before any runtime activation.
    host = restart_fixture_host(host).await;
    host.recover_orphaned_queue_claims_at_startup()
        .await
        .unwrap();

    assert!(host.try_get_loaded_runtime(agent_id).await.is_none());
    let timer = storage
        .latest_timer_record("timer-startup-stopped-1")
        .unwrap()
        .unwrap();
    assert_eq!(timer.status, TimerStatus::Cancelled);
    assert_eq!(timer.fire_count, 0);
    assert_startup_timer_tick_count(&storage, "timer-startup-stopped-1", 0);
    let queue_entry = host
        .runtime_db()
        .queue_entries()
        .latest_all()
        .unwrap()
        .into_iter()
        .find(|entry| entry.message_id == "message-startup-stopped-queued-1")
        .expect("stopped startup input should remain durable for reconciliation");
    assert_eq!(queue_entry.status, QueueEntryStatus::Aborted);
    let state = storage.read_agent().unwrap().unwrap();
    assert_eq!(state.status, AgentStatus::Stopped);
    assert_eq!(state.pending, 0);
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_activates_timer_and_task_owner_once() {
    let (_home, mut host) = canonical_test_host();
    let agent_id = "startup-timer-and-task";
    host.create_named_agent(agent_id, None).await.unwrap();
    let runtime = host.get_public_agent(agent_id).await.unwrap();
    let storage = host.agent_storage(agent_id).unwrap();
    crate::runtime::tests::support::persist_task_transition(
        &runtime,
        &TaskRecord {
            id: "task-startup-timer-owner".into(),
            agent_id: agent_id.into(),
            kind: crate::types::TaskKind::CommandTask,
            status: TaskStatus::Running,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            parent_message_id: None,
            work_item_id: None,
            summary: Some("startup timer owner task".into()),
            detail: None,
            recovery: None,
        },
        "startup_original_task_fixture",
    )
    .await
    .unwrap();
    drop(runtime);

    let overdue = Utc::now() - chrono::Duration::minutes(10);
    crate::runtime::tests::support::persist_timer_creation_for_restart(
        &host
            .try_get_loaded_runtime(agent_id)
            .await
            .expect("original Timer creation owner must be loaded"),
        &startup_timer_fixture(
            "timer-startup-and-task-1",
            agent_id,
            TimerStatus::Active,
            None,
            Some(overdue),
        ),
    )
    .await
    .unwrap();
    host.unload_runtime(agent_id).await;

    assert!(host.try_get_loaded_runtime(agent_id).await.is_none());
    // Startup recovery runs on a new Host before any runtime activation.
    host = restart_fixture_host(host).await;
    host.recover_orphaned_queue_claims_at_startup()
        .await
        .unwrap();

    let task = storage
        .latest_task_record("task-startup-timer-owner")
        .unwrap()
        .unwrap();
    assert_eq!(task.status, TaskStatus::Interrupted);
    let timer = storage
        .latest_timer_record("timer-startup-and-task-1")
        .unwrap()
        .unwrap();
    assert_eq!(timer.status, TimerStatus::Completed);
    assert_eq!(timer.fire_count, 1);
    assert_startup_timer_tick_count(&storage, "timer-startup-and-task-1", 1);
    assert!(
        host.try_get_loaded_runtime(agent_id).await.is_some(),
        "startup owner must remain loaded; state={:?}; events={:?}",
        storage.read_agent(),
        storage.read_recent_events(40),
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_does_not_refire_persisted_one_shot_timer() {
    let (_home, host) = canonical_test_host();
    let config = host.config().as_ref().clone();
    let agent_id = "startup-timer-once";
    host.create_named_agent(agent_id, None).await.unwrap();
    let storage = host.agent_storage(agent_id).unwrap();
    let overdue = Utc::now() - chrono::Duration::minutes(20);
    crate::runtime::tests::support::persist_timer_creation_for_restart(
        &host
            .try_get_loaded_runtime(agent_id)
            .await
            .expect("original Timer creation owner must be loaded"),
        &startup_timer_fixture(
            "timer-startup-once-1",
            agent_id,
            TimerStatus::Active,
            None,
            Some(overdue),
        ),
    )
    .await
    .unwrap();
    host.unload_runtime(agent_id).await;

    drop(storage);
    drop(host);

    let second_host =
        RuntimeHost::new_with_provider(config.clone(), Arc::new(StubProvider::new("done")))
            .unwrap();
    second_host
        .recover_orphaned_queue_claims_at_startup()
        .await
        .unwrap();
    let storage = second_host.agent_storage(agent_id).unwrap();
    let timer = storage
        .latest_timer_record("timer-startup-once-1")
        .unwrap()
        .unwrap();
    assert_eq!(timer.status, TimerStatus::Completed);
    assert_eq!(timer.fire_count, 1);
    assert_startup_timer_tick_count(&storage, "timer-startup-once-1", 1);
    let tick = storage
            .read_recent_messages(200)
            .unwrap()
            .into_iter()
            .find(|message| {
                message.kind == MessageKind::TimerTick
                    && matches!(&message.origin, MessageOrigin::Timer { timer_id } if timer_id == &timer.id)
            })
            .expect("the recovered timer should have produced a TimerTick");
    let recovery_state = || {
        let db = second_host.runtime_db();
        (
            db.timers().pending_wake(&timer.id).unwrap(),
            storage.latest_queue_entries().unwrap(),
            db.timers().active_owner_agent_ids().unwrap(),
            db.tasks().active_owner_agent_ids().unwrap(),
        )
    };
    // Completed records the fire, not consumption of its durable wake.
    let drained = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let (pending_wake, queue, _, _) = recovery_state();
            if pending_wake.is_none()
                && queue.iter().any(|entry| {
                    entry.message_id == tick.id && entry.status == QueueEntryStatus::Processed
                })
                && queue.iter().all(|entry| {
                    !matches!(
                        entry.status,
                        QueueEntryStatus::Queued
                            | QueueEntryStatus::Dequeued
                            | QueueEntryStatus::Interrupted
                    )
                })
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(
            drained.is_ok(),
            "TimerTick did not drain; (pending_wake, queue, active_timer_owners, active_task_owners)={:?}",
            recovery_state()
        );
    tokio::time::timeout(Duration::from_secs(5), second_host.shutdown())
        .await
        .expect("second host shutdown")
        .unwrap();
    let (pending_wake, queue, timer_owners, task_owners) = recovery_state();
    assert!(
        pending_wake.is_none()
            && queue.iter().any(|entry| {
                entry.message_id == tick.id && entry.status == QueueEntryStatus::Processed
            })
            && queue.iter().all(|entry| {
                !matches!(
                    entry.status,
                    QueueEntryStatus::Queued
                        | QueueEntryStatus::Dequeued
                        | QueueEntryStatus::Interrupted
                )
            })
            && !timer_owners.iter().any(|owner| owner == agent_id)
            && !task_owners.iter().any(|owner| owner == agent_id),
        "before third recovery: pending_wake={pending_wake:?}, queue={queue:?}, \
             active_timer_owners={timer_owners:?}, active_task_owners={task_owners:?}"
    );
    drop(storage);
    drop(second_host);

    let third_host =
        RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    third_host
        .recover_orphaned_queue_claims_at_startup()
        .await
        .unwrap();
    assert!(third_host.try_get_loaded_runtime(agent_id).await.is_none());
    let storage = third_host.agent_storage(agent_id).unwrap();
    let timer = storage
        .latest_timer_record("timer-startup-once-1")
        .unwrap()
        .unwrap();
    assert_eq!(timer.status, TimerStatus::Completed);
    assert_eq!(timer.fire_count, 1);
    assert_startup_timer_tick_count(&storage, "timer-startup-once-1", 1);
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_ignores_interrupted_queue_for_deleted_private_child() {
    let (_home, host) = canonical_test_host();
    let agent_id = "tmp_child_deleted_recovery";
    let now = Utc::now();
    let mut identity = AgentIdentityRecord::new(
        agent_id,
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(host.config().default_agent_id.clone()),
        Some("task-deleted-child".into()),
    );
    identity.status = AgentRegistryStatus::Deleted;
    identity.deleted_at = Some(now);
    host.append_agent_identity(&identity).unwrap();
    host.runtime_db()
        .queue_entries()
        .upsert(&QueueEntryRecord {
            message_id: "msg-deleted-child".into(),
            agent_id: agent_id.into(),
            priority: Priority::Normal,
            status: QueueEntryStatus::Interrupted,
            created_at: now,
            updated_at: now,
        })
        .unwrap();

    assert!(host
        .recover_orphaned_queue_claims_at_startup()
        .await
        .unwrap()
        .is_empty());
    assert!(host.try_get_loaded_runtime(agent_id).await.is_none());
    assert_eq!(
        host.runtime_db()
            .queue_entries()
            .latest("msg-deleted-child")
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Interrupted
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn shutdown_rejects_new_runtime_activation() {
    let (_home, host) = test_host();
    let agent_id = host.config().default_agent_id.clone();

    host.shutdown().await.expect("shutdown");

    match host.get_public_agent(&agent_id).await {
        Err(PublicAgentError::ShuttingDown) => {}
        Err(err) => panic!("expected ShuttingDown, got {err:?}"),
        Ok(_) => panic!("activation should be rejected after shutdown"),
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_recovers_prior_process_claims_and_settles_completed_sources() {
    use crate::runtime_db::{
        evidence::{
            append_message_tx, insert_brief_evidence_tx, insert_delivery_summary_evidence_tx,
            upsert_agent_state_tx,
        },
        migrations::{apply_migration, ensure_migration_table, MIGRATIONS},
        repositories::{upsert_queue_entry_tx, upsert_turn_record_tx},
    };
    // Model a registered agent's abandoned claims before the fixed cutover.
    // Current-schema raw inserts cannot acquire the fixed historical seed.
    let home = tempdir().unwrap();
    write_test_model_config(home.path());
    let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
    config.user_home_dir = Some(home.path().to_path_buf());
    std::fs::create_dir_all(config.runtime_db_path().parent().unwrap()).unwrap();
    let mut connection = rusqlite::Connection::open(config.runtime_db_path()).unwrap();
    ensure_migration_table(&connection).unwrap();
    for migration in MIGRATIONS
        .iter()
        .filter(|migration| migration.version <= 81)
    {
        apply_migration(&mut connection, migration).unwrap();
    }
    let tx = connection.transaction().unwrap();
    let agent_id = "startup-registered-claims".to_string();
    let identity = AgentIdentityRecord::new(
        &agent_id,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    tx.execute(
            "INSERT INTO agent_identities
                (agent_id,kind,visibility,ownership,profile_preset,status,created_at,updated_at,payload_json)
             VALUES (?1,'named','public','self_owned','public_named','active',?2,?2,?3)",
            rusqlite::params![
                agent_id,
                identity.created_at.to_rfc3339(),
                serde_json::to_string(&identity).unwrap()
            ],
        )
        .unwrap();

    let make_message = |id: &str| {
        let mut msg = MessageEnvelope::new(
            &agent_id,
            MessageKind::OperatorPrompt,
            MessageOrigin::Operator {
                actor_id: None,
                actor_display_name: None,
            },
            AuthorityClass::OperatorInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: format!("test {id}"),
            },
        );
        msg.id = id.to_string();
        msg
    };
    let make_queue_entry = |msg: &MessageEnvelope, status: QueueEntryStatus| QueueEntryRecord {
        message_id: msg.id.clone(),
        agent_id: agent_id.clone(),
        priority: msg.priority.clone(),
        status,
        created_at: msg.created_at,
        updated_at: Utc::now(),
    };

    // Orphaned: no activation, no terminal turn
    let msg_a = make_message("msg-orphaned");
    let msg_a = append_message_tx(&tx, &msg_a).unwrap().0;
    upsert_queue_entry_tx(&tx, &make_queue_entry(&msg_a, QueueEntryStatus::Dequeued)).unwrap();

    // A prior-process execution attempt must be interrupted with its claim.
    let msg_b = make_message("msg-activated");
    let msg_b = append_message_tx(&tx, &msg_b).unwrap().0;
    upsert_queue_entry_tx(&tx, &make_queue_entry(&msg_b, QueueEntryStatus::Dequeued)).unwrap();
    let attempt = ExecutionAttempt {
        input_projection: None,
        attempt_id: format!("activation:message:{}", msg_b.id),
        agent_id: agent_id.clone(),
        source_message_id: Some(msg_b.id.clone()),
        source: ExecutionSource {
            identity: ExecutionSourceIdentity::QueueMessage {
                message_id: msg_b.id.clone(),
            },
            generation: msg_b.message_seq.unwrap(),
        },
        binding: ExecutionBinding::AgentLifecycle {
            agent_id: agent_id.clone(),
        },
        provenance: ExecutionProvenance {
            origin: ExecutionOrigin::Operator,
            trust: ExecutionTrust::OperatorInstruction,
            priority: ExecutionPriority::Normal,
            correlation_id: None,
            causation_id: None,
        },
        admitted_fences: AdmittedFences {
            source_revision: msg_b.message_seq.unwrap(),
            work_item_source_revision: None,
            work_item_generation: None,
            rejoin: None,
            agent_control_revision: 1,
            host_registry_revision: 1,
        },
        state: ExecutionAttemptState::Open,
        run_id: Some("prior-process-claim-run".into()),
        turn_id: None,
        recovery_of_attempt_id: None,
        terminal_outcome_id: None,
        admitted_at: Utc::now().to_rfc3339(),
        terminal_at: None,
    };
    let attempt_id = attempt.attempt_id.clone();
    let mut execution = crate::domain::execution_protocol::ExecutionProtocolState::empty(&agent_id);
    execution.attempts.insert(attempt_id.clone(), attempt);
    crate::runtime_db::transitions::persist_state_tx(&tx, &execution)
        .expect("persist execution protocol fixture");

    // A legacy activation without a unified attempt no longer protects a claim.
    let msg_legacy = make_message("msg-legacy-activation");
    let msg_legacy = append_message_tx(&tx, &msg_legacy).unwrap().0;
    upsert_queue_entry_tx(
        &tx,
        &make_queue_entry(&msg_legacy, QueueEntryStatus::Dequeued),
    )
    .unwrap();
    {
        tx.execute(
                    "INSERT INTO scheduler_activations
                       (agent_id, activation_id, authority_id, owner_kind, owner_id,
                        work_item_id, admitted_generation, admission_kind,
                        recovery_for_activation_id, wait_id, wait_generation,
                        lifecycle_state, idempotency_key, payload_json, created_at, updated_at)
                     VALUES (?, ?, '', 'work_item', 'test-work', 'test-work', 0, 'scheduling', NULL, NULL, NULL, 'running', '', '{}', ?, ?)",
                    rusqlite::params![
                        &agent_id,
                        format!("activation:message:{}", msg_legacy.id),
                        Utc::now().timestamp_millis(),
                        Utc::now().timestamp_millis(),
                    ],
                ).expect("insert legacy activation");
    }

    // Has terminal turn: completion evidence settles the stale claim.
    let msg_c = make_message("msg-terminal");
    let msg_c = append_message_tx(&tx, &msg_c).unwrap().0;
    upsert_queue_entry_tx(&tx, &make_queue_entry(&msg_c, QueueEntryStatus::Dequeued)).unwrap();
    let mut turn = crate::types::TurnRecord::new(&agent_id, "turn-terminal", 0);
    turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(&msg_c));
    turn.terminal = Some(crate::types::TurnTerminalSummary {
        kind: crate::types::TurnTerminalKind::Completed,
        reason: None,
        no_brief_reason: None,
        completed_at: Utc::now(),
        duration_ms: 100,
    });
    upsert_turn_record_tx(&tx, &turn).expect("upsert turn");

    // Has a result brief without a terminal turn: should also settle, not replay.
    let msg_result = make_message("msg-result-brief");
    let msg_result = append_message_tx(&tx, &msg_result).unwrap().0;
    upsert_queue_entry_tx(
        &tx,
        &make_queue_entry(&msg_result, QueueEntryStatus::Dequeued),
    )
    .unwrap();
    let result_brief = BriefRecord::new(
        &agent_id,
        BriefKind::Result,
        "completed before restart",
        Some(msg_result.id.clone()),
        None,
    );
    insert_brief_evidence_tx(&tx, &result_brief).unwrap();

    // Has failure evidence: should settle as aborted, not replay.
    let msg_failure = make_message("msg-failure-brief");
    let msg_failure = append_message_tx(&tx, &msg_failure).unwrap().0;
    upsert_queue_entry_tx(
        &tx,
        &make_queue_entry(&msg_failure, QueueEntryStatus::Dequeued),
    )
    .unwrap();
    let failure_brief = BriefRecord::new(
        &agent_id,
        BriefKind::Failure,
        "failed before restart",
        Some(msg_failure.id.clone()),
        None,
    );
    insert_brief_evidence_tx(&tx, &failure_brief).unwrap();

    // Has delivery evidence attached to its trigger turn: should settle, not replay.
    let msg_delivery = make_message("msg-delivery");
    let msg_delivery = append_message_tx(&tx, &msg_delivery).unwrap().0;
    upsert_queue_entry_tx(
        &tx,
        &make_queue_entry(&msg_delivery, QueueEntryStatus::Dequeued),
    )
    .unwrap();
    let mut delivery_turn = crate::types::TurnRecord::new(&agent_id, "turn-delivery", 1);
    delivery_turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(
        &msg_delivery,
    ));
    upsert_turn_record_tx(&tx, &delivery_turn).unwrap();
    let mut delivery = DeliverySummaryRecord::new(
        &agent_id,
        "work-delivery",
        "delivered before restart",
        Some(1),
        None,
    );
    delivery.turn_id = Some(delivery_turn.turn_id);
    insert_delivery_summary_evidence_tx(&tx, &delivery).unwrap();
    // The old process claimed input but had not started a Turn yet.
    let mut prior_state = AgentState::new(&agent_id);
    prior_state.status = AgentStatus::AwakeRunning;
    prior_state.current_run_id = Some("prior-process-claim-run".into());
    prior_state.pending = 7;
    upsert_agent_state_tx(&tx, &prior_state).unwrap();
    tx.commit().unwrap();
    drop(connection);

    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    let runtime_db = host.runtime_db().clone();
    let storage = AppStorage::new_for_agent(
        host.agent_data_dir(&agent_id),
        agent_id.clone(),
        runtime_db.clone(),
    )
    .unwrap();

    // Check the durable startup phase twice without activating a runtime.
    // Once activated, this host cannot re-enter pre-activation recovery.
    let (report, _) = host
        .durable_reconcile_for_fixture_observed()
        .await
        .expect("recovery");
    assert_eq!(report.recovered_queue_agent_ids, vec![agent_id.clone()]);

    let entries = storage.latest_queue_entries().unwrap();
    for entry in &entries {
        match entry.message_id.as_str() {
            "msg-orphaned" | "msg-legacy-activation" => assert_eq!(
                entry.status,
                QueueEntryStatus::Interrupted,
                "orphaned should be recovered"
            ),
            "msg-activated" => assert_eq!(
                entry.status,
                QueueEntryStatus::Interrupted,
                "prior-process attempt and claim should be recovered together"
            ),
            "msg-terminal" | "msg-result-brief" | "msg-delivery" => assert_eq!(
                entry.status,
                QueueEntryStatus::Processed,
                "successful completion evidence should prevent replay"
            ),
            "msg-failure-brief" => assert_eq!(
                entry.status,
                QueueEntryStatus::Aborted,
                "failure completion evidence should prevent replay"
            ),
            _ => {}
        }
    }

    let execution = runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized(&agent_id)
        .unwrap()
        .expect("recovered execution partition");
    assert_eq!(
        execution.attempts[&attempt_id].state,
        ExecutionAttemptState::Interrupted
    );
    let (second_report, _) = host
        .durable_reconcile_for_fixture_observed()
        .await
        .expect("second recovery");
    assert!(second_report.recovered_queue_agent_ids.is_empty());
    assert_eq!(storage.latest_queue_entries().unwrap(), entries);
    assert_eq!(
        runtime_db
            .transitions()
            .load_execution_protocol_state_if_initialized(&agent_id)
            .unwrap()
            .expect("execution partition after second recovery"),
        execution
    );

    let events = storage.read_recent_events(32).unwrap();
    assert!(events.iter().any(|event| {
        event.kind == "orphaned_queue_claim_recovered"
            && event.data["message_id"] == "msg-result-brief"
            && event.data["next_status"] == "processed"
            && event.data["reason"] == "terminal_or_result_completion_evidence"
    }));
    assert!(events.iter().any(|event| {
        event.kind == "orphaned_queue_claim_recovered"
            && event.data["message_id"] == "msg-failure-brief"
            && event.data["next_status"] == "aborted"
            && event.data["reason"] == "terminal_failure_completion_evidence"
    }));
}
#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn host_state_only_commit_preserves_loaded_episode_domain() {
    let (_home, host) = test_host();
    host.create_named_agent("state-only-episodes", None)
        .await
        .unwrap();
    let runtime = host.get_public_agent("state-only-episodes").await.unwrap();
    runtime.wait_for_bootstrap().await.unwrap();
    let owner = host
        .bridge()
        .mutation_owner_for("state-only-episodes", runtime.instance_incarnation())
        .unwrap();
    let before_root = owner.capture().unwrap().unwrap();
    let episodes = before_root.episodes.as_ref().unwrap().clone();
    let mut reservations = host
        .reserve_agent_mutations(&["state-only-episodes".into()])
        .await
        .unwrap();
    let before = host
        .runtime_db()
        .agent_states()
        .latest("state-only-episodes")
        .unwrap()
        .unwrap();
    let mut candidate = before.clone();
    candidate.total_input_tokens += 1;
    let command = crate::runtime_db::transitions::AgentPostureTransitionCommand {
        agent_id: candidate.id.clone(),
        expected_incarnation: Some(runtime.instance_incarnation()),
        agent_state: crate::runtime_db::transitions::AgentStateMutation {
            expected: Some(Box::new(before)),
            record: Box::new(candidate.clone()),
        },
        audit_events: Vec::new(),
        fault: None,
    };
    host.commit_external_agent_states(
        &mut reservations,
        vec![candidate.clone()],
        "fixture-state-only-preserves-episodes".into(),
        || {
            host.runtime_db()
                .transitions()
                .commit_agent_posture(&command)
        },
    )
    .await
    .unwrap();
    drop(reservations);
    let root = owner.capture().unwrap().unwrap();
    assert_eq!(root.state.as_ref(), &candidate);
    assert!(Arc::ptr_eq(root.episodes.as_ref().unwrap(), &episodes));
    assert_eq!(runtime.agent_state().await.unwrap(), candidate);
    runtime
        .preview_prompt(
            "check resident continuity".into(),
            AuthorityClass::OperatorInstruction,
        )
        .await
        .unwrap();
    host.shutdown().await.unwrap();
}

fn commit_cold_control_run_fixture(
    host: &RuntimeHost,
    agent_id: &str,
    command_id: &str,
) -> (
    crate::runtime_db::control_transition::ControlKey,
    crate::runtime_db::control_transition::ControlCancellationTarget,
) {
    use crate::runtime_db::control_transition::*;
    let identity = host
        .runtime_db()
        .agent_identities()
        .latest(agent_id)
        .unwrap()
        .unwrap();
    let mut state = host
        .runtime_db()
        .agent_states()
        .latest(agent_id)
        .unwrap()
        .unwrap_or_else(|| AgentState::new(agent_id));
    state.status = AgentStatus::AwakeRunning;
    state.current_run_id = Some(format!("cold-run:{command_id}"));
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&state)
        .unwrap();
    let key = ControlKey {
        agent_id: agent_id.into(),
        identity_incarnation: identity.incarnation,
        command_id: command_id.into(),
    };
    let target = ControlCancellationTarget {
        obligation_id: format!("cold-cancel:{command_id}"),
        target_kind: ControlCancellationKind::Run,
        target_identity: state.current_run_id.unwrap(),
        target_generation: serde_json::json!({"activation_id":null,"source_message_id":null,"owner_epoch":1,"runtime_lease_id":null}),
        target: serde_json::json!({"reason":"agent_stopped"}),
    };
    let command = prepare_control(ControlPlanInput {
        key: key.clone(),
        invocation: ControlInvocation {
            action: ControlAction::Stop,
            source: ControlSource::DirectApi,
            authority_class: AuthorityClass::OperatorInstruction,
        },
        snapshot: host.runtime_db().load_control_snapshot(&key).unwrap(),
        prepared_at: Utc::now(),
        task_results: Vec::new(),
        healthy_running: None,
        protected_control_attempt: None,
        protected_control_run_id: None,
        cancellation_targets: vec![target.clone()],
        audit_events: Vec::new(),
        index_changes: Vec::new(),
    })
    .unwrap();
    host.runtime_db().commit_control(&command).unwrap();
    (key, target)
}

#[cfg(any(holon_lib_test_shard = "d", holon_lib_test_shard = "core-b"))]
#[tokio::test]
async fn control_startup_recovery_uses_the_real_exclusive_lease_before_activation() {
    use crate::runtime_db::control_transition::ControlObligationState;
    let (_home, host) = test_host();
    // Named-agent creation activates its runtime. Seed the configured
    // default identity directly to model a genuinely cold restart instead.
    let identity = host.ensure_default_agent_identity().unwrap();
    let (key, target) = commit_cold_control_run_fixture(&host, &identity.agent_id, "cold-one");
    let state = host
        .runtime_db()
        .agent_states()
        .latest(&key.agent_id)
        .unwrap();
    assert_eq!(
        host.reconcile_control_obligations_at_startup()
            .await
            .unwrap(),
        1
    );
    let obligation = host
        .runtime_db()
        .control_obligation(&key, &target)
        .unwrap()
        .unwrap();
    assert_eq!(obligation.state, ControlObligationState::Completed);
    assert!(host
        .inner
        .runtime_db_maintenance_lock
        .lock()
        .unwrap()
        .is_some());
    assert!(!host.inner.runtimes.read().await.ever_activated);
    assert!(host.try_get_loaded_runtime(&key.agent_id).await.is_none());
    assert_eq!(
        host.runtime_db()
            .agent_states()
            .latest(&key.agent_id)
            .unwrap(),
        state
    );
    assert_eq!(
        host.reconcile_control_obligations_at_startup()
            .await
            .unwrap(),
        0
    );
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn control_startup_proof_cannot_be_reused_after_activation_and_unload() {
    use crate::runtime_db::control_transition::ControlObligationState;
    let (_home, host) = test_host();
    host.create_named_agent("control-after-activation", None)
        .await
        .unwrap();
    let runtime = host
        .get_public_agent("control-after-activation")
        .await
        .unwrap();
    runtime.wait_for_bootstrap().await.unwrap();
    host.unload_runtime("control-after-activation").await;
    assert!(host
        .try_get_loaded_runtime("control-after-activation")
        .await
        .is_none());
    let (key, target) =
        commit_cold_control_run_fixture(&host, "control-after-activation", "cold-two");
    let error = host
        .reconcile_control_obligations_at_startup()
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("never-activated Host"),
        "{error:#}"
    );
    assert_eq!(
        host.runtime_db()
            .control_obligation(&key, &target)
            .unwrap()
            .unwrap()
            .state,
        ControlObligationState::Pending
    );
    host.shutdown().await.unwrap();
}
