fn seed_startup_consumed_result_attempt(host: &RuntimeHost, agent_id: &str) -> (String, String) {
    use crate::domain::execution_protocol::{
        ExecutionProtocolState, RejoinFence, WorkItemExecutionRecord, WorkItemExecutionState,
    };
    use crate::runtime::resident_input_evidence::InputEvidenceScope;
    use crate::runtime_db::{
        evidence::{append_message_tx, upsert_agent_state_tx},
        input_evidence_snapshot::{register_committed_input_evidence_tx, CanonicalInputEvidence},
        repositories::{committed_turn_record_tx, upsert_turn_record_tx},
        transitions::authority_fences_tx,
    };

    use crate::types::TurnRecord;

    // Every caller has unloaded this Fresh namespace. The consumed source
    // has canonical evidence and an actual started Turn, but no queue row.
    let storage = host.agent_storage(agent_id).unwrap();
    let mut work_item =
        WorkItemRecord::new(agent_id, "resume interrupted work", WorkItemState::Open);
    work_item.plan_status = crate::types::WorkItemPlanStatus::Ready;
    let mut agent = storage.read_agent().unwrap().unwrap();
    agent.current_work_item_id = Some(work_item.id.clone());
    let task_id = format!("task-consumed-{agent_id}");
    let message_id = format!("result-consumed-{agent_id}");
    let attempt_id = format!("activation:message:{message_id}");
    let turn_id = format!("turn-consumed-{agent_id}");
    let run_id = format!("run-consumed-{agent_id}");
    let rejoin = RejoinFence {
        obligation_id: task_id.clone(),
        generation: 1,
        source: crate::domain::execution_protocol::TaskRejoinSource::ParentTurn {
            parent_turn_id: format!("parent-{agent_id}"),
        },
    };
    let task = TaskRecord {
        id: task_id.clone(),
        agent_id: agent_id.into(),
        kind: crate::types::TaskKind::CommandTask,
        status: TaskStatus::Completed,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: Some(message_id.clone()),
        work_item_id: Some(work_item.id.clone()),
        summary: Some("consumed result".into()),
        detail: Some(serde_json::json!({
            "terminal_reentry": false,
            "rejoin_obligation_id": rejoin.obligation_id,
            "rejoin_generation": rejoin.generation,
            "parent_turn_id": rejoin.source.parent_turn_id().unwrap(),
        })),
        recovery: None,
    };
    host.runtime_db().tasks().upsert(&task).unwrap();
    let mut source = MessageEnvelope::new(
        agent_id,
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: task_id.clone(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "consumed task result".into(),
        },
    )
    .with_admission(
        crate::types::MessageDeliverySurface::TaskRejoin,
        crate::types::AdmissionContext::RuntimeOwned,
    );
    source.id = message_id.clone();
    source.task_id = Some(task_id.clone());
    source.work_item_id = Some(work_item.id.clone());
    source.turn_id = Some(turn_id.clone());
    source.metadata = Some(serde_json::json!({
        "task_id": task.id,
        "task_kind": task.kind,
        "task_status": "completed",
        "task_summary": task.summary,
        "task_detail": task.detail,
        "task_recovery": task.recovery,
        "work_item_id": work_item.id,
    }));
    host.runtime_db()
        .transaction(|tx| {
            let identity: AgentIdentityRecord = serde_json::from_str(&tx.query_row(
                "SELECT payload_json FROM agent_identities WHERE agent_id=?1",
                [agent_id],
                |row| row.get::<_, String>(0),
            )?)?;
            let scope = InputEvidenceScope {
                agent_id: agent_id.into(),
                identity_incarnation: identity.incarnation,
            };
            let work_keys = [crate::runtime::resident_work::WorkKey::new(
                crate::runtime::resident_work::WorkFamily::Work,
                &work_item.id,
            )]
            .into_iter()
            .collect();
            let work_proof =
                crate::runtime_db::work_snapshot::prepare_work_write_tx(tx, &scope, &work_keys)?;
            assert!(crate::runtime_db::repositories::insert_new_work_item_tx(
                tx, &work_item,
            )?);
            let actual_source = append_message_tx(tx, &source)?.0;
            let source_generation = actual_source
                .message_seq
                .expect("canonical TaskResult has an actual sequence");
            let authority = authority_fences_tx(tx, agent_id)?;
            agent.turn_index = agent.turn_index.saturating_add(1);
            upsert_agent_state_tx(tx, &agent)?;
            let mut turn = TurnRecord::new(agent_id, &turn_id, agent.turn_index);
            turn.run_id = Some(run_id.clone());
            turn.current_work_item_id = Some(work_item.id.clone());
            turn.owner = Some(crate::types::TurnOwner::WorkItem {
                work_item_id: work_item.id.clone(),
            });
            turn.trigger = Some(crate::types::TurnTriggerSummary::from_message(
                &actual_source,
            ));
            turn.input_message_ids = vec![actual_source.id.clone()];
            upsert_turn_record_tx(tx, &turn)?;
            let actual_turn = committed_turn_record_tx(tx, agent_id, &turn_id)?.record;
            let mut execution = ExecutionProtocolState::empty(agent_id);
            execution.work_items.insert(
                work_item.id.clone(),
                WorkItemExecutionRecord {
                    source_revision: work_item.revision,
                    state: WorkItemExecutionState::Runnable {
                        generation: 1,
                        recovery_ref: None,
                    },
                },
            );
            execution.attempts.insert(
                attempt_id.clone(),
                ExecutionAttempt {
                    input_projection: None,
                    attempt_id: attempt_id.clone(),
                    agent_id: agent_id.into(),
                    source_message_id: Some(actual_source.id.clone()),
                    source: ExecutionSource {
                        identity: ExecutionSourceIdentity::TaskResult {
                            task_id: task_id.clone(),
                            result_message_id: actual_source.id.clone(),
                        },
                        generation: source_generation,
                    },
                    binding: ExecutionBinding::WorkItem {
                        work_item_id: work_item.id.clone(),
                    },
                    provenance: ExecutionProvenance {
                        origin: ExecutionOrigin::Task,
                        trust: ExecutionTrust::RuntimeInstruction,
                        priority: ExecutionPriority::Normal,
                        correlation_id: None,
                        causation_id: None,
                    },
                    admitted_fences: AdmittedFences {
                        source_revision: source_generation,
                        work_item_source_revision: Some(work_item.revision),
                        work_item_generation: Some(1),
                        rejoin: Some(rejoin.clone()),
                        agent_control_revision: authority.agent_control_revision,
                        host_registry_revision: authority.host_registry_revision,
                    },
                    state: ExecutionAttemptState::Open,
                    run_id: Some(run_id.clone()),
                    turn_id: Some(turn_id.clone()),
                    recovery_of_attempt_id: None,
                    terminal_outcome_id: None,
                    admitted_at: Utc::now().to_rfc3339(),
                    terminal_at: None,
                },
            );
            crate::runtime_db::transitions::persist_state_tx(tx, &execution)?;
            let actual_execution =
                crate::runtime_db::transitions::execution_protocol_repository::load_state_tx(
                    tx, agent_id,
                )?;
            register_committed_input_evidence_tx(
                tx,
                &scope,
                &[
                    CanonicalInputEvidence::Message(actual_source),
                    CanonicalInputEvidence::Turn(actual_turn),
                    CanonicalInputEvidence::Attempt(actual_execution.attempts[&attempt_id].clone()),
                    CanonicalInputEvidence::WorkExecution {
                        work_item_id: work_item.id.clone(),
                        record: actual_execution.work_items[&work_item.id].clone(),
                    },
                ],
            )?;
            let limits = host.inner.input_evidence_budget.limits();
            crate::runtime_db::work_snapshot::register_work_writes_tx(
                tx,
                &work_proof,
                &work_keys,
                &Default::default(),
                &agent,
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
    (work_item.id, attempt_id)
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn unloaded_waiting_execution_fixture_has_exact_fresh_input_qualification() {
    use crate::runtime::resident_input_evidence::{
        InputEvidenceFamily as Family, InputEvidenceKey as Key, InputEvidenceScope,
        PreparedInputEvidence,
    };
    use crate::runtime_db::input_evidence_snapshot::{
        load_input_evidence_snapshot_tx, InputEvidenceBootstrapSnapshot, InputEvidenceLoadRequest,
    };

    let (_home, host) = canonical_test_host();
    let agent_id = "startup-qualified-wait-fixture";
    host.create_named_agent(agent_id, None).await.unwrap();
    host.unload_runtime(agent_id).await;
    assert!(host.try_get_loaded_runtime(agent_id).await.is_none());
    let storage = host.agent_storage(agent_id).unwrap();
    let work = WorkItemRecord::new(agent_id, "waiting fixture", WorkItemState::Open);
    storage.append_work_item(&work).unwrap();
    let scope = InputEvidenceScope {
        agent_id: agent_id.into(),
        identity_incarnation: host
            .runtime_db()
            .agent_identities()
            .latest(agent_id)
            .unwrap()
            .unwrap()
            .incarnation,
    };
    let key = Key::new(Family::WorkExecution, &work.id);
    let request = InputEvidenceLoadRequest {
        query: None,
        windows: Vec::new(),
        mandatory_roots: [key.clone()].into_iter().collect(),
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        record_limit: 64,
        byte_limit: 64 * 1024,
    };
    // A plain storage fixture is not qualification for a Fresh identity.
    crate::runtime::tests::support::seed_waiting_work_execution(
        &storage,
        &work,
        "wait-qualified-fixture",
    );
    assert!(host
        .runtime_db()
        .transaction(|tx| load_input_evidence_snapshot_tx(tx, &scope, &request))
        .is_err());
    crate::runtime::tests::support::seed_waiting_work_execution_for_unloaded_host(
        &storage,
        &work,
        "wait-qualified-fixture",
    );
    let InputEvidenceBootstrapSnapshot::Current(snapshot) = host
        .runtime_db()
        .transaction(|tx| load_input_evidence_snapshot_tx(tx, &scope, &request))
        .unwrap()
    else {
        panic!("unloaded fixture namespace should remain current")
    };
    let captured = snapshot.resident.capture().unwrap();
    let record = captured.lookup(&key).unwrap().unwrap();
    let PreparedInputEvidence::WorkExecution { record, .. } = &record.record else {
        panic!("fixture should contain an exact WorkExecution")
    };
    assert!(matches!(
        &record.state,
        crate::domain::execution_protocol::WorkItemExecutionState::Waiting { wait, .. }
            if wait.wait_id == "wait-qualified-fixture"
    ));
    assert!(storage.latest_queue_entries().unwrap().is_empty());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn unloaded_consumed_result_fixture_has_canonical_source_and_started_turn() {
    use crate::runtime::resident_input_evidence::{
        InputEvidenceFamily as Family, InputEvidenceKey as Key, InputEvidenceScope,
        PreparedInputEvidence,
    };
    use crate::runtime_db::input_evidence_snapshot::{
        load_input_evidence_snapshot_tx, InputEvidenceBootstrapSnapshot, InputEvidenceLoadRequest,
    };

    let (_home, host) = canonical_test_host();
    let agent_id = "startup-qualified-consumed-fixture";
    host.create_named_agent(agent_id, None).await.unwrap();
    host.unload_runtime(agent_id).await;
    assert!(host.try_get_loaded_runtime(agent_id).await.is_none());
    let (work_id, attempt_id) = seed_startup_consumed_result_attempt(&host, agent_id);
    let scope = InputEvidenceScope {
        agent_id: agent_id.into(),
        identity_incarnation: host
            .runtime_db()
            .agent_identities()
            .latest(agent_id)
            .unwrap()
            .unwrap()
            .incarnation,
    };
    let request = InputEvidenceLoadRequest {
        query: None,
        windows: Vec::new(),
        mandatory_roots: [Key::new(Family::WorkExecution, &work_id)]
            .into_iter()
            .collect(),
        selected_completion_brief_ids: Default::default(),
        interrupted_sources: Default::default(),
        record_limit: 64,
        byte_limit: 64 * 1024,
    };
    let InputEvidenceBootstrapSnapshot::Current(snapshot) = host
        .runtime_db()
        .transaction(|tx| load_input_evidence_snapshot_tx(tx, &scope, &request))
        .unwrap()
    else {
        panic!("unloaded consumed fixture should remain current")
    };
    let captured = snapshot.resident.capture().unwrap();
    let attempt = captured
        .lookup(&Key::new(Family::Attempt, &attempt_id))
        .unwrap()
        .unwrap();
    let PreparedInputEvidence::Attempt(attempt) = &attempt.record else {
        panic!("fixture should capture its actual Attempt")
    };
    let source_id = attempt.source_message_id.as_deref().unwrap();
    let source = captured
        .lookup(&Key::new(Family::Message, source_id))
        .unwrap()
        .unwrap();
    let PreparedInputEvidence::Message(source) = &source.record else {
        panic!("fixture should capture its actual TaskResult")
    };
    assert_eq!(source.kind, MessageKind::TaskResult);
    assert_eq!(source.message_seq, Some(attempt.source.generation));
    assert_eq!(
        source.message_seq,
        Some(attempt.admitted_fences.source_revision)
    );
    assert_eq!(
        captured
            .message_turn_keys
            .get(source_id)
            .unwrap()
            .as_deref(),
        attempt.turn_id.as_deref()
    );
    let turn = captured
        .lookup(&Key::new(Family::Turn, attempt.turn_id.as_deref().unwrap()))
        .unwrap()
        .unwrap();
    let PreparedInputEvidence::Turn(turn) = &turn.record else {
        panic!("fixture should capture its actual started Turn")
    };
    assert_eq!(turn.run_id, attempt.run_id);
    assert_eq!(turn.input_message_ids, vec![source_id.to_string()]);
    assert_eq!(
        captured.execution.source(source_id).unwrap().attempts.len(),
        1
    );
    assert!(host
        .runtime_db()
        .queue_entries()
        .latest_all()
        .unwrap()
        .is_empty());
}

fn seed_stopped_startup_cleanup(host: &RuntimeHost) -> (AgentState, String, String, String) {
    let agent_id = host.config().default_agent_id.clone();
    let mut state = AgentState::new(&agent_id);
    state.status = AgentStatus::Stopped;
    state.pending = 1;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&state)
        .unwrap();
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
            text: "stopped startup queue".into(),
        },
    );
    host.runtime_db().messages().upsert(&message).unwrap();
    host.runtime_db()
        .queue_entries()
        .upsert(&QueueEntryRecord {
            message_id: message.id.clone(),
            agent_id: agent_id.clone(),
            priority: message.priority,
            status: QueueEntryStatus::Queued,
            created_at: message.created_at,
            updated_at: message.created_at,
        })
        .unwrap();
    let timer_id = "stopped-startup-timer".to_string();
    host.runtime_db()
        .timers()
        .upsert(&startup_timer_fixture(
            &timer_id,
            &agent_id,
            TimerStatus::Active,
            None,
            Some(Utc::now() + chrono::Duration::hours(1)),
        ))
        .unwrap();
    let wait_id = "stopped-startup-wait".to_string();
    let now = Utc::now();
    host.runtime_db()
        .wait_conditions()
        .upsert(&WaitConditionRecord {
            id: wait_id.clone(),
            agent_id,
            work_item_id: None,
            status: WaitConditionStatus::Active,
            kind: WaitConditionKind::Timer,
            source: Some("timer".into()),
            subject_ref: Some(timer_id.clone()),
            waiting_for: "timer".into(),
            wake_sources: vec![WakeSource::Timer { wake_at: now }],
            continuation: None,
            created_at: now,
            updated_at: now,
            expires_at: None,
            resolved_at: None,
            cancelled_at: None,
            turn_id: None,
            trigger_message_id: None,
            triggered_at: None,
        })
        .unwrap();
    let created_at = crate::runtime_db::migrations::timestamp(now);
    host.runtime_db().transaction(|tx| {
            tx.execute(
                "INSERT INTO timer_wakes (timer_id, message_id, fire_count, status, created_at, updated_at)
                 VALUES (?1, ?2, 1, 'pending', ?3, ?3)",
                rusqlite::params![timer_id, "stopped-startup-wake", created_at],
            )?;
            Ok(())
        }).unwrap();
    (state, message.id, timer_id, wait_id)
}

fn assert_stopped_startup_cleanup(
    host: &RuntimeHost,
    original: &AgentState,
    message_id: &str,
    timer_id: &str,
    wait_id: &str,
    applied: bool,
) {
    let mut expected = original.clone();
    if applied {
        expected.pending = 0;
    }
    assert_eq!(
        host.runtime_db()
            .agent_states()
            .latest(&original.id)
            .unwrap(),
        Some(expected)
    );
    assert_eq!(
        host.runtime_db()
            .queue_entries()
            .latest(message_id)
            .unwrap()
            .unwrap()
            .status,
        if applied {
            QueueEntryStatus::Aborted
        } else {
            QueueEntryStatus::Queued
        }
    );
    assert_eq!(
        host.runtime_db()
            .timers()
            .latest(timer_id)
            .unwrap()
            .unwrap()
            .status,
        if applied {
            TimerStatus::Cancelled
        } else {
            TimerStatus::Active
        }
    );
    assert_eq!(
        host.runtime_db()
            .wait_conditions()
            .latest_for_agent(&original.id)
            .unwrap()
            .into_iter()
            .find(|wait| wait.id == wait_id)
            .unwrap()
            .status,
        if applied {
            WaitConditionStatus::Cancelled
        } else {
            WaitConditionStatus::Active
        }
    );
    let connection = host.runtime_db().connection().unwrap();
    let wake_status: String = connection
        .query_row(
            "SELECT status FROM timer_wakes WHERE message_id = 'stopped-startup-wake'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(wake_status, if applied { "cancelled" } else { "pending" });
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_stopped_cleanup_rolls_back_wait_timer_wake_queue_and_state() {
    use crate::runtime_db::transitions::TransitionFaultPoint;
    for fault in [
        TransitionFaultPoint::AfterCanonicalWrites,
        TransitionFaultPoint::BeforeCommit,
    ] {
        let (_home, host) = test_host();
        let (state, message_id, timer_id, wait_id) = seed_stopped_startup_cleanup(&host);
        let (mut reservations, handoff) = host.reserve_startup_mutations().await.unwrap();
        let facts = host.external_identity_facts(&reservations).unwrap();
        let mut handoff = Some(handoff);
        let error = host
            .commit_external_metadata(&mut reservations, ids::audit_event_id(), || {
                let result = host
                    .runtime_db()
                    .agent_states()
                    .reconcile_stale_waits_at_startup(Some(fault));
                drop(handoff.take());
                result.map(|(count, _)| (count, facts))
            })
            .await
            .unwrap_err();
        assert_eq!(
            crate::runtime_db::persistence_certainty(&error),
            Some(crate::runtime_db::PersistenceCertainty::DefinitelyNotCommitted)
        );
        assert_stopped_startup_cleanup(&host, &state, &message_id, &timer_id, &wait_id, false);
        drop(reservations);
        assert_eq!(host.reconcile_stale_waits_at_startup().await.unwrap(), 1);
        assert_stopped_startup_cleanup(&host, &state, &message_id, &timer_id, &wait_id, true);
        assert!(host.inner.runtimes.read().await.agents.is_empty());
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_stopped_cleanup_retains_exact_known_state_before_publication() {
    let (_home, host) = test_host();
    let (state, message_id, timer_id, wait_id) = seed_stopped_startup_cleanup(&host);
    let (mut reservations, handoff) = host.reserve_startup_mutations().await.unwrap();
    let mut facts = host.external_identity_facts(&reservations).unwrap();
    let agent_ids = reservations
        .iter()
        .map(|reservation| reservation.agent_id().to_string())
        .collect::<Vec<_>>();
    let mut handoff = Some(handoff);
    host.fail_next_external_mutation_publication();
    let error = host
        .commit_external_metadata(&mut reservations, ids::audit_event_id(), || {
            let result = host
                .runtime_db()
                .agent_states()
                .reconcile_stale_waits_at_startup(None);
            drop(handoff.take());
            let (count, states) = result?;
            for (agent_id, facts) in agent_ids.iter().zip(&mut facts) {
                facts.state = states.get(agent_id).cloned().map(Arc::new);
            }
            Ok((count, facts))
        })
        .await
        .unwrap_err();
    drop(reservations);
    assert!(error.to_string().contains("committed but publication"));
    assert_stopped_startup_cleanup(&host, &state, &message_id, &timer_id, &wait_id, true);
    let owner = host
        .inner
        .mutation_owners
        .current_owner(&state.id, 1)
        .unwrap();
    assert!(matches!(
        owner.capture(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
    let mut reservations = host
        .reserve_agent_mutations(&[state.id.clone()])
        .await
        .unwrap();
    let observation = owner.capture().unwrap().unwrap();
    let mut expected = state;
    expected.pending = 0;
    assert_eq!(observation.state.as_ref(), &expected);
    assert!(reservations
        .iter_mut()
        .all(|reservation| reservation.recovery().unwrap().is_none()));
    assert!(host.inner.runtimes.read().await.agents.is_empty());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_rechecks_new_registered_scope_but_skips_orphan_across_owner_wait() {
    use crate::runtime_db::input_evidence_snapshot::legacy_recovery::ExclusiveStartupInputRecovery;

    let (_home, host) = test_host();
    let default_id = host.config().default_agent_id.clone();
    let registered_id = "startup-registered-scope";
    let orphan_id = "startup-orphan-scope";
    let owner = host
        .inner
        .mutation_owners
        .current_owner(&default_id, 1)
        .unwrap();
    let blocker = owner.reserve().await.unwrap();
    let mut prepare = Box::pin(host.reserve_startup_mutations());
    // With no registry/handoff contention the first Pending is the owner wait.
    std::future::poll_fn(|cx| {
        assert!(prepare.as_mut().poll(cx).is_pending());
        std::task::Poll::Ready(())
    })
    .await;
    let handoff = host
        .inner
        .bootstrap_handoff_lock
        .try_lock()
        .expect("startup must not hold handoff while waiting for an owner");
    host.append_agent_identity(&AgentIdentityRecord::new(
        registered_id,
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    ))
    .unwrap();
    let now = Utc::now();
    let entry = |agent_id: &str| QueueEntryRecord {
        message_id: format!("{agent_id}-message"),
        agent_id: agent_id.into(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Dequeued,
        created_at: now,
        updated_at: now,
    };
    let registered_entry = entry(registered_id);
    let orphan_entry = entry(orphan_id);
    let queue = host.runtime_db().queue_entries();
    queue.upsert(&registered_entry).unwrap();
    queue.upsert(&orphan_entry).unwrap();
    drop(handoff);
    drop(blocker);
    let (mut reservations, handoff) = prepare.await.unwrap();
    assert!(reservations
        .iter()
        .any(|reservation| reservation.agent_id() == registered_id));
    assert!(reservations
        .iter()
        .all(|reservation| reservation.agent_id() != orphan_id));
    let registered_owner = host
        .inner
        .mutation_owners
        .current_owner(registered_id, 1)
        .unwrap();
    let facts = host.external_identity_facts(&reservations).unwrap();
    let db = host.runtime_db();
    let agent_ids = reservations
        .iter()
        .map(|reservation| reservation.agent_id().to_owned())
        .collect::<Vec<_>>();
    let scopes = db.startup_input_recovery_scopes(&agent_ids).unwrap();
    let lock_path = host.config().runtime_db_maintenance_lock_path();
    let mut handoff = Some(handoff);
    host.fail_next_external_mutation_publication();
    let error = host
        .commit_external_metadata(&mut reservations, ids::audit_event_id(), || {
            let result = {
                let mut lease = host.inner.runtime_db_maintenance_lock.lock().unwrap();
                if lease.is_none() {
                    *lease = Some(crate::runtime_db::RuntimeDbLock::try_lock(&lock_path)?);
                }
                let proof = ExclusiveStartupInputRecovery::for_pre_activation_host(
                    db,
                    lease.as_ref().unwrap(),
                    &lock_path,
                    handoff.as_ref().unwrap(),
                )?;
                db.recover_interrupted_runtime_state_at_startup_in_scopes(&scopes, &proof)
            };
            drop(handoff.take());
            result.map(|commit| (commit.report, facts))
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("committed but publication"));
    assert_eq!(
        queue
            .latest(&registered_entry.message_id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Interrupted
    );
    assert_eq!(
        queue.latest(&orphan_entry.message_id).unwrap(),
        Some(orphan_entry)
    );
    assert!(matches!(
        registered_owner.capture(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
    drop(reservations);
    let _reservations = host.reserve_agent_mutations(&[default_id]).await.unwrap();
    assert!(owner.capture().unwrap().is_none());
    assert!(
        registered_owner.capture().unwrap().is_none(),
        "known metadata absence must not create AgentState"
    );
    for agent_id in [registered_id, orphan_id] {
        assert!(host
            .runtime_db()
            .agent_states()
            .latest(agent_id)
            .unwrap()
            .is_none());
    }
    assert!(host.inner.runtimes.read().await.agents.is_empty());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_caller_cancellation_keeps_host_worker_until_shutdown_drain() {
    let (_home, host) = test_host();
    let (state, message_id, timer_id, wait_id) = seed_stopped_startup_cleanup(&host);
    let owner = host
        .inner
        .mutation_owners
        .current_owner(&state.id, 1)
        .unwrap();
    let blocker = owner.reserve().await.unwrap();
    let caller = tokio::spawn({
        let host = host.clone();
        async move { host.recover_orphaned_queue_claims_at_startup().await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while host
            .inner
            .external_mutation_tasks
            .lock()
            .unwrap()
            .is_empty()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    caller.abort();
    let _ = caller.await;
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
    assert!(
        !shutdown.is_finished(),
        "accepted startup worker must still own the reservation wait"
    );
    drop(blocker);
    tokio::time::timeout(Duration::from_secs(5), shutdown)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_stopped_startup_cleanup(&host, &state, &message_id, &timer_id, &wait_id, true);
    assert!(owner.capture().is_ok());
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_rejects_loaded_and_draining_runtimes_before_sql() {
    let (_home, host) = test_host();
    let runtime = host.default_runtime().await.unwrap();
    runtime.wait_for_bootstrap().await.unwrap();
    runtime
        .control(crate::types::ControlAction::Stop)
        .await
        .unwrap();
    let agent_id = host.config().default_agent_id.clone();
    let owner = host
        .inner
        .mutation_owners
        .current_owner(&agent_id, runtime.instance_incarnation())
        .unwrap();
    let error = host
        .recover_orphaned_queue_claims_at_startup()
        .await
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("no loaded, temporary, or draining runtimes before activation"));
    assert!(owner.capture().is_ok(), "rejection must precede begin_all");
    let blocker = owner.reserve().await.unwrap();
    let unload = tokio::spawn({
        let host = host.clone();
        let agent_id = agent_id.clone();
        async move {
            host.unload_runtime(&agent_id).await;
        }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let registry = host.inner.runtimes.read().await;
            if registry.agents.is_empty() && !registry.unloading_mutations.is_empty() {
                break;
            }
            drop(registry);
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let error = tokio::time::timeout(
        Duration::from_secs(5),
        host.recover_orphaned_queue_claims_at_startup(),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("no loaded, temporary, or draining runtimes before activation"));
    drop(blocker);
    tokio::time::timeout(Duration::from_secs(5), unload)
        .await
        .unwrap()
        .unwrap();
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_rejects_temporary_runtime_without_loaded_runtime() {
    let (_home, host) = test_host();
    let (agent_id, runtime, runtime_task) = host.spawn_temporary_runtime("run").await.unwrap();
    runtime.wait_for_bootstrap().await.unwrap();
    runtime
        .control(crate::types::ControlAction::Stop)
        .await
        .unwrap();
    {
        let registry = host.inner.runtimes.read().await;
        assert!(registry.agents.is_empty());
        assert!(registry.unloading_mutations.is_empty());
        assert!(registry.temporary_runtimes.contains_key(&agent_id));
    }
    let owner = host
        .bridge()
        .mutation_owner_for(&agent_id, runtime.instance_incarnation())
        .unwrap();
    let blocker = owner.reserve().await.unwrap();
    let error = tokio::time::timeout(
        Duration::from_secs(5),
        host.recover_orphaned_queue_claims_at_startup(),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("no loaded, temporary, or draining runtimes before activation"));
    assert!(owner.capture().is_ok(), "rejection must precede begin_all");
    drop(blocker);
    host.cleanup_temporary_runtime(agent_id, runtime, runtime_task)
        .await
        .unwrap();
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_discovers_consumed_result_owner_without_queue_task_or_timer_wake() {
    Box::pin(startup_consumed_result_owner_recovery(false)).await;
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_preserves_execution_only_owner_after_known_publication_fault() {
    Box::pin(startup_consumed_result_owner_recovery(true)).await;
}

async fn startup_consumed_result_owner_recovery(publication_fault: bool) {
    let (_home, host) = canonical_test_host();
    let config = host.config().as_ref().clone();
    let agent_id = "startup-consumed-result-owner";
    host.create_named_agent(agent_id, None).await.unwrap();
    host.unload_runtime(agent_id).await;
    let (work_item_id, attempt_id) = seed_startup_consumed_result_attempt(&host, agent_id);
    assert!(host
        .runtime_db()
        .queue_entries()
        .latest_all()
        .unwrap()
        .is_empty());
    assert!(host
        .runtime_db()
        .tasks()
        .active_owner_agent_ids()
        .unwrap()
        .is_empty());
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
    if publication_fault {
        restarted.fail_next_external_mutation_publication();
    }
    restarted
        .recover_orphaned_queue_claims_at_startup()
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), &mut started_wait)
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "recovered WorkItem should reenter without an old result wake: {error:?}; state={:?}; events={:?}",
                    restarted.runtime_db().agent_states().latest(agent_id),
                    restarted.agent_storage(agent_id).unwrap().read_recent_events(30),
                )
            });
    let execution = restarted
        .runtime_db()
        .transitions()
        .load_execution_protocol_state_if_initialized(agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(
        execution.attempts[&attempt_id].state,
        ExecutionAttemptState::Interrupted
    );
    let new_attempt = execution.open_attempt().expect("new recovery execution");
    assert_ne!(new_attempt.attempt_id, attempt_id);
    assert_eq!(
        new_attempt.binding,
        ExecutionBinding::Agent {
            agent_id: agent_id.into(),
            attribution: crate::domain::execution_protocol::TurnAttribution {
                work_item_id: Some(work_item_id),
                interaction_id: None,
            },
        }
    );
    assert!(!matches!(
        new_attempt.source.identity,
        ExecutionSourceIdentity::TaskResult { .. }
    ));
    restarted.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn startup_recovery_releases_inactive_execution_lanes_without_starting_or_reviving() {
    let (_home, mut host) = canonical_test_host();
    let mut seeded = Vec::new();
    for (case, agent_id, registry_status) in [
        ("stopped", "startup-stopped-execution-owner", None),
        (
            "deleting",
            "startup-deleting-execution",
            Some(AgentRegistryStatus::Deleting),
        ),
        (
            "deleted",
            "startup-deleted-execution",
            Some(AgentRegistryStatus::Deleted),
        ),
    ] {
        host.create_named_agent(agent_id, None).await.unwrap();
        host.unload_runtime(agent_id).await;
        let (_work_item_id, attempt_id) = seed_startup_consumed_result_attempt(&host, agent_id);
        match registry_status {
            None => {
                let storage = host.agent_storage(agent_id).unwrap();
                let mut state = storage.read_agent().unwrap().unwrap();
                state.status = AgentStatus::Stopped;
                storage.write_agent_for_fixture(&state).unwrap();
            }
            Some(status) => {
                let mut identity = host
                    .runtime_db()
                    .agent_identities()
                    .latest(agent_id)
                    .unwrap()
                    .unwrap();
                identity.status = status;
                host.runtime_db()
                    .agent_identities()
                    .upsert(&identity)
                    .unwrap();
            }
        }
        seeded.push((case, agent_id, attempt_id, registry_status.is_none()));
    }

    // Startup recovery runs on a new Host before any runtime activation.
    host = restart_fixture_host(host).await;
    host.recover_orphaned_queue_claims_at_startup()
        .await
        .unwrap();

    for (case, agent_id, attempt_id, expect_stopped_state) in seeded {
        assert!(
            host.try_get_loaded_runtime(agent_id).await.is_none(),
            "case={case}: recovery must not start inactive agent"
        );
        if expect_stopped_state {
            let storage = host.agent_storage(agent_id).unwrap();
            assert_eq!(
                storage.read_agent().unwrap().unwrap().status,
                AgentStatus::Stopped,
                "case={case}: stopped agent status should remain Stopped"
            );
        }
        let execution = host
            .runtime_db()
            .transitions()
            .load_execution_protocol_state_if_initialized(agent_id)
            .unwrap()
            .unwrap();
        assert!(
            execution.open_attempt().is_none(),
            "case={case}: open attempt should be cleared"
        );
        assert_eq!(
            execution.attempts[&attempt_id].state,
            ExecutionAttemptState::Interrupted,
            "case={case}: attempt should transition to Interrupted"
        );
    }
}
