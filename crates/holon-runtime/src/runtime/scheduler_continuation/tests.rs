use super::*;
use crate::context::ContextConfig;
use crate::provider::StubProvider;
use crate::types::{AgentStatus, TodoItem, TodoItemState, WorkItemRecord, WorkItemState};
use rusqlite::OptionalExtension;
use std::sync::Arc;
use tempfile::{tempdir, TempDir};

struct TestRuntime {
    runtime: RuntimeHandle,
    _dir: TempDir,
    _workspace: TempDir,
}

fn test_runtime() -> TestRuntime {
    test_runtime_with_clock(Arc::new(crate::runtime::clock::SystemClock))
}

fn test_runtime_with_clock(clock: Arc<dyn crate::runtime::clock::Clock>) -> TestRuntime {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new_with_clock(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("done")),
        "default".into(),
        ContextConfig::default(),
        clock,
    )
    .unwrap();

    TestRuntime {
        runtime,
        _dir: dir,
        _workspace: workspace,
    }
}

struct BlockingContinuationHook {
    entered: std::sync::atomic::AtomicBool,
    release: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl scheduler::AsyncSemanticCandidateSelectionHook for BlockingContinuationHook {
    async fn select_autonomous_continuation(
        &self,
        _context: &scheduler::AutonomousContinuationSelectionContext,
    ) -> Result<
        scheduler::SemanticCandidateSelectionHookResult,
        scheduler::SemanticCandidateSelectionHookError,
    > {
        self.entered.store(true, Ordering::SeqCst);
        self.release.notified().await;
        Ok(scheduler::SemanticCandidateSelectionHookResult::Abstain)
    }
}

#[tokio::test]
async fn continuation_hook_refresh_cannot_prepare_after_cleanup_admission() -> Result<()> {
    let test_runtime = test_runtime();
    let runtime = &test_runtime.runtime;
    {
        let mut owner = runtime.begin_mutation().await?;
        owner.state.status = AgentStatus::AwakeIdle;
        owner.persist_state(runtime.storage()).await?;
    }
    for id in ["first", "second"] {
        let mut work = WorkItemRecord::new("default", id, WorkItemState::Open);
        work.id = id.into();
        persist_test_work_item_async(&test_runtime, &work).await;
    }
    let hook = Arc::new(BlockingContinuationHook {
        entered: std::sync::atomic::AtomicBool::new(false),
        release: tokio::sync::Notify::new(),
    });
    *runtime
        .inner
        .autonomous_continuation_decision_hook
        .write()
        .await = Some(hook.clone());
    let mut emit = runtime.maybe_emit_pending_system_tick(None);
    assert!(futures_util::poll!(emit.as_mut()).is_pending());
    assert!(hook.entered.load(Ordering::SeqCst));
    let before = runtime.inner.mutation_owner.capture()?.unwrap();
    assert!(before.work.is_some());
    runtime.admit_idle_cleanup(|| Ok(())).await?;
    hook.release.notify_one();
    assert!(!emit.await?);
    let after = runtime.inner.mutation_owner.capture()?.unwrap();
    assert_eq!(before.token, after.token);
    assert!(Arc::ptr_eq(
        before.work.as_ref().unwrap(),
        after.work.as_ref().unwrap()
    ));
    assert!(runtime.inner.agent.lock().await.queue.is_empty());
    Ok(())
}

#[tokio::test]
async fn continuation_hook_refresh_waits_for_normal_commit_installation() {
    let test_runtime = test_runtime();
    let runtime = &test_runtime.runtime;
    {
        let mut mutation = runtime.begin_mutation().await.unwrap();
        mutation.state.status = AgentStatus::AwakeIdle;
        mutation.state.current_run_id = None;
        mutation.current_run_abort = None;
        mutation.persist_state(runtime.storage()).await.unwrap();
    }
    for (id, target) in [("first", "first candidate"), ("second", "second candidate")] {
        let mut work = WorkItemRecord::new("default", target, WorkItemState::Open);
        work.id = id.into();
        persist_test_work_item_async(&test_runtime, &work).await;
    }
    let hook = Arc::new(BlockingContinuationHook {
        entered: std::sync::atomic::AtomicBool::new(false),
        release: tokio::sync::Notify::new(),
    });
    *runtime
        .inner
        .autonomous_continuation_decision_hook
        .write()
        .await = Some(hook.clone());
    let mut emit = runtime.maybe_emit_pending_system_tick(None);
    assert!(futures_util::poll!(emit.as_mut()).is_pending());
    assert!(hook.entered.load(Ordering::SeqCst));

    let previous_turn_index = runtime.agent_state().await.unwrap().turn_index;
    let installation = runtime.inner.installation_barrier.lock().await;
    let writer_runtime = runtime.clone();
    let writer = tokio::spawn(async move {
        let mut mutation = writer_runtime.begin_mutation().await.unwrap();
        mutation.state.turn_index += 1;
        mutation.persist_state(writer_runtime.storage()).await
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                runtime.inner.mutation_owner.capture(),
                Err(mutation_owner::MutationOwnerError::NeedsReconcile(_))
            ) && runtime.storage().read_agent().unwrap().unwrap().turn_index
                == previous_turn_index + 1
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    hook.release.notify_one();
    assert!(futures_util::poll!(emit.as_mut()).is_pending());
    drop(installation);
    writer.await.unwrap().unwrap();
    assert!(emit.await.unwrap());
    assert_eq!(
        runtime.agent_state().await.unwrap().turn_index,
        previous_turn_index + 1
    );
    assert!(runtime.inner.mutation_owner.capture().is_ok());
}

#[test]
fn due_agent_wait_recheck_is_exact_idempotent_and_model_reentering() {
    let test_runtime = test_runtime();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let registration = rt
        .block_on(test_runtime.runtime.register_wait_for(
            "default",
            None,
            WaitForWakeKind::OperatorInput,
            None,
            "recheck operator wait".into(),
            Some(0),
        ))
        .unwrap();
    let recheck_at = registration.condition.recheck_at().unwrap();
    let expected_message_id =
        crate::ids::wait_recheck_message_id(&registration.condition.id, &recheck_at.to_rfc3339());
    let persisted = test_runtime
        .runtime
        .storage()
        .raw_unresolved_wait_conditions_for_agent("default")
        .unwrap()
        .into_iter()
        .find(|condition| condition.id == registration.condition.id)
        .expect("agent wait should remain unresolved before its recheck");
    assert_eq!(persisted.status, crate::types::WaitConditionStatus::Active);
    assert_eq!(persisted.work_item_id, None);
    assert!(
        persisted.recheck_at().unwrap() <= test_runtime.runtime.now(),
        "zero-delay agent wait should already be due: persisted={:?}, now={:?}",
        persisted.recheck_at(),
        test_runtime.runtime.now(),
    );

    assert!(rt
        .block_on(test_runtime.runtime.emit_due_wait_recheck())
        .unwrap());
    assert!(!rt
        .block_on(test_runtime.runtime.emit_due_wait_recheck())
        .unwrap());

    let triggered = test_runtime
        .runtime
        .storage()
        .latest_wait_conditions_for_agent("default")
        .unwrap()
        .into_iter()
        .find(|condition| condition.id == registration.condition.id)
        .unwrap();
    assert_eq!(
        triggered.status,
        crate::types::WaitConditionStatus::Triggered
    );
    assert_eq!(
        triggered.trigger_message_id(),
        Some(expected_message_id.as_str())
    );

    let poll = rt
        .block_on(
            super::scheduler_executor::SchedulerDecisionExecutor::new(&test_runtime.runtime).poll(),
        )
        .unwrap();
    let super::scheduler_executor::RunLoopPoll::Message(scheduled) = poll else {
        panic!("due agent wait recheck should be scheduled");
    };
    assert_eq!(scheduled.message.id, expected_message_id);
    assert!(scheduled.dispatch_plan.model_turn_allowed);
    assert!(scheduled
        .dispatch_plan
        .continuation_trigger
        .as_ref()
        .is_some_and(|trigger| trigger.exact_wait_recheck));
}

fn fixture_block_on<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::runtime::Runtime::new().unwrap().block_on(future)
}

fn publish_fixture_state(
    test_runtime: &TestRuntime,
    update: impl FnOnce(&mut super::super::state_mutation::RuntimeMutation),
) {
    fixture_block_on(async {
        let mut owner = test_runtime.runtime.begin_mutation().await.unwrap();
        update(&mut owner);
        owner
            .persist_state(test_runtime.runtime.storage())
            .await
            .unwrap();
    });
}

#[test]
fn future_agent_wait_recheck_is_deferred_then_consumed_once() {
    let clock = Arc::new(crate::runtime::clock::TestClock::new(
        chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
    ));
    let test_runtime = test_runtime_with_clock(clock.clone());
    let rt = tokio::runtime::Runtime::new().unwrap();
    let registration = rt
        .block_on(test_runtime.runtime.register_wait_for(
            "default",
            None,
            WaitForWakeKind::OperatorInput,
            None,
            "future recheck operator wait".into(),
            Some(60_000),
        ))
        .unwrap();
    let condition_id = registration.condition.id.clone();
    let recheck_at = registration.condition.recheck_at().unwrap();

    assert!(recheck_at > test_runtime.runtime.now());
    assert!(!rt
        .block_on(test_runtime.runtime.emit_due_wait_recheck())
        .unwrap());
    assert_eq!(
        test_runtime
            .runtime
            .storage()
            .latest_wait_conditions_for_agent("default")
            .unwrap()
            .into_iter()
            .find(|condition| condition.id == condition_id)
            .unwrap()
            .status,
        crate::types::WaitConditionStatus::Active
    );

    clock.advance(std::time::Duration::from_secs(60));
    assert!(rt
        .block_on(test_runtime.runtime.emit_due_wait_recheck())
        .unwrap());
    assert!(!rt
        .block_on(test_runtime.runtime.emit_due_wait_recheck())
        .unwrap());

    let expected_message_id =
        crate::ids::wait_recheck_message_id(&condition_id, &recheck_at.to_rfc3339());
    let messages = test_runtime
        .runtime
        .storage()
        .read_recent_messages(20)
        .unwrap();
    assert_eq!(
        messages
            .iter()
            .filter(|message| message.id == expected_message_id)
            .count(),
        1
    );
    let condition = test_runtime
        .runtime
        .storage()
        .latest_wait_conditions_for_agent("default")
        .unwrap()
        .into_iter()
        .find(|condition| condition.id == condition_id)
        .unwrap();
    assert_eq!(
        condition.status,
        crate::types::WaitConditionStatus::Triggered
    );
    assert_eq!(
        condition.trigger_message_id(),
        Some(expected_message_id.as_str())
    );
}

#[test]
fn stopped_agent_wait_recheck_is_preserved_without_emission() {
    let test_runtime = test_runtime();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let registration = rt
        .block_on(test_runtime.runtime.register_wait_for(
            "default",
            None,
            WaitForWakeKind::OperatorInput,
            None,
            "stopped recheck operator wait".into(),
            Some(0),
        ))
        .unwrap();
    set_agent_status(&test_runtime, AgentStatus::Stopped);

    assert!(!rt
        .block_on(test_runtime.runtime.emit_due_wait_recheck())
        .unwrap());
    let condition = test_runtime
        .runtime
        .storage()
        .latest_wait_conditions_for_agent("default")
        .unwrap()
        .into_iter()
        .find(|condition| condition.id == registration.condition.id)
        .unwrap();
    assert_eq!(condition.status, crate::types::WaitConditionStatus::Active);
    assert!(test_runtime
        .runtime
        .storage()
        .read_recent_messages(20)
        .unwrap()
        .iter()
        .all(|message| message.id
            != crate::ids::wait_recheck_message_id(
                &condition.id,
                &condition.recheck_at().unwrap().to_rfc3339(),
            )));
}

fn set_agent_idle(test_runtime: &TestRuntime) {
    publish_fixture_state(test_runtime, |owner| {
        owner.state.status = AgentStatus::AwakeIdle
    });
}

fn clear_queue(test_runtime: &TestRuntime) {
    // Complete each actual admission; dropping a private queue would leave
    // its canonical pending responsibility and published root unchanged.
    fixture_block_on(async {
        let messages = {
            let agent = test_runtime.runtime.inner.agent.lock().await;
            agent
                .queue
                .shared_messages()
                .map(|message| message.as_ref().clone())
                .collect::<Vec<_>>()
        };
        for message in messages {
            assert!(test_runtime
                .runtime
                .commit_queue_settlement(
                    QueueEntryRecord {
                        message_id: message.id,
                        agent_id: message.agent_id,
                        priority: message.priority,
                        status: QueueEntryStatus::Dropped,
                        created_at: message.created_at,
                        updated_at: Utc::now(),
                    },
                    Vec::new(),
                    false,
                )
                .await
                .unwrap());
        }
    });
}

fn set_agent_status(test_runtime: &TestRuntime, status: AgentStatus) {
    publish_fixture_state(test_runtime, |owner| owner.state.status = status);
}

fn set_agent_live_running(test_runtime: &TestRuntime, run_id: &str) {
    publish_fixture_state(test_runtime, |owner| {
        owner.state.status = AgentStatus::AwakeRunning;
        owner.state.current_run_id = Some(run_id.into());
        owner.current_run_abort = Some(CurrentRunAbortHandle {
            run_id: run_id.into(),
            token: CancellationToken::new(),
            reason: Arc::new(StdMutex::new("operator_aborted".into())),
        });
    });
}

fn persist_fixture_message(test_runtime: &TestRuntime, message: &MessageEnvelope) {
    use crate::runtime_db::{prepared_input_evidence::PreparedInputEvidence, RuntimeIndexChange};
    fixture_block_on(async {
        let mut owner = test_runtime.runtime.begin_mutation().await.unwrap();
        let prepared = PreparedInputEvidence::message(
            owner.input_evidence_scope(),
            crate::ids::audit_event_id(),
            Utc::now(),
            message.clone(),
            vec![RuntimeIndexChange::for_message(message)],
        )
        .unwrap();
        owner
            .commit_prepared_evidence(prepared, None)
            .await
            .unwrap();
    });
}

fn add_queued_work_item(test_runtime: &TestRuntime, id: &str, target: &str) -> WorkItemRecord {
    let mut record = WorkItemRecord::new("default", target, WorkItemState::Open);
    record.id = id.to_string();
    persist_test_work_item(test_runtime, &record);
    record
}

fn append_queued_available_tick(
    test_runtime: &TestRuntime,
    work_item: &WorkItemRecord,
    id: &str,
    created_at: chrono::DateTime<chrono::Utc>,
    generation: u64,
) {
    let mut message = MessageEnvelope::new(
        "default",
        MessageKind::SystemTick,
        MessageOrigin::System {
            subsystem: "work_queue".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "queued work item is available".into(),
        },
    );
    message.id = id.into();
    message.created_at = created_at;
    message.work_item_id = Some(work_item.id.clone());
    message.metadata = Some(serde_json::json!({
        "work_queue": {
            "idempotency_key": scheduler::work_queue_tick_idempotency_key(
                work_item,
                "queued_available",
                Some(generation),
            ),
            "reason": "queued_available",
            "work_item_id": work_item.id,
            "work_item_revision": work_item.revision,
            "work_item_generation": generation,
        }
    }));
    persist_fixture_message(&test_runtime, &message);
}

fn append_task_retry_signal(test_runtime: &TestRuntime, kind: MessageKind, id: &str) {
    let mut message = MessageEnvelope::new(
        "default",
        kind,
        MessageOrigin::Task {
            task_id: "child-task".into(),
        },
        AuthorityClass::IntegrationSignal,
        Priority::Normal,
        MessageBody::Text {
            text: "child task update".into(),
        },
    );
    message.id = id.into();
    persist_fixture_message(&test_runtime, &message);
}

fn persist_test_work_item(test_runtime: &TestRuntime, record: &WorkItemRecord) {
    fixture_block_on(persist_test_work_item_async(test_runtime, record));
}

// The fixture chooses exact IDs/readiness but still acknowledges actual
// Work and protocol writes in one owner-held transaction before publication.
fn persist_test_work_item_async<'a>(
    test_runtime: &'a TestRuntime,
    record: &'a WorkItemRecord,
) -> std::pin::Pin<Box<impl std::future::Future<Output = ()> + Send + 'a>> {
    Box::pin(async move {
        use crate::domain::execution_protocol::{WorkItemExecutionRecord, WorkItemExecutionState};
        use crate::runtime::resident_work::{WorkFamily, WorkKey};
        use crate::runtime_db::{
            input_evidence_snapshot::{
                register_committed_input_evidence_tx, validate_existing_input_evidence_tx,
                CanonicalInputEvidence,
            },
            transitions::{PostCommitEffects, TransitionCommit},
            work_snapshot::{prepare_work_write_tx, register_work_writes_tx},
        };
        let runtime = &test_runtime.runtime;
        let mut owner = runtime.begin_mutation().await.unwrap();
        let (_, record_limit, byte_limit) = owner.context_input_evidence_policy().unwrap();
        let request = crate::runtime_db::work_snapshot::WorkDomainLoadRequest {
            capture: crate::runtime::resident_work::WorkCaptureRequest::current(),
            record_limit,
            byte_limit,
        };
        let final_state = owner.state.clone();
        let keys = std::collections::BTreeSet::from([WorkKey::new(WorkFamily::Work, &record.id)]);
        owner.commit_transition(crate::ids::audit_event_id(), |scope| {
            runtime.inner.runtime_db.transaction(|tx| {
                let proof = prepare_work_write_tx(tx, scope, &keys)?;
                let initialized: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM execution_protocol_partitions WHERE agent_id=?1)", [&record.agent_id], |row| row.get(0))?;
                let mut execution = if initialized {
                    crate::runtime_db::transitions::execution_protocol_repository::load_state_tx(tx, &record.agent_id)?
                } else {
                    crate::domain::execution_protocol::ExecutionProtocolState::empty(&record.agent_id)
                };
                let execution_key = super::super::resident_input_evidence::InputEvidenceKey::new(
                    super::super::resident_input_evidence::InputEvidenceFamily::WorkExecution, &record.id,
                );
                validate_existing_input_evidence_tx(tx, scope, &execution_key)?;
                let generation = execution.work_items.get(&record.id).map_or(record.revision.max(1), WorkItemExecutionRecord::generation);
                let state = record.blocked_by.as_ref().map_or_else(
                    || WorkItemExecutionState::Runnable { generation, recovery_ref: None },
                    |reason| WorkItemExecutionState::Paused { generation, reason: reason.clone() },
                );
                let current = tx.query_row("SELECT revision FROM work_items WHERE work_item_id=?1", [&record.id], |row| row.get::<_, u64>(0)).optional()?;
                let applied = match current {
                    Some(revision) => crate::runtime_db::repositories::update_expected_work_item_tx(tx, record, revision)?,
                    None => crate::runtime_db::repositories::insert_new_work_item_tx(tx, record)?,
                };
                anyhow::ensure!(applied, "fixture Work write was not applied");
                execution.work_items.insert(record.id.clone(), WorkItemExecutionRecord { source_revision: record.revision, state });
                crate::runtime_db::transitions::persist_state_tx(tx, &execution)?;
                let execution = crate::runtime_db::transitions::execution_protocol_repository::load_state_tx(tx, &record.agent_id)?;
                let stored = execution.work_items.get(&record.id).unwrap().clone();
                let input_delta = register_committed_input_evidence_tx(tx, scope, &[CanonicalInputEvidence::WorkExecution { work_item_id: record.id.clone(), record: stored }])?;
                let work = register_work_writes_tx(tx, &proof, &keys, &Default::default(), &final_state, &request)?;
                Ok(TransitionCommit {
                    applied,
                    effects: Box::new(PostCommitEffects {
                        work_items: vec![record.clone()],
                        execution_protocol: Some(execution),
                        input_evidence_delta: input_delta,
                        work_delta: Some(work.delta),
                        work_delta_requires_prepared_domain: true,
                        ..Default::default()
                    }),
                    ..Default::default()
                })
            })
        }).await.unwrap();
    })
}

fn set_work_item_generation(test_runtime: &TestRuntime, work_item_id: &str, generation: u64) {
    use crate::domain::execution_protocol::WorkItemExecutionState;
    use crate::runtime_db::input_evidence_snapshot::{
        register_committed_input_evidence_tx, validate_existing_input_evidence_tx,
        CanonicalInputEvidence,
    };
    fixture_block_on(async {
        let runtime = &test_runtime.runtime;
        let mut owner = runtime.begin_mutation().await.unwrap();
        owner.commit_transition(crate::ids::audit_event_id(), |scope| {
            runtime.inner.runtime_db.transaction(|tx| {
                let mut execution = crate::runtime_db::transitions::execution_protocol_repository::load_state_tx(tx, "default")?;
                let key = super::super::resident_input_evidence::InputEvidenceKey::new(super::super::resident_input_evidence::InputEvidenceFamily::WorkExecution, work_item_id);
                validate_existing_input_evidence_tx(tx, scope, &key)?;
                let work = execution.work_items.get_mut(work_item_id).expect("test WorkItem execution exists");
                let recovery_ref = match &work.state {
                    WorkItemExecutionState::Runnable { recovery_ref, .. } => recovery_ref.clone(),
                    state => panic!("expected runnable test WorkItem, got {state:?}"),
                };
                work.state = WorkItemExecutionState::Runnable { generation, recovery_ref };
                crate::runtime_db::transitions::persist_state_tx(tx, &execution)?;
                let execution = crate::runtime_db::transitions::execution_protocol_repository::load_state_tx(tx, "default")?;
                let stored = execution.work_items.get(work_item_id).unwrap().clone();
                let delta = register_committed_input_evidence_tx(tx, scope, &[CanonicalInputEvidence::WorkExecution { work_item_id: work_item_id.to_owned(), record: stored }])?;
                Ok(crate::runtime_db::transitions::TransitionCommit {
                    applied: true,
                    effects: Box::new(crate::runtime_db::transitions::PostCommitEffects { execution_protocol: Some(execution), input_evidence_delta: delta, ..Default::default() }),
                    ..Default::default()
                })
            })
        }).await.unwrap();
    });
}

fn add_current_work_item(test_runtime: &TestRuntime, id: &str, target: &str) -> WorkItemRecord {
    let mut record = WorkItemRecord::new("default", target, WorkItemState::Open);
    record.id = id.to_string();
    persist_test_work_item(test_runtime, &record);
    publish_fixture_state(test_runtime, |owner| {
        owner.state.current_work_item_id = Some(record.id.clone())
    });
    record
}

fn block_work_item(
    test_runtime: &TestRuntime,
    record: &WorkItemRecord,
    blocked_by: &str,
) -> WorkItemRecord {
    let mut updated = record.clone();
    updated.revision += 1;
    updated.blocked_by = Some(blocked_by.to_string());
    updated.updated_at = chrono::Utc::now();
    persist_test_work_item(test_runtime, &updated);
    updated
}

fn append_result_brief_for_work_item(
    test_runtime: &TestRuntime,
    work_item_id: &str,
    text: &str,
) -> BriefRecord {
    let mut brief = BriefRecord::new("default", BriefKind::Result, text, None, None);
    brief.work_item_id = Some(work_item_id.to_string());
    brief.created_at = chrono::Utc::now();
    fixture_block_on(test_runtime.runtime.persist_prepared_evidence(
        crate::runtime_db::prepared_input_evidence::InputEvidenceWrite::BriefCreated {
            brief: brief.clone(),
            event: AuditEvent::legacy("brief_created", serde_json::json!({"brief_id": brief.id})),
        },
    ))
    .unwrap();
    brief
}

fn set_wake_hint(test_runtime: &TestRuntime, reason: &str) -> PendingWakeHint {
    let hint = PendingWakeHint {
        reason: reason.to_string(),
        description: None,
        scope: None,
        external_trigger_id: None,
        source: Some("test".to_string()),
        resource: None,
        body: None,
        content_type: None,
        correlation_id: Some("test-correlation".to_string()),
        causation_id: Some("test-causation".to_string()),
        created_at: chrono::Utc::now(),
    };
    publish_fixture_state(test_runtime, |owner| {
        owner.state.pending_wake_hint = Some(hint.clone())
    });
    hint
}

fn get_emitted_system_ticks(test_runtime: &TestRuntime) -> Vec<(String, serde_json::Value)> {
    let events = test_runtime
        .runtime
        .inner
        .storage
        .read_recent_events(100)
        .unwrap();
    events
        .into_iter()
        .filter(|e| e.kind == "system_tick_emitted")
        .filter_map(|e| {
            e.data.get("subsystem").and_then(|subsystem| {
                subsystem.as_str().map(|s| {
                    let metadata = e.data.get(s).cloned().unwrap_or(serde_json::json!(null));
                    (s.to_string(), metadata)
                })
            })
        })
        .collect()
}

#[test]
fn queue_nonempty_suppresses_idle_tick() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);

    // Admit a real pending message before testing queue precedence
    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "Test message".to_string(),
        },
    );

    // Keep canonical and published pending responsibility together
    fixture_block_on(test_runtime.runtime.enqueue(message)).unwrap();

    // Attempt to emit idle tick - should be suppressed because queue is nonempty
    let rt = tokio::runtime::Runtime::new().unwrap();
    let emitted = rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap();

    assert!(
        !emitted,
        "Idle tick should be suppressed when queue is nonempty"
    );
}

#[test]
fn idle_agent_without_pending_work_emits_no_system_tick() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);

    let rt = tokio::runtime::Runtime::new().unwrap();
    let emitted = rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap();

    assert!(!emitted, "idle agent without pending work should stay idle");
    assert!(get_emitted_system_ticks(&test_runtime).is_empty());
    assert!(
        test_runtime
            .runtime
            .inner
            .agent
            .blocking_lock()
            .queue
            .is_empty(),
        "idle reconciliation should not enqueue a message without a trigger"
    );
}

#[test]
fn sleeping_dispatch_preserves_pending_wake_until_original_settlement() {
    let test_runtime = test_runtime();
    set_agent_live_running(&test_runtime, "run-finishing");
    set_agent_status(&test_runtime, AgentStatus::Asleep);
    let pending = set_wake_hint(&test_runtime, "wake after settlement");
    let rt = tokio::runtime::Runtime::new().unwrap();

    assert!(!rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap());
    assert!(get_emitted_system_ticks(&test_runtime).is_empty());
    let state = rt.block_on(test_runtime.runtime.agent_state()).unwrap();
    assert_eq!(state.current_run_id.as_deref(), Some("run-finishing"));
    assert_eq!(state.pending_wake_hint.as_ref(), Some(&pending));

    publish_fixture_state(&test_runtime, |owner| {
        owner.state.current_run_id = None;
        owner.current_run_abort = None;
    });
    assert!(rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap());
    let ticks = get_emitted_system_ticks(&test_runtime);
    assert_eq!(ticks.len(), 1);
    assert_eq!(ticks[0].0, "wake_hint");
    assert!(rt
        .block_on(test_runtime.runtime.agent_state())
        .unwrap()
        .pending_wake_hint
        .is_none());
}

#[test]
fn stale_running_projection_emits_pending_wake_hint_in_same_call() {
    let test_runtime = test_runtime();
    publish_fixture_state(&test_runtime, |owner| {
        owner.state.status = AgentStatus::AwakeRunning;
        owner.state.current_run_id = Some("run-stale".into());
        owner.state.pending_wake_hint = Some(PendingWakeHint {
            reason: "stale wake".into(),
            description: None,
            scope: None,
            external_trigger_id: None,
            source: Some("test".into()),
            resource: None,
            body: None,
            content_type: None,
            correlation_id: None,
            causation_id: None,
            created_at: Utc::now(),
        });
    });

    let rt = tokio::runtime::Runtime::new().unwrap();
    let emitted = rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap();

    assert!(emitted);
    let ticks = get_emitted_system_ticks(&test_runtime);
    assert_eq!(ticks.len(), 1);
    assert_eq!(ticks[0].0, "wake_hint");
    let state = rt.block_on(test_runtime.runtime.agent_state()).unwrap();
    assert_eq!(state.status, AgentStatus::AwakeIdle);
    assert_eq!(state.current_run_id, None);
    assert_eq!(state.pending_wake_hint, None);
    assert!(test_runtime
        .runtime
        .storage()
        .read_recent_events(20)
        .unwrap()
        .iter()
        .any(|event| {
            event.kind == "scheduler_stale_run_projection_recovered"
                && event.data["boundary"] == "pending_system_tick"
        }));
}

#[test]
fn pending_wake_hint_takes_precedence_over_current_work_item() {
    for status in [AgentStatus::AwakeIdle, AgentStatus::Asleep] {
        let case = format!("{status:?}");
        let test_runtime = test_runtime();
        set_agent_status(&test_runtime, status);

        // Add both a wake hint and a current work item
        set_wake_hint(&test_runtime, "wake-test");
        add_current_work_item(&test_runtime, "wi-active", "active-target");

        // Emit system tick
        let rt = tokio::runtime::Runtime::new().unwrap();
        let emitted = rt
            .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
            .unwrap();

        assert!(emitted, "case={case}: system tick should be emitted");

        let ticks = get_emitted_system_ticks(&test_runtime);
        assert_eq!(ticks.len(), 1, "case={case}");
        assert_eq!(ticks[0].0, "wake_hint", "case={case}");

        // Verify wake hint was cleared
        let guard = test_runtime.runtime.inner.agent.blocking_lock();
        assert!(
            guard.state.pending_wake_hint.is_none(),
            "case={case}: wake hint should be cleared after emission"
        );
    }
}

#[test]
fn current_work_item_takes_precedence_over_queued_notification() {
    for status in [AgentStatus::AwakeIdle, AgentStatus::Asleep] {
        let case = format!("{status:?}");
        let test_runtime = test_runtime();
        set_agent_status(&test_runtime, status);

        // Add both active and queued work items
        add_current_work_item(&test_runtime, "wi-active", "active-target");
        add_queued_work_item(&test_runtime, "wi-queued", "queued-target");

        // Emit system tick
        let rt = tokio::runtime::Runtime::new().unwrap();
        let emitted = rt
            .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
            .unwrap();

        assert!(emitted, "case={case}: system tick should be emitted");

        let ticks = get_emitted_system_ticks(&test_runtime);
        assert_eq!(ticks.len(), 1, "case={case}");
        assert_eq!(ticks[0].0, "work_queue", "case={case}");

        // Verify it was for continuing the active item, not activating queued
        let metadata = &ticks[0].1;
        assert_eq!(
            metadata["reason"].as_str(),
            Some("continue_active"),
            "case={case}"
        );
    }
}

#[test]
fn queued_notification_selects_the_oldest_runnable_work_item() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);

    let now = Utc::now();
    let mut newer = WorkItemRecord::new("default", "newer-target", WorkItemState::Open);
    newer.id = "wi-newer".to_string();
    newer.created_at = now;
    newer.updated_at = now;
    persist_test_work_item(&test_runtime, &newer);

    let mut older = WorkItemRecord::new("default", "older-target", WorkItemState::Open);
    older.id = "wi-older".to_string();
    older.created_at = now - chrono::Duration::seconds(1);
    older.updated_at = older.created_at;
    persist_test_work_item(&test_runtime, &older);

    let rt = tokio::runtime::Runtime::new().unwrap();
    let emitted = rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap();

    assert!(emitted, "oldest queued work should emit a system tick");
    let ticks = get_emitted_system_ticks(&test_runtime);
    assert_eq!(ticks.len(), 1);
    assert_eq!(ticks[0].0, "work_queue");
    assert_eq!(ticks[0].1["reason"].as_str(), Some("queued_available"));
    assert_eq!(ticks[0].1["work_item_id"].as_str(), Some("wi-older"));
}

#[test]
fn blocked_current_work_item_does_not_emit_continue_active_tick() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);

    let active = add_current_work_item(&test_runtime, "wi-active", "active-target");
    block_work_item(&test_runtime, &active, "Waiting for external PR metadata.");

    let rt = tokio::runtime::Runtime::new().unwrap();
    let emitted = rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap();

    assert!(
        !emitted,
        "blocked current work must not idle-spin through continue_active"
    );
    assert!(
        get_emitted_system_ticks(&test_runtime).is_empty(),
        "blocked current work should wait for an external signal"
    );
}

#[test]
fn blocked_current_work_item_notifies_queued_without_switching_current() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);

    let active = add_current_work_item(&test_runtime, "wi-active", "active-target");
    block_work_item(&test_runtime, &active, "Waiting for external PR metadata.");
    add_queued_work_item(&test_runtime, "wi-queued", "queued-target");

    let rt = tokio::runtime::Runtime::new().unwrap();
    let emitted = rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap();

    assert!(
        emitted,
        "unblocked queued work should be eligible while current work is blocked"
    );

    let ticks = get_emitted_system_ticks(&test_runtime);
    assert_eq!(ticks.len(), 1);
    assert_eq!(ticks[0].0, "work_queue");
    assert_eq!(ticks[0].1["reason"].as_str(), Some("queued_available"));
    assert_eq!(ticks[0].1["work_item_id"].as_str(), Some("wi-queued"));

    let guard = test_runtime.runtime.inner.agent.blocking_lock();
    assert_eq!(
        guard.state.current_work_item_id.as_deref(),
        Some("wi-active")
    );
}

#[test]
fn queued_system_tick_does_not_mutate_current_work_item_id() {
    for status in [AgentStatus::AwakeIdle, AgentStatus::Asleep] {
        let case = format!("{status:?}");
        let test_runtime = test_runtime();
        set_agent_status(&test_runtime, status);

        let queued_id = "wi-queued";
        add_queued_work_item(&test_runtime, queued_id, "queued-target");

        let rt = tokio::runtime::Runtime::new().unwrap();
        let emitted = rt
            .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
            .unwrap();

        assert!(
            emitted,
            "case={case}: queued work should emit a visible system tick"
        );

        let ticks = get_emitted_system_ticks(&test_runtime);
        assert_eq!(ticks.len(), 1, "case={case}");
        let metadata = &ticks[0].1;
        assert_eq!(
            metadata["reason"].as_str(),
            Some("queued_available"),
            "case={case}"
        );
        assert_eq!(
            metadata["work_item_id"].as_str(),
            Some(queued_id),
            "case={case}"
        );
        assert_eq!(
            metadata["runtime_switched_current_item"].as_bool(),
            Some(false),
            "case={case}"
        );
        let messages = test_runtime
            .runtime
            .inner
            .storage
            .read_recent_messages(10)
            .unwrap();
        let tick_message = messages
            .iter()
            .find(|message| {
                matches!(
                    message.origin,
                    MessageOrigin::System { ref subsystem } if subsystem == "work_queue"
                )
            })
            .unwrap_or_else(|| panic!("case={case}: work queue tick message should be recorded"));
        assert_eq!(
            tick_message.work_item_id.as_deref(),
            Some(queued_id),
            "case={case}"
        );

        let guard = test_runtime.runtime.inner.agent.blocking_lock();
        assert!(guard.state.current_work_item_id.is_none(), "case={case}");
    }
}

#[test]
fn queued_system_tick_persists_admission_facts() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);
    let queued = add_queued_work_item(&test_runtime, "wi-queued", "queued-target");

    let rt = tokio::runtime::Runtime::new().unwrap();
    assert!(rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap());

    let ticks = get_emitted_system_ticks(&test_runtime);
    assert_eq!(ticks.len(), 1);
    assert_eq!(
        ticks[0].1["work_item_id"].as_str(),
        Some(queued.id.as_str())
    );
    let tick_message = test_runtime
        .runtime
        .inner
        .storage
        .read_recent_messages(10)
        .unwrap()
        .into_iter()
        .find(|message| {
            is_runtime_work_queue_message_for_work_item(message, &queued.id, "queued_available")
        })
        .expect("work queue tick message should be durable");

    let queue_entries = test_runtime
        .runtime
        .inner
        .runtime_db
        .queue_entries()
        .latest_all()
        .unwrap();
    assert_eq!(queue_entries.len(), 1);
    assert_eq!(queue_entries[0].message_id, tick_message.id);
    assert_eq!(queue_entries[0].status, QueueEntryStatus::Queued);

    let events = test_runtime
        .runtime
        .inner
        .storage
        .read_recent_events(20)
        .unwrap();
    assert!(events
        .iter()
        .any(|event| event.kind == "system_tick_emitted"));
    assert!(events.iter().any(|event| event.kind == "message_admitted"));
    assert!(events
        .iter()
        .any(|event| { event.kind == RuntimeEventKind::MessageEnqueued.descriptor().wire_name }));
}

#[test]
fn queued_system_tick_fault_rolls_back_all_admission_facts() {
    for fault in [
        TransitionFaultPoint::AfterValidation,
        TransitionFaultPoint::AfterCanonicalWrites,
        TransitionFaultPoint::AfterAuditWrites,
        TransitionFaultPoint::BeforeCommit,
    ] {
        let test_runtime = test_runtime();
        set_agent_idle(&test_runtime);
        add_queued_work_item(&test_runtime, "wi-fault", "fault-target");
        let initial_state = test_runtime
            .runtime
            .inner
            .runtime_db
            .agent_states()
            .latest("default")
            .unwrap()
            .unwrap();
        let initial_message_count = test_runtime.runtime.inner.storage.count_messages().unwrap();
        test_runtime.runtime.inject_next_transition_fault(fault);

        let rt = tokio::runtime::Runtime::new().unwrap();
        let error = rt
            .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("injected runtime transition fault"),
            "unexpected error for {fault:?}: {error:#}"
        );

        assert_eq!(
            test_runtime.runtime.inner.storage.count_messages().unwrap(),
            initial_message_count
        );
        assert!(test_runtime
            .runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest_all()
            .unwrap()
            .is_empty());
        assert_eq!(
            test_runtime
                .runtime
                .inner
                .runtime_db
                .agent_states()
                .latest("default")
                .unwrap(),
            Some(initial_state.clone())
        );
        assert!(get_emitted_system_ticks(&test_runtime).is_empty());
        let events = test_runtime
            .runtime
            .inner
            .storage
            .read_recent_events(20)
            .unwrap();
        assert!(!events.iter().any(|event| {
            matches!(
                event.kind.as_str(),
                "scheduler_decision"
                    | "system_tick_emitted"
                    | "message_admitted"
                    | "message_enqueued"
            )
        }));

        let guard = test_runtime.runtime.inner.agent.blocking_lock();
        assert!(guard.queue.is_empty());
        assert_eq!(guard.state, initial_state);
    }
}

#[test]
fn queued_available_generation_and_tool_activity_do_not_reset_backoff() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);

    let queued_id = "wi-queued";
    let queued = add_queued_work_item(&test_runtime, queued_id, "queued-target");

    let rt = tokio::runtime::Runtime::new().unwrap();
    let emitted = rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap();
    assert!(emitted, "first queued notification should be emitted");

    clear_queue(&test_runtime);
    set_work_item_generation(&test_runtime, queued_id, 2);
    let tool_now = chrono::Utc::now();
    fixture_block_on(test_runtime.runtime.persist_prepared_evidence(
        crate::runtime_db::prepared_input_evidence::InputEvidenceWrite::Tool(
            crate::types::ToolExecutionRecord {
                id: "no-progress-tool".into(),
                agent_id: "default".into(),
                work_item_id: Some(queued_id.into()),
                turn_index: 1,
                turn_id: None,
                tool_name: "ExecCommand".into(),
                created_at: tool_now,
                completed_at: Some(tool_now),
                duration_ms: 1,
                authority_class: AuthorityClass::RuntimeInstruction,
                status: crate::types::ToolExecutionStatus::Success,
                input: serde_json::json!({}),
                output: serde_json::json!({"ok": true}),
                summary: "A successful tool call without a WorkItem update.".into(),
                call_binding: None,
                invocation_surface: None,
            },
        ),
    ))
    .unwrap();

    let emitted_again = rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap();
    assert!(
        !emitted_again,
        "queued notification should not repeat without a new signal"
    );

    let ticks = get_emitted_system_ticks(&test_runtime);
    assert_eq!(ticks.len(), 1);

    let events = test_runtime
        .runtime
        .inner
        .storage
        .read_recent_events(100)
        .unwrap();
    assert!(events.iter().any(|event| {
        event.kind == "work_queue_redispatch_backoff_scheduled"
            && event.data["work_item_id"] == queued_id
            && event.data["work_item_revision"] == queued.revision
            && event.data["no_progress_attempts"] == 1
    }));
}

#[test]
fn task_status_does_not_reset_backoff_but_task_result_does() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);
    let queued = add_queued_work_item(&test_runtime, "wi-queued", "queued-target");
    append_queued_available_tick(
        &test_runtime,
        &queued,
        "prior-queued-tick",
        chrono::Utc::now() - chrono::Duration::seconds(10),
        1,
    );
    append_task_retry_signal(&test_runtime, MessageKind::TaskStatus, "task-started");

    let rt = tokio::runtime::Runtime::new().unwrap();
    assert!(!rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap());
    assert!(get_emitted_system_ticks(&test_runtime).is_empty());

    append_task_retry_signal(&test_runtime, MessageKind::TaskResult, "task-result");
    assert!(rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap());
    assert_eq!(get_emitted_system_ticks(&test_runtime).len(), 1);
}

#[test]
fn backed_off_and_stalled_items_do_not_starve_later_runnable_items() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);
    let backoff = add_queued_work_item(&test_runtime, "wi-backoff", "backed-off target");
    let exhausted = add_queued_work_item(&test_runtime, "wi-exhausted", "stalled target");
    let ready = add_queued_work_item(&test_runtime, "wi-ready", "runnable target");
    let now = chrono::Utc::now();
    append_queued_available_tick(
        &test_runtime,
        &backoff,
        "backoff-tick",
        now - chrono::Duration::seconds(10),
        1,
    );
    for attempt in 0..QUEUED_AVAILABLE_NO_PROGRESS_LIMIT {
        append_queued_available_tick(
            &test_runtime,
            &exhausted,
            &format!("stalled-tick-{attempt}"),
            now - chrono::Duration::minutes(60 - attempt as i64),
            attempt as u64 + 1,
        );
    }

    let emitted = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap();

    assert!(
        emitted,
        "later runnable work should bypass suppressed items"
    );
    let ticks = get_emitted_system_ticks(&test_runtime);
    assert_eq!(ticks.len(), 1);
    assert_eq!(ticks[0].1["work_item_id"], ready.id);
    let events = test_runtime
        .runtime
        .inner
        .storage
        .read_recent_events(100)
        .unwrap();
    assert!(events.iter().any(|event| {
        event.kind == "work_queue_redispatch_backoff_scheduled"
            && event.data["work_item_id"] == backoff.id
    }));
    assert!(events.iter().any(|event| {
        event.kind == "work_queue_redispatch_stalled" && event.data["work_item_id"] == exhausted.id
    }));
}

#[test]
fn queued_available_retry_resumes_after_backoff_deadline() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);
    let queued = add_queued_work_item(&test_runtime, "wi-queued", "queued-target");
    append_queued_available_tick(
        &test_runtime,
        &queued,
        "prior-queued-tick",
        chrono::Utc::now() - chrono::Duration::minutes(2),
        1,
    );
    set_work_item_generation(&test_runtime, &queued.id, 2);

    let emitted = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap();

    assert!(
        emitted,
        "the first bounded retry should run after one minute"
    );
    assert_eq!(get_emitted_system_ticks(&test_runtime).len(), 1);
}

#[test]
fn overdue_queued_retry_deadline_is_preserved_for_idle_wake() {
    let test_runtime = test_runtime();
    let queued = add_queued_work_item(&test_runtime, "wi-queued", "queued-target");
    let tick_at = chrono::Utc::now() - chrono::Duration::minutes(2);
    append_queued_available_tick(&test_runtime, &queued, "prior-queued-tick", tick_at, 1);

    let retry_at = tick_at + chrono::Duration::minutes(1);
    let next_retry_at = test_runtime
        .runtime
        .next_queued_available_retry_at(std::slice::from_ref(&queued))
        .unwrap();

    assert_eq!(next_retry_at, Some(retry_at));
}

#[test]
fn queued_available_work_item_revision_resets_retry_episode() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);
    let queued = add_queued_work_item(&test_runtime, "wi-queued", "queued-target");
    append_queued_available_tick(
        &test_runtime,
        &queued,
        "prior-queued-tick",
        chrono::Utc::now() - chrono::Duration::seconds(10),
        1,
    );
    let mut revised = queued.clone();
    revised.revision += 1;
    revised.updated_at = chrono::Utc::now();
    persist_test_work_item(&test_runtime, &revised);

    let emitted = tokio::runtime::Runtime::new()
        .unwrap()
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap();

    assert!(emitted, "a WorkItem revision change should reset backoff");
    assert_eq!(get_emitted_system_ticks(&test_runtime).len(), 1);
}

#[test]
fn queued_available_stops_after_five_no_progress_attempts_until_new_input() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);
    let queued = add_queued_work_item(&test_runtime, "wi-queued", "queued-target");
    let now = chrono::Utc::now();
    for attempt in 0..QUEUED_AVAILABLE_NO_PROGRESS_LIMIT {
        append_queued_available_tick(
            &test_runtime,
            &queued,
            &format!("prior-queued-tick-{attempt}"),
            now - chrono::Duration::minutes(60 - attempt as i64),
            attempt as u64 + 1,
        );
    }

    let rt = tokio::runtime::Runtime::new().unwrap();
    assert!(!rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap());
    let events = test_runtime
        .runtime
        .inner
        .storage
        .read_recent_events(100)
        .unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "work_queue_redispatch_stalled")
            .count(),
        1
    );

    assert!(!rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap());
    let events = test_runtime
        .runtime
        .inner
        .storage
        .read_recent_events(100)
        .unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "work_queue_redispatch_stalled")
            .count(),
        1,
        "the escalation event is emitted once per no-progress episode"
    );

    let mut operator_signal = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "continue the queued item".into(),
        },
    );
    operator_signal.created_at = chrono::Utc::now();
    persist_fixture_message(&test_runtime, &operator_signal);
    assert!(rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap());
    assert_eq!(get_emitted_system_ticks(&test_runtime).len(), 1);
}

#[test]
fn queued_system_tick_idempotency_key_includes_work_item_revision() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);

    let queued = add_queued_work_item(&test_runtime, "wi-queued", "queued-target");

    let rt = tokio::runtime::Runtime::new().unwrap();
    assert!(rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap());
    clear_queue(&test_runtime);

    let first_ticks = get_emitted_system_ticks(&test_runtime);
    assert_eq!(
        first_ticks[0].1["idempotency_key"].as_str(),
        Some("work_queue:queued_available:wi-queued:1:generation:1")
    );

    let mut updated = queued.clone();
    updated.revision += 1;
    updated.updated_at = chrono::Utc::now();
    persist_test_work_item(&test_runtime, &updated);

    assert!(rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap());
    let ticks = get_emitted_system_ticks(&test_runtime);
    assert_eq!(ticks.len(), 2);
    assert_eq!(
        ticks[1].1["idempotency_key"].as_str(),
        Some("work_queue:queued_available:wi-queued:2:generation:1")
    );
}

#[test]
fn queued_system_tick_explicit_idempotency_key_allows_newer_signals() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);

    let queued = add_queued_work_item(&test_runtime, "wi-queued", "queued-target");
    let idempotency_key =
        scheduler::work_queue_tick_idempotency_key(&queued, "queued_available", Some(1));
    let mut existing_tick = MessageEnvelope::new(
        "default",
        MessageKind::SystemTick,
        MessageOrigin::System {
            subsystem: "work_queue".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "queued work item is available".into(),
        },
    );
    existing_tick.id = "existing-work-queue-tick".into();
    existing_tick.created_at = chrono::Utc::now() - chrono::Duration::minutes(2);
    existing_tick.work_item_id = Some(queued.id.clone());
    existing_tick.metadata = Some(serde_json::json!({
        "work_queue": {
            "idempotency_key": idempotency_key,
            "reason": "queued_available",
            "work_item_id": queued.id,
            "work_item_revision": queued.revision
        }
    }));
    persist_fixture_message(&test_runtime, &existing_tick);

    let mut newer_operator_signal = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "newer operator signal".into(),
        },
    );
    newer_operator_signal.created_at = chrono::Utc::now();
    persist_fixture_message(&test_runtime, &newer_operator_signal);

    let rt = tokio::runtime::Runtime::new().unwrap();
    let emitted = rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap();

    assert!(
        emitted,
        "a newer work signal must allow another queued tick despite the matching idempotency key"
    );
    let ticks = get_emitted_system_ticks(&test_runtime);
    assert_eq!(ticks.len(), 1);
    assert_eq!(
        ticks[0].1["idempotency_key"].as_str(),
        Some("work_queue:queued_available:wi-queued:1:generation:1")
    );
}

#[test]
fn queued_system_tick_retries_after_runtime_error() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);

    let queued = add_queued_work_item(&test_runtime, "wi-queued", "queued-target");
    let idempotency_key =
        scheduler::work_queue_tick_idempotency_key(&queued, "queued_available", None);
    let mut existing_tick = MessageEnvelope::new(
        "default",
        MessageKind::SystemTick,
        MessageOrigin::System {
            subsystem: "work_queue".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "queued work item is available".into(),
        },
    );
    existing_tick.id = "failed-work-queue-tick".into();
    existing_tick.created_at = chrono::Utc::now() - chrono::Duration::minutes(2);
    existing_tick.work_item_id = Some(queued.id.clone());
    existing_tick.metadata = Some(serde_json::json!({
        "work_queue": {
            "idempotency_key": idempotency_key,
            "reason": "queued_available",
            "work_item_id": queued.id,
            "work_item_revision": queued.revision
        }
    }));
    persist_fixture_message(&test_runtime, &existing_tick);
    test_runtime
        .runtime
        .inner
        .storage
        .append_event(&AuditEvent::legacy(
            "runtime_error",
            serde_json::json!({"message_id": existing_tick.id}),
        ))
        .unwrap();

    let rt = tokio::runtime::Runtime::new().unwrap();
    assert!(
        rt.block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
            .unwrap(),
        "provider failure must allow a queued WorkItem retry tick"
    );
    let ticks = get_emitted_system_ticks(&test_runtime);
    assert_eq!(ticks.len(), 1);
    assert_eq!(ticks[0].1["reason"].as_str(), Some("queued_available"));
}

#[test]
fn queued_system_tick_emits_no_pick_or_activation_events() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);

    let queued_id = "wi-queued";
    add_queued_work_item(&test_runtime, queued_id, "queued-target");

    let rt = tokio::runtime::Runtime::new().unwrap();
    let emitted = rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap();

    assert!(emitted, "queued item should emit a system tick");

    let events = test_runtime
        .runtime
        .inner
        .storage
        .read_recent_events(100)
        .unwrap();
    let picked_events: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "work_item_picked")
        .filter(|e| {
            e.data
                .get("action")
                .and_then(|a| a.as_str())
                .map(|a| a == "queue_activated")
                .unwrap_or(false)
        })
        .collect();

    assert!(
        picked_events.is_empty(),
        "queued notification must not emit work_item_picked"
    );

    let activated_events: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "work_item_queue_activated")
        .collect();

    assert!(
        activated_events.is_empty(),
        "queued notification must not emit activation events"
    );
}

#[test]
fn wake_hint_system_tick_preserves_metadata() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);

    // Set wake hint with full metadata
    let hint = PendingWakeHint {
        reason: "test-wake".to_string(),
        description: None,
        scope: None,
        external_trigger_id: None,
        source: Some("test-source".to_string()),
        resource: Some("test-resource".to_string()),
        body: Some(MessageBody::Json {
            value: serde_json::json!({"key": "value"}),
        }),
        content_type: Some("application/json".to_string()),
        correlation_id: Some("corr-123".to_string()),
        causation_id: Some("caus-456".to_string()),
        created_at: chrono::Utc::now(),
    };

    publish_fixture_state(&test_runtime, |owner| {
        owner.state.pending_wake_hint = Some(hint.clone())
    });

    // Emit system tick
    let rt = tokio::runtime::Runtime::new().unwrap();
    let emitted = rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap();

    assert!(emitted, "System tick should be emitted");

    // Check that the message was enqueued with preserved metadata
    let messages = test_runtime
        .runtime
        .inner
        .storage
        .read_recent_messages(10)
        .unwrap();
    let system_tick = messages.iter().find(|m| {
        matches!(m.kind, MessageKind::SystemTick)
            && matches!(
                &m.origin,
                MessageOrigin::System { subsystem } if subsystem == "wake_hint"
            )
    });

    assert!(
        system_tick.is_some(),
        "Wake hint system tick should be enqueued"
    );

    let tick = system_tick.unwrap();
    assert_eq!(tick.correlation_id, Some("corr-123".to_string()));
    assert_eq!(tick.causation_id, Some("caus-456".to_string()));

    // Check metadata preservation
    let metadata = tick.metadata.as_ref().unwrap();
    assert!(metadata.get("wake_hint").is_some());

    let wake_hint_meta = &metadata["wake_hint"];
    assert_eq!(wake_hint_meta["reason"].as_str().unwrap(), "test-wake");
    assert_eq!(wake_hint_meta["source"].as_str().unwrap(), "test-source");
    assert_eq!(
        wake_hint_meta["resource"].as_str().unwrap(),
        "test-resource"
    );
    assert_eq!(
        wake_hint_meta["content_type"].as_str().unwrap(),
        "application/json"
    );

    // body serializes Json variant with a "value" wrapper
    assert!(
        wake_hint_meta.get("body").is_some(),
        "body field should exist"
    );
    let body = &wake_hint_meta["body"];
    assert!(body.get("value").is_some(), "body should have value field");
    assert_eq!(body["value"]["key"].as_str().unwrap(), "value");
}

#[test]
fn wake_hint_cleared_only_if_still_pending() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);

    // Set initial wake hint
    set_wake_hint(&test_runtime, "original-hint");

    // Call the real production path
    let rt = tokio::runtime::Runtime::new().unwrap();
    let emitted = rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap();
    assert!(emitted, "Should emit tick for wake hint");

    // Verify hint was cleared (same hint was still pending)
    let guard = test_runtime.runtime.inner.agent.blocking_lock();
    assert!(
        guard.state.pending_wake_hint.is_none(),
        "Hint should be cleared when it's still the same one"
    );
    drop(guard);

    // Clear the queue and reset status for next test
    // (system tick enqueues a message, which would block the next tick)
    clear_queue(&test_runtime);
    set_agent_idle(&test_runtime);

    // Set a new hint
    set_wake_hint(&test_runtime, "new-hint");

    // Verify the new hint exists
    let guard = test_runtime.runtime.inner.agent.blocking_lock();
    let current_hint = guard.state.pending_wake_hint.as_ref().unwrap();
    assert_eq!(current_hint.reason, "new-hint");
    drop(guard);

    // Call the real production path again
    let rt = tokio::runtime::Runtime::new().unwrap();
    let emitted = rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap();
    assert!(emitted, "Should emit tick again");

    // Verify hint was cleared again
    let guard = test_runtime.runtime.inner.agent.blocking_lock();
    assert!(
        guard.state.pending_wake_hint.is_none(),
        "Hint should be cleared after emission"
    );
}

#[test]
fn wake_hint_preserved_when_replaced_during_emission() {
    // Test the replacement race scenario:
    // 1. Old hint starts emitting
    // 2. Before emission completes, new hint replaces old hint
    // 3. After emission, new hint should be preserved (not cleared)

    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);

    // Set initial wake hint
    set_wake_hint(&test_runtime, "old-hint");

    // Capture the old hint for later comparison
    let guard = test_runtime.runtime.inner.agent.blocking_lock();
    let old_hint = guard.state.pending_wake_hint.clone().unwrap();
    drop(guard);

    // Start emission via the real production path
    // This will:
    // 1. Capture the old hint
    // 2. Emit the tick
    // 3. Check if pending_wake_hint == old_hint before clearing
    let rt = tokio::runtime::Runtime::new().unwrap();
    let test_runtime_clone = test_runtime.runtime.clone();
    let handle = rt.spawn(async move {
        test_runtime_clone
            .maybe_emit_pending_system_tick(None)
            .await
    });

    // Give the emission a moment to start, then replace the hint
    // In a real race, this would happen during emit_system_tick_from_wake_hint
    // Before the guard is reacquired for the clearing check
    std::thread::sleep(std::time::Duration::from_millis(10));
    set_wake_hint(&test_runtime, "new-hint");

    // Wait for emission to complete
    let emitted = rt.block_on(handle).unwrap().unwrap();
    assert!(emitted, "Should emit tick for old hint");

    // Critical assertion: The new hint should be preserved
    // The protection `if guard.state.pending_wake_hint.as_ref() == Some(&pending)`
    // should prevent clearing the new hint that was set during emission
    let guard = test_runtime.runtime.inner.agent.blocking_lock();
    let current_hint = guard.state.pending_wake_hint.as_ref();
    assert!(
        current_hint.is_some(),
        "New hint should be preserved, not cleared by old emission"
    );
    assert_eq!(
        current_hint.unwrap().reason,
        "new-hint",
        "Should preserve the new hint, not the old one"
    );
    assert_ne!(
        current_hint.unwrap().reason,
        old_hint.reason,
        "Old hint should have been replaced"
    );
}

#[test]
fn duplicate_continue_active_suppressed_after_result_without_new_signal() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);

    let active = add_current_work_item(&test_runtime, "wi-active", "active-target");
    append_result_brief_for_work_item(&test_runtime, &active.id, "Already answered.");

    let rt = tokio::runtime::Runtime::new().unwrap();
    let emitted = rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap();

    assert!(
        !emitted,
        "continue_active should be suppressed after a result brief with no new signal"
    );
    assert!(
        get_emitted_system_ticks(&test_runtime).is_empty(),
        "suppression must not enqueue a model-reentry system tick"
    );

    let events = test_runtime
        .runtime
        .inner
        .storage
        .read_recent_events(20)
        .unwrap();
    let active_id = active.id.as_str();
    assert!(events.iter().any(|event| {
        event.kind == "system_tick_suppressed"
            && event.data["reason"] == "no_new_signal_after_result_brief"
            && event.data["work_item_id"] == active_id
    }));
}

#[test]
fn continue_active_preserved_after_new_operator_signal() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);

    let active = add_current_work_item(&test_runtime, "wi-active", "active-target");
    append_result_brief_for_work_item(&test_runtime, &active.id, "Initial result.");

    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "New follow-up".to_string(),
        },
    );
    persist_fixture_message(&test_runtime, &message);

    let rt = tokio::runtime::Runtime::new().unwrap();
    let emitted = rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap();

    assert!(
        emitted,
        "a newer operator message should keep continue_active eligible"
    );

    let ticks = get_emitted_system_ticks(&test_runtime);
    assert_eq!(ticks.len(), 1);
    assert_eq!(ticks[0].0, "work_queue");
    assert_eq!(ticks[0].1["reason"].as_str(), Some("continue_active"));
}

#[test]
fn continue_active_retries_after_runtime_error() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);

    let active = add_current_work_item(&test_runtime, "wi-active", "active-target");
    set_work_item_generation(&test_runtime, &active.id, 2);
    let idempotency_key =
        scheduler::work_queue_tick_idempotency_key(&active, "continue_active", Some(1));
    let mut existing_tick = MessageEnvelope::new(
        "default",
        MessageKind::SystemTick,
        MessageOrigin::System {
            subsystem: "work_queue".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "continue current work item".into(),
        },
    );
    existing_tick.id = "failed-continue-active-tick".into();
    existing_tick.created_at = chrono::Utc::now() - chrono::Duration::seconds(5);
    existing_tick.work_item_id = Some(active.id.clone());
    existing_tick.metadata = Some(serde_json::json!({
        "work_queue": {
            "idempotency_key": idempotency_key,
            "reason": "continue_active",
            "work_item_id": active.id.clone(),
            "work_item_revision": active.revision,
            "work_item_generation": 1
        }
    }));
    persist_fixture_message(&test_runtime, &existing_tick);
    append_result_brief_for_work_item(&test_runtime, &active.id, "Failed progress.");
    test_runtime
        .runtime
        .inner
        .storage
        .append_event(&AuditEvent::legacy(
            "runtime_error",
            serde_json::json!({"work_item_id": active.id}),
        ))
        .unwrap();

    let rt = tokio::runtime::Runtime::new().unwrap();
    assert!(
        rt.block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
            .unwrap(),
        "provider failure must allow an active WorkItem retry tick"
    );
    let ticks = get_emitted_system_ticks(&test_runtime);
    assert_eq!(ticks.len(), 1);
    assert_eq!(ticks[0].1["reason"].as_str(), Some("continue_active"));
    assert_eq!(
        ticks[0].1["work_item_generation"].as_u64(),
        Some(2),
        "a newer execution generation must not be suppressed by an older tick"
    );
    assert_eq!(
        ticks[0].1["idempotency_key"].as_str(),
        Some("work_queue:continue_active:wi-active:1:generation:2")
    );
}

#[test]
fn continue_active_suppressed_when_unfinished_todo_list_is_unchanged_after_result() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);

    let mut active = add_current_work_item(&test_runtime, "wi-active", "active-target");
    active.revision += 1;
    active.todo_list = vec![
        TodoItem {
            text: "monitor upstream task A".to_string(),
            state: TodoItemState::InProgress,
        },
        TodoItem {
            text: "monitor upstream task B".to_string(),
            state: TodoItemState::InProgress,
        },
        TodoItem {
            text: "publish summary".to_string(),
            state: TodoItemState::Pending,
        },
    ];
    active.updated_at = chrono::Utc::now() - chrono::Duration::seconds(5);
    persist_test_work_item(&test_runtime, &active);

    let rt = tokio::runtime::Runtime::new().unwrap();
    for (generation, text) in [
        (602_u64, "Progress report."),
        (603_u64, "Status update."),
        (604_u64, "Another progress report."),
    ] {
        set_work_item_generation(&test_runtime, &active.id, generation);
        append_result_brief_for_work_item(&test_runtime, &active.id, text);

        // Multiple idle-tick boundaries on the same or newer generations must
        // keep suppressing continue_active when todos never changed after the brief.
        for _ in 0..2 {
            let emitted = rt
                .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
                .unwrap();
            assert!(
                !emitted,
                "unchanged unfinished todos must not trigger continue_active at generation {generation}"
            );
        }
    }

    assert!(
        get_emitted_system_ticks(&test_runtime).is_empty(),
        "no continue_active tick should be enqueued for unchanged unfinished todos"
    );
    let events = test_runtime
        .runtime
        .inner
        .storage
        .read_recent_events(50)
        .unwrap();
    assert!(events.iter().any(|event| {
        event.kind == "system_tick_suppressed"
            && event.data["reason"] == "no_new_signal_after_result_brief"
            && event.data["work_item_id"] == active.id
    }));
}

#[tokio::test]
async fn continue_active_preserved_when_unfinished_todo_list_updated_after_result() {
    let test_runtime = test_runtime();
    {
        let mut owner = test_runtime.runtime.begin_mutation().await.unwrap();
        owner.state.status = AgentStatus::AwakeIdle;
        owner.state.current_run_id = None;
        owner.current_run_abort = None;
        owner
            .persist_state(&test_runtime.runtime.inner.storage)
            .await
            .unwrap();
    }

    let active = test_runtime
        .runtime
        .create_work_item(
            "active-target".to_string(),
            None,
            None,
            vec![TodoItem {
                text: "initial step".to_string(),
                state: TodoItemState::InProgress,
            }],
        )
        .await
        .unwrap();
    test_runtime
        .runtime
        .pick_work_item(active.id.clone())
        .await
        .unwrap();
    let mut brief = BriefRecord::new("default", BriefKind::Result, "Progress report.", None, None);
    brief.work_item_id = Some(active.id.clone());
    brief.created_at = chrono::Utc::now();
    test_runtime
        .runtime
        .persist_prepared_evidence(
            crate::runtime_db::prepared_input_evidence::InputEvidenceWrite::BriefCreated {
                brief: brief.clone(),
                event: AuditEvent::legacy(
                    "brief_created",
                    serde_json::json!({"brief_id": brief.id}),
                ),
            },
        )
        .await
        .unwrap();

    assert!(
        !test_runtime
            .runtime
            .maybe_emit_pending_system_tick(None)
            .await
            .unwrap(),
        "before any post-brief update, static unfinished todo must stay suppressed"
    );

    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let updated = test_runtime
        .runtime
        .update_work_item_fields(
            active.id.clone(),
            None,
            None,
            None,
            Some(vec![
                TodoItem {
                    text: "initial step".to_string(),
                    state: TodoItemState::Completed,
                },
                TodoItem {
                    text: "finish remaining implementation".to_string(),
                    state: TodoItemState::InProgress,
                },
            ]),
            None,
        )
        .await
        .unwrap();

    // Even if a subsequent post-dispatch refs refresh bumps the revision again,
    // the substantive work_item_written after the result brief must remain a signal.
    let mut with_refs = updated.clone();
    with_refs.revision += 1;
    with_refs.updated_at = chrono::Utc::now() + chrono::Duration::milliseconds(5);
    with_refs.work_refs.push(crate::types::WorkItemRef {
        kind: crate::types::WorkItemRefKind::ToolExecution,
        ref_id: "tool_execution:tool-after-write:cmd".into(),
        title: Some("echo check".into()),
        reason: "command executed for this WorkItem".into(),
        status: crate::types::WorkItemRefStatus::Active,
        last_seen_at: with_refs.updated_at,
        source_ref: Some("tool_execution:tool-after-write:cmd".into()),
        metadata: serde_json::Map::new(),
    });
    persist_test_work_item_async(&test_runtime, &with_refs).await;
    test_runtime
        .runtime
        .inner
        .storage
        .append_event(&AuditEvent::legacy(
            "work_item_refs_updated",
            serde_json::json!({
                "agent_id": "default",
                "work_item_id": with_refs.id,
                "revision": with_refs.revision,
                "previous_ref_count": 0,
                "ref_count": 1,
            }),
        ))
        .unwrap();

    let emitted = test_runtime
        .runtime
        .maybe_emit_pending_system_tick(None)
        .await
        .unwrap();
    assert!(
        emitted,
        "a todo update committed after the result brief must keep continue_active eligible"
    );
    let ticks = get_emitted_system_ticks(&test_runtime);
    assert_eq!(ticks.len(), 1);
    assert_eq!(ticks[0].1["reason"].as_str(), Some("continue_active"));
}

#[test]
fn continue_active_suppressed_after_read_only_refs_update_beyond_recent_event_window() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);

    let mut active = add_current_work_item(&test_runtime, "wi-active", "active-target");
    active.revision += 1;
    active.todo_list = vec![
        TodoItem {
            text: "await external review".to_string(),
            state: TodoItemState::InProgress,
        },
        TodoItem {
            text: "follow up".to_string(),
            state: TodoItemState::Pending,
        },
    ];
    active.updated_at = chrono::Utc::now() - chrono::Duration::seconds(5);
    persist_test_work_item(&test_runtime, &active);

    let brief = append_result_brief_for_work_item(&test_runtime, &active.id, "Checked status.");

    // Simulate post-dispatch refresh_current_work_item_refs running after result_brief.
    active.revision += 1;
    active.updated_at = brief.created_at + chrono::Duration::milliseconds(20);
    active.work_refs.push(crate::types::WorkItemRef {
        kind: crate::types::WorkItemRefKind::ToolExecution,
        ref_id: "tool_execution:readonly-1:cmd".into(),
        title: Some("gh pr view 5832".into()),
        reason: "command executed for this WorkItem".into(),
        status: crate::types::WorkItemRefStatus::Active,
        last_seen_at: active.updated_at,
        source_ref: Some("tool_execution:readonly-1:cmd".into()),
        metadata: serde_json::Map::new(),
    });
    persist_test_work_item(&test_runtime, &active);
    test_runtime
        .runtime
        .inner
        .storage
        .append_event(&AuditEvent::legacy(
            "work_item_refs_updated",
            serde_json::json!({
                "agent_id": "default",
                "work_item_id": active.id,
                "revision": active.revision,
                "previous_ref_count": 0,
                "ref_count": 1,
            }),
        ))
        .unwrap();

    let rt = tokio::runtime::Runtime::new().unwrap();
    for generation in [602_u64, 603_u64] {
        set_work_item_generation(&test_runtime, &active.id, generation);
        assert!(
            !rt.block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
                .unwrap(),
            "post-brief work_item_refs_updated alone must not trigger continue_active at generation {generation}"
        );
    }

    // Push the refs-updated event out of the 512-event recent scan window and
    // verify the persisted DB fallback still recognizes the refs-only revision.
    let filler_events = (0..(CONTINUE_ACTIVE_SIGNAL_SCAN_LIMIT + 8))
        .map(|idx| AuditEvent::legacy("diagnostic_heartbeat", serde_json::json!({ "seq": idx })))
        .collect::<Vec<_>>();
    test_runtime
        .runtime
        .inner
        .storage
        .append_events(&filler_events)
        .unwrap();

    set_work_item_generation(&test_runtime, &active.id, 604);
    assert!(
        !rt.block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
            .unwrap(),
        "aging work_item_refs_updated out of the recent-events window must not re-arm continue_active"
    );
    assert!(get_emitted_system_ticks(&test_runtime).is_empty());
}

#[test]
fn continue_active_preserved_for_multi_step_tool_progress_and_task_result_after_result() {
    let test_runtime = test_runtime();
    set_agent_idle(&test_runtime);

    let mut active = add_current_work_item(&test_runtime, "wi-active", "active-target");
    active.revision += 1;
    active.todo_list = vec![TodoItem {
        text: "step 1".to_string(),
        state: TodoItemState::InProgress,
    }];
    active.updated_at = chrono::Utc::now() - chrono::Duration::seconds(5);
    persist_test_work_item(&test_runtime, &active);
    let first_brief =
        append_result_brief_for_work_item(&test_runtime, &active.id, "Initial status.");

    let rt = tokio::runtime::Runtime::new().unwrap();
    assert!(
        !rt.block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
            .unwrap(),
        "unchanged work item with no post-brief progress should be suppressed"
    );

    // Multi-step execution: a tool ran after the earlier brief with no newer result brief.
    let tool_at = first_brief.created_at + chrono::Duration::milliseconds(25);
    let tool = crate::types::ToolExecutionRecord {
        id: "tool-step-2".into(),
        agent_id: "default".into(),
        work_item_id: Some(active.id.clone()),
        turn_index: 2,
        turn_id: Some("turn-2".into()),
        tool_name: "ExecCommand".into(),
        created_at: tool_at,
        completed_at: Some(tool_at),
        duration_ms: 5,
        authority_class: AuthorityClass::RuntimeInstruction,
        status: crate::types::ToolExecutionStatus::Success,
        input: serde_json::json!({"cmd": "cargo check"}),
        output: serde_json::json!({"ok": true}),
        summary: "cargo check succeeded".into(),
        call_binding: None,
        invocation_surface: None,
    };
    rt.block_on(test_runtime.runtime.persist_tool_execution_evidence(&tool))
        .unwrap();

    assert!(
        rt.block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
            .unwrap(),
        "a tool execution after the latest result brief must keep continue_active eligible"
    );

    // Clear the emitted tick from the queue, record a newer result brief after the tool,
    // and verify a newer TaskResult also restores continue_active eligibility.
    publish_fixture_state(&test_runtime, |owner| {
        owner.queue.clear();
    });
    let mut second_brief =
        BriefRecord::new("default", BriefKind::Result, "Step 2 reported.", None, None);
    second_brief.work_item_id = Some(active.id.clone());
    second_brief.created_at = tool_at.max(chrono::Utc::now()) + chrono::Duration::milliseconds(50);
    rt.block_on(test_runtime.runtime.persist_prepared_evidence(
        crate::runtime_db::prepared_input_evidence::InputEvidenceWrite::BriefCreated {
            brief: second_brief.clone(),
            event: AuditEvent::legacy(
                "brief_created",
                serde_json::json!({"brief_id": second_brief.id}),
            ),
        },
    ))
    .unwrap();
    set_work_item_generation(&test_runtime, &active.id, 3);
    assert!(
        !rt.block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
            .unwrap(),
        "once a newer result brief covers the tool execution, continue_active should suppress again"
    );

    let mut task_result = MessageEnvelope::new(
        "default",
        MessageKind::TaskResult,
        MessageOrigin::Task {
            task_id: "child-task-1".into(),
        },
        AuthorityClass::IntegrationSignal,
        Priority::Normal,
        MessageBody::Text {
            text: "child task completed".into(),
        },
    );
    task_result.created_at = second_brief.created_at + chrono::Duration::milliseconds(25);
    persist_fixture_message(&test_runtime, &task_result);

    assert!(
        rt.block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
            .unwrap(),
        "a newer TaskResult must keep continue_active eligible"
    );
}

struct ReadOnlyThenTextScriptedProvider {
    calls: tokio::sync::Mutex<usize>,
}

#[async_trait::async_trait]
impl crate::provider::AgentProvider for ReadOnlyThenTextScriptedProvider {
    async fn complete_turn(
        &self,
        _request: crate::provider::ProviderTurnRequest,
    ) -> Result<crate::provider::ProviderTurnResponse> {
        let mut calls = self.calls.lock().await;
        *calls += 1;
        let blocks = match *calls {
            // Turn 1: one read-only ExecCommand (causes refresh_current_work_item_refs),
            // then a plain result brief with no WaitFor and no UpdateWorkItem.
            1 => vec![crate::provider::ModelBlock::ToolUse {
                id: "ro-check-1".into(),
                name: "ExecCommand".into(),
                input: serde_json::json!({
                    "cmd": "printf 'status-ok'",
                    "shell": "sh"
                }),
                kind: crate::provider::ModelToolCallKind::Function,
                provider_data: None,
            }],
            2 => vec![crate::provider::ModelBlock::Text {
                text: "Checked status with read-only command.".into(),
            }],
            // Turn 2 (after explicit WaitFor expiry): plain result brief only,
            // no tools, no refs update, no WaitFor.
            3 => vec![crate::provider::ModelBlock::Text {
                text: "Rechecked after wait expiry.".into(),
            }],
            // Turn 3 (after new operator prompt): plain result brief.
            _ => vec![crate::provider::ModelBlock::Text {
                text: "Handled new operator message.".into(),
            }],
        };
        Ok(crate::provider::ProviderTurnResponse {
            normalized_token_usage: None,
            blocks,
            stop_reason: None,
            input_tokens: 10,
            output_tokens: 10,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }
}

#[tokio::test]
async fn run_loop_suppresses_continue_active_across_idle_boundaries_with_and_without_read_only_tool_refs(
) {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let provider = Arc::new(ReadOnlyThenTextScriptedProvider {
        calls: tokio::sync::Mutex::new(0),
    });
    let runtime = RuntimeHandle::new_with_clock(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        ContextConfig::default(),
        Arc::new(crate::runtime::clock::SystemClock),
    )
    .unwrap();

    let work = runtime
        .create_work_item(
            "long-lived tracking work item".into(),
            None,
            None,
            vec![
                TodoItem {
                    text: "track PR A".into(),
                    state: TodoItemState::InProgress,
                },
                TodoItem {
                    text: "track PR B".into(),
                    state: TodoItemState::InProgress,
                },
                TodoItem {
                    text: "summarize".into(),
                    state: TodoItemState::Pending,
                },
            ],
        )
        .await
        .unwrap();
    runtime.pick_work_item(work.id.clone()).await.unwrap();

    let wait_until_asleep_with_calls =
        |runtime: RuntimeHandle,
         provider: Arc<ReadOnlyThenTextScriptedProvider>,
         expected_calls: usize| async move {
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    let state = runtime.agent_state().await.unwrap();
                    let calls = *provider.calls.lock().await;
                    if calls >= expected_calls
                        && state.current_run_id.is_none()
                        && state.status == AgentStatus::Asleep
                    {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("runtime should finish turn and settle into asleep idle posture");
        };

    let runtime_task = tokio::spawn(runtime.clone().run());

    // Turn 1: operator prompt triggers a read-only ExecCommand + Result brief (no WaitFor),
    // causing post-dispatch work_item_refs_updated after result_brief.created_at.
    let mut initial = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "check current status".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    initial.work_item_id = Some(work.id.clone());
    runtime.enqueue(initial).await.unwrap();

    wait_until_asleep_with_calls(runtime.clone(), provider.clone(), 2).await;

    // Confirm post-dispatch refs refresh actually incremented revision and emitted audit event.
    let after_turn_1 = runtime.latest_work_item(&work.id).await.unwrap().unwrap();
    assert!(
        after_turn_1.revision > work.revision,
        "read-only ExecCommand turn should have refreshed work_refs"
    );
    assert!(
        runtime
            .storage()
            .read_recent_events(100)
            .unwrap()
            .iter()
            .any(|event| {
                event.kind == "work_item_refs_updated"
                    && event.data["work_item_id"].as_str() == Some(work.id.as_str())
                    && event.data["revision"].as_u64() == Some(after_turn_1.revision)
            }),
        "turn 1 should record work_item_refs_updated for the read-only tool"
    );

    // Repeatedly wake the idle loop past the one-shot model-reentry suppression;
    // continue_active must stay suppressed with zero extra provider calls.
    for _ in 0..3 {
        runtime.inner.notify.notify_one();
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }
    assert_eq!(
        *provider.calls.lock().await,
        2,
        "read-only tool refs update + unchanged unfinished todos must not trigger immediate continue_active"
    );

    // Turn 2: explicit WaitFor expiry wakes promptly; provider returns text-only result
    // without tools, refs update, or a new WaitFor.
    runtime
        .register_wait_for(
            "default",
            Some(work.id.clone()),
            WaitForWakeKind::External,
            None,
            "recheck external task".into(),
            Some(0),
        )
        .await
        .unwrap();
    runtime.inner.notify.notify_one();
    wait_until_asleep_with_calls(runtime.clone(), provider.clone(), 3).await;

    let after_turn_2 = runtime.latest_work_item(&work.id).await.unwrap().unwrap();
    for _ in 0..3 {
        runtime.inner.notify.notify_one();
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }
    assert_eq!(
        *provider.calls.lock().await,
        3,
        "text-only result after wait expiry with unchanged unfinished todos must not re-dispatch continue_active"
    );
    assert_eq!(
        runtime
            .latest_work_item(&work.id)
            .await
            .unwrap()
            .unwrap()
            .revision,
        after_turn_2.revision
    );

    // Turn 3: a real operator message still wakes and runs promptly.
    let mut followup = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "new operator instruction".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::HttpControlPrompt,
        AdmissionContext::ControlAuthenticated,
    );
    followup.work_item_id = Some(work.id.clone());
    runtime.enqueue(followup).await.unwrap();
    wait_until_asleep_with_calls(runtime.clone(), provider.clone(), 4).await;

    runtime_task.abort();

    let events = runtime.storage().read_recent_events(200).unwrap();
    let continue_active_emitted = events.iter().any(|event| {
        event.kind == "system_tick_emitted"
            && event.data["subsystem"].as_str() == Some("work_queue")
            && event.data["work_queue"]["reason"].as_str() == Some("continue_active")
    });
    assert!(
        !continue_active_emitted,
        "no continue_active tick should have been emitted across idle boundaries"
    );
    assert!(
        events.iter().any(|event| {
            event.kind == "system_tick_suppressed"
                && event.data["reason"].as_str() == Some("no_new_signal_after_result_brief")
                && event.data["work_item_id"].as_str() == Some(work.id.as_str())
        }),
        "idle suppression must record structured no_new_signal_after_result_brief evidence"
    );
}

struct ClearBlockerThenContinueScriptedProvider {
    work_item_id: String,
    calls: tokio::sync::Mutex<usize>,
}

#[async_trait::async_trait]
impl crate::provider::AgentProvider for ClearBlockerThenContinueScriptedProvider {
    async fn complete_turn(
        &self,
        _request: crate::provider::ProviderTurnRequest,
    ) -> Result<crate::provider::ProviderTurnResponse> {
        let mut calls = self.calls.lock().await;
        *calls += 1;
        let blocks = match *calls {
            // Wake turn: clear the external wait via PickWorkItem(clear_blocker=true),
            // then end the wake turn with a non-final acknowledgement brief.
            1 => vec![crate::provider::ModelBlock::ToolUse {
                id: "pick-unblock-1".into(),
                name: crate::tool::names::PICK_WORK_ITEM.into(),
                input: serde_json::json!({
                    "work_item_id": self.work_item_id,
                    "clear_blocker": true,
                    "reason": "external inbox wake received"
                }),
                kind: crate::provider::ModelToolCallKind::Function,
                provider_data: None,
            }],
            2 => vec![crate::provider::ModelBlock::Text {
                text: "Resumed waiting WorkItem after external inbox wake.".into(),
            }],
            // Independent continue_active continuation turn: returns a plain result
            // brief without WaitFor or todo progress; must not trigger a second loop.
            _ => vec![crate::provider::ModelBlock::Text {
                text: "Continuation turn checked status with no new progress.".into(),
            }],
        };
        Ok(crate::provider::ProviderTurnResponse {
            normalized_token_usage: None,
            blocks,
            stop_reason: None,
            input_tokens: 10,
            output_tokens: 10,
            cache_usage: None,
            provider_message_id: None,
            provider_request_id: None,
            request_diagnostics: None,
        })
    }
}

#[tokio::test]
async fn run_loop_resumes_continue_active_after_pick_work_item_clear_blocker_then_suppresses_no_progress(
) {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let probe = RuntimeHandle::new_with_clock(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        ContextConfig::default(),
        Arc::new(crate::runtime::clock::SystemClock),
    )
    .unwrap();
    let work = probe
        .create_work_item(
            "external wait resume work item".into(),
            None,
            None,
            vec![
                TodoItem {
                    text: "external-wait".into(),
                    state: TodoItemState::Pending,
                },
                TodoItem {
                    text: "external-complete".into(),
                    state: TodoItemState::Pending,
                },
            ],
        )
        .await
        .unwrap();
    probe.pick_work_item(work.id.clone()).await.unwrap();
    probe
        .register_wait_for(
            "default",
            Some(work.id.clone()),
            WaitForWakeKind::External,
            Some("docker-e2e:resume".into()),
            "waiting for external inbox wake".into(),
            None,
        )
        .await
        .unwrap();
    drop(probe);

    let provider = Arc::new(ClearBlockerThenContinueScriptedProvider {
        work_item_id: work.id.clone(),
        calls: tokio::sync::Mutex::new(0),
    });
    let runtime = RuntimeHandle::new_with_clock(
        "default",
        dir.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        provider.clone(),
        "default".into(),
        ContextConfig::default(),
        Arc::new(crate::runtime::clock::SystemClock),
    )
    .unwrap();

    let runtime_task = tokio::spawn(runtime.clone().run());

    // Deliver an agent-bound wake hint (like external inbox wake) while the WorkItem is waiting.
    let mut wake_msg = MessageEnvelope::new(
        "default",
        MessageKind::SystemTick,
        MessageOrigin::System {
            subsystem: "wake_hint".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Next,
        MessageBody::Text {
            text: "wake hint: external inbox wake".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );
    wake_msg.metadata = Some(serde_json::json!({
        "wake_hint": {
            "idempotency_key": "wake_hint:test:external_resume",
            "reason": "inbox wake: external event",
            "source": "inbox_wake_bridge"
        }
    }));
    runtime.enqueue(wake_msg).await.unwrap();

    // Expect 2 calls for the wake turn (PickWorkItem + ack brief) plus 1 call for
    // the independent continue_active continuation turn = 3 calls total.
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let state = runtime.agent_state().await.unwrap();
            let calls = *provider.calls.lock().await;
            if calls >= 3 && state.current_run_id.is_none() && state.status == AgentStatus::Asleep {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("clearing a blocker via PickWorkItem must allow the independent continue_active turn");

    // Once the continuation turn itself ends with a result brief and no progress,
    // repeated idle wakeups must suppress further continue_active ticks.
    for _ in 0..3 {
        runtime.inner.notify.notify_one();
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }
    assert_eq!(
        *provider.calls.lock().await,
        3,
        "after the independent continuation turn emits a no-progress result brief, continue_active must suppress"
    );

    runtime_task.abort();

    let events = runtime.storage().read_recent_events(200).unwrap();
    let continue_active_ticks = events
        .iter()
        .filter(|event| {
            event.kind == "system_tick_emitted"
                && event.data["subsystem"].as_str() == Some("work_queue")
                && event.data["work_queue"]["reason"].as_str() == Some("continue_active")
                && event.data["work_queue"]["work_item_id"].as_str() == Some(work.id.as_str())
        })
        .count();
    assert_eq!(
        continue_active_ticks, 1,
        "expected exactly one independent continue_active tick after blocker clearance"
    );
    assert!(
        events.iter().any(|event| {
            event.kind == "system_tick_suppressed"
                && event.data["reason"].as_str() == Some("no_new_signal_after_result_brief")
                && event.data["work_item_id"].as_str() == Some(work.id.as_str())
        }),
        "post-continuation idle suppression must record no_new_signal_after_result_brief"
    );
}

#[test]
fn restart_ordering_no_tick_when_ineligible_status() {
    let test_runtime = test_runtime();

    // ineligible status suppresses idle tick emission
    set_agent_live_running(&test_runtime, "run-live");

    add_queued_work_item(&test_runtime, "wi-queued", "queued-target");

    let rt = tokio::runtime::Runtime::new().unwrap();
    let emitted = rt
        .block_on(test_runtime.runtime.maybe_emit_pending_system_tick(None))
        .unwrap();

    assert!(
        !emitted,
        "No tick should be emitted when agent is not in eligible status"
    );
}
