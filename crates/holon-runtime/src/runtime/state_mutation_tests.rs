use super::super::{
    mutation_owner::MutationOwnerError,
    scheduler_executor::{SchedulerDecisionExecutor, StaleRunProjectionBoundary},
};
use super::*;
use crate::runtime::tests::support::{context_config, CountingProvider};
use tempfile::{tempdir, TempDir};

#[tokio::test]
async fn mutation_entry_uses_published_state_without_adopting_private_cache_changes() -> Result<()>
{
    let harness = crate::runtime::tests::support::LifecycleHarness::new();
    let runtime = harness.runtime();
    runtime.await_initial_resources().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await?;
    drop(runtime.begin_mutation().await?);
    let published = runtime.inner.mutation_owner.capture()?.unwrap();
    {
        let mut cache = runtime.inner.agent.lock().await;
        cache.state.current_work_item_id = Some("unpublished-work".into());
        cache
            .state
            .working_memory
            .current_working_memory
            .current_work_item_id = Some("unpublished-work".into());
    }
    let mutation = runtime.begin_mutation().await?;
    assert_eq!(&mutation.state, published.state.as_ref());
    let captured = mutation.capture_published_root()?;
    assert_eq!(captured.state, published.state);
    assert_ne!(
        captured.state.current_work_item_id.as_deref(),
        Some("unpublished-work")
    );
    drop(mutation);
    assert_eq!(
        runtime
            .inner
            .agent
            .lock()
            .await
            .state
            .current_work_item_id
            .as_deref(),
        Some("unpublished-work"),
        "preparation must not repair the cache through an uncommitted write"
    );
    Ok(())
}

#[tokio::test]
async fn mutation_entry_prepares_missing_live_current_before_private_state_changes() -> Result<()> {
    let harness = crate::runtime::tests::support::LifecycleHarness::new();
    let runtime = harness.runtime();
    runtime.await_initial_resources().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await?;
    let (_, session) = runtime.begin_task_birth_session().await?;
    runtime
        .append_original_audit_event(AuditEvent::legacy("before-missing", serde_json::json!({})))
        .await?;
    let selection = {
        let mut mutation = runtime.begin_mutation().await?;
        let selection = mutation
            .current
            .as_ref()
            .unwrap()
            .query
            .as_ref()
            .unwrap()
            .selection
            .clone();
        mutation.current = None;
        mutation.install_transient().await?;
        selection
    };
    let missing = runtime.inner.mutation_owner.capture()?.unwrap();
    assert!(missing.current.is_none());
    let state = missing.state.clone();
    let generation = missing.token.generation;
    let mut mutation = runtime.begin_mutation().await?;
    let prepared = runtime.inner.mutation_owner.capture()?.unwrap();
    assert_eq!(prepared.state, state);
    assert!(prepared.token.generation > generation);
    let query = prepared.current.as_ref().unwrap().query.as_ref().unwrap();
    assert!(query.selection.covers(&selection));
    assert_eq!(
        runtime
            .capture_run_once(&session)?
            .events()
            .map(|event| event.kind.as_str())
            .collect::<Vec<_>>(),
        ["before-missing"]
    );
    mutation
        .append_original_audit_event(AuditEvent::legacy("after-missing", serde_json::json!({})))
        .await?;
    drop(mutation);
    assert_eq!(
        runtime
            .capture_run_once(&session)?
            .events()
            .map(|event| event.kind.as_str())
            .collect::<Vec<_>>(),
        ["before-missing", "after-missing"]
    );
    Ok(())
}

#[tokio::test]
async fn source_install_fences_operator_interjection_without_repeating_on_readback() {
    let harness = crate::runtime::tests::support::LifecycleHarness::new();
    let runtime = harness.runtime();
    let before = runtime
        .inner
        .operator_interjection_revision
        .load(Ordering::Acquire);
    let mut notified = Box::pin(runtime.inner.operator_interjection_notify.notified());
    notified.as_mut().enable();
    let message = MessageEnvelope::new(
        "default",
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: Some("control".into()),
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Interject,
        MessageBody::Text {
            text: "interrupt prepared continuation".into(),
        },
    )
    .with_admission(
        crate::types::MessageDeliverySurface::HttpControlPrompt,
        crate::types::AdmissionContext::ControlAuthenticated,
    );
    runtime.enqueue(message).await.unwrap();
    assert_eq!(
        runtime
            .inner
            .operator_interjection_revision
            .load(Ordering::Acquire),
        before + 1
    );
    tokio::time::timeout(std::time::Duration::from_secs(1), notified)
        .await
        .unwrap();
    {
        let mut mutation = runtime.begin_mutation().await.unwrap();
        mutation.install_transient().await.unwrap();
    }
    assert_eq!(
        runtime
            .inner
            .operator_interjection_revision
            .load(Ordering::Acquire),
        before + 1
    );
}

async fn stale_runtime() -> (RuntimeHandle, TempDir, TempDir) {
    let data = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        data.path().to_owned(),
        workspace.path().to_owned(),
        "http://127.0.0.1:7878".into(),
        Arc::new(CountingProvider {
            calls: Mutex::new(0),
            reply: "unused",
        }),
        "default".into(),
        context_config(),
    )
    .unwrap();
    {
        let mut agent = runtime.begin_mutation().await.unwrap();
        agent.state.status = AgentStatus::AwakeRunning;
        agent.state.current_run_id = Some("stale-run".into());
        agent.persist_state(&runtime.inner.storage).await.unwrap();
    }
    (runtime, data, workspace)
}

#[tokio::test]
async fn publication_failure_recovers_without_rewriting_or_repeating_audit() {
    let (runtime, _data, _workspace) = stale_runtime().await;
    let (_births, current_session) = runtime.begin_task_birth_session().await.unwrap();
    runtime.inject_next_transition_fault(TransitionFaultPoint::BeforeCacheUpdate);
    let error = SchedulerDecisionExecutor::new(&runtime)
        .reconcile_stale_run_projection(StaleRunProjectionBoundary::RunLoopPoll)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("committed but publication"));
    assert!(matches!(
        runtime.inner.mutation_owner.capture(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
    let committed = runtime
        .inner
        .runtime_db
        .agent_states()
        .latest("default")
        .unwrap()
        .unwrap();
    assert_eq!(committed.status, AgentStatus::AwakeIdle);
    assert_eq!(
        runtime
            .inner
            .agent
            .lock()
            .await
            .state
            .current_run_id
            .as_deref(),
        Some("stale-run")
    );
    let events = runtime.storage().read_recent_events(100).unwrap();
    runtime.reconcile_posture_observation().await.unwrap();
    let published = runtime.inner.mutation_owner.capture().unwrap().unwrap();
    assert_eq!(published.state.as_ref(), &committed);
    assert_eq!(runtime.inner.agent.lock().await.state, committed);
    assert_eq!(runtime.storage().read_recent_events(100).unwrap(), events);
    let current = runtime.capture_run_once(&current_session).unwrap();
    assert_eq!(
        current
            .events()
            .filter(|event| event.kind == "scheduler_stale_run_projection_recovered")
            .count(),
        1
    );
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .agent_states()
            .latest("default")
            .unwrap()
            .unwrap(),
        committed
    );
}

#[tokio::test]
async fn unknown_operation_stays_fenced_and_does_not_replay_against_latest_state() {
    let (runtime, _data, _workspace) = stale_runtime().await;
    {
        let mut reservation = runtime.inner.mutation_owner.reserve().await.unwrap();
        reservation
            .begin("unknown-original-operation".into())
            .unwrap();
    }
    let before = runtime
        .inner
        .runtime_db
        .agent_states()
        .latest("default")
        .unwrap()
        .unwrap();
    let events = runtime.storage().read_recent_events(100).unwrap();
    let error = SchedulerDecisionExecutor::new(&runtime)
        .reconcile_stale_run_projection(StaleRunProjectionBoundary::RunLoopPoll)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("outcome is unknown"));
    assert!(matches!(
        runtime.inner.mutation_owner.capture(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .agent_states()
            .latest("default")
            .unwrap()
            .unwrap(),
        before
    );
    assert_eq!(runtime.storage().read_recent_events(100).unwrap(), events);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_request_during_sql_wait_keeps_owned_commit_and_publication() {
    let (runtime, _data, _workspace) = stale_runtime().await;
    let blocker = rusqlite::Connection::open(runtime.inner.runtime_db.path()).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
    let caller = tokio::spawn({
        let runtime = runtime.clone();
        async move {
            SchedulerDecisionExecutor::new(&runtime)
                .reconcile_stale_run_projection(StaleRunProjectionBoundary::RunLoopPoll)
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if matches!(
                runtime.inner.mutation_owner.capture(),
                Err(MutationOwnerError::NeedsReconcile(_))
            ) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("worker must close its gate before entering blocked SQL");
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    blocker.execute_batch("ROLLBACK").unwrap();
    tokio::time::timeout(Duration::from_secs(5), runtime.join_idle_owned_tasks())
        .await
        .unwrap()
        .unwrap();
    let observation = runtime.inner.mutation_owner.capture().unwrap().unwrap();
    let durable = runtime
        .inner
        .runtime_db
        .agent_states()
        .latest("default")
        .unwrap()
        .unwrap();
    assert_eq!(observation.state.as_ref(), &durable);
    assert_eq!(durable.status, AgentStatus::AwakeIdle);
    assert_eq!(runtime.inner.agent.lock().await.state, durable);
    assert_eq!(
        runtime
            .storage()
            .read_recent_events(100)
            .unwrap()
            .iter()
            .filter(|e| e.kind == "scheduler_stale_run_projection_recovered")
            .count(),
        1
    );
}

#[tokio::test]
async fn concurrent_stale_recovery_requests_commit_only_once() {
    let (runtime, _data, _workspace) = stale_runtime().await;
    let baseline_generation = runtime
        .inner
        .mutation_owner
        .capture()
        .unwrap()
        .unwrap()
        .token
        .generation;
    let executor = SchedulerDecisionExecutor::new(&runtime);
    let (first, second) = tokio::join!(
        executor.reconcile_stale_run_projection(StaleRunProjectionBoundary::RunLoopPoll),
        executor.reconcile_stale_run_projection(StaleRunProjectionBoundary::WakeHintSubmission)
    );
    first.unwrap();
    second.unwrap();
    assert_eq!(
        runtime
            .inner
            .mutation_owner
            .capture()
            .unwrap()
            .unwrap()
            .token
            .generation,
        baseline_generation + 1
    );
    assert_eq!(
        runtime
            .storage()
            .read_recent_events(100)
            .unwrap()
            .iter()
            .filter(|e| e.kind == "scheduler_stale_run_projection_recovered")
            .count(),
        1
    );
}

#[tokio::test]
async fn runtime_failure_cleanup_cannot_overwrite_a_committed_unpublished_posture() {
    let (runtime, _data, _workspace) = stale_runtime().await;
    runtime.inject_next_transition_fault(TransitionFaultPoint::BeforeCacheUpdate);
    let error = SchedulerDecisionExecutor::new(&runtime)
        .reconcile_stale_run_projection(StaleRunProjectionBoundary::RunLoopPoll)
        .await
        .unwrap_err();
    let committed = runtime
        .inner
        .runtime_db
        .agent_states()
        .latest("default")
        .unwrap()
        .unwrap();
    runtime.record_runtime_loop_failure(&error).await;
    let cleaned = runtime
        .inner
        .runtime_db
        .agent_states()
        .latest("default")
        .unwrap()
        .unwrap();
    assert_eq!(cleaned.status, committed.status);
    assert_eq!(cleaned.current_run_id, committed.current_run_id);
    assert!(cleaned.last_runtime_failure.is_some());
    assert_eq!(runtime.inner.agent.lock().await.state, cleaned);
    assert_eq!(
        runtime
            .inner
            .mutation_owner
            .capture()
            .unwrap()
            .unwrap()
            .state
            .as_ref(),
        &cleaned
    );
}

#[tokio::test]
async fn mutation_drain_closes_registration_and_waits_for_every_task_after_a_failure() {
    let (runtime, _data, _workspace) = stale_runtime().await;
    runtime
        .spawn_owned_mutation(async {
            panic!("injected mutation worker failure");
        })
        .unwrap();
    let (release, pending) = tokio::sync::oneshot::channel();
    runtime
        .spawn_owned_mutation(async move {
            pending.await.unwrap();
        })
        .unwrap();
    let mut draining = Box::pin(runtime.join_owned_mutations());
    assert!(futures_util::poll!(&mut draining).is_pending());
    let mut concurrent_drain = Box::pin(runtime.join_owned_mutations());
    assert!(futures_util::poll!(&mut concurrent_drain).is_pending());
    assert!(runtime
        .spawn_owned_mutation(async {
            panic!("must never be spawned");
        })
        .is_err());
    release.send(()).unwrap();
    assert!(draining.await.is_err());
    concurrent_drain.await.unwrap();
    assert!(runtime
        .inner
        .mutation_tasks
        .lock()
        .unwrap()
        .handles
        .is_empty());
}

#[tokio::test]
async fn cancelled_drainer_keeps_pending_handles_for_the_next_drainer() {
    let (runtime, _data, _workspace) = stale_runtime().await;
    let (release, pending) = tokio::sync::oneshot::channel();
    runtime
        .spawn_owned_mutation(async move {
            pending.await.unwrap();
        })
        .unwrap();
    let drainer = tokio::spawn({
        let runtime = runtime.clone();
        async move { runtime.join_owned_mutations().await }
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let moved = {
                let tasks = runtime.inner.mutation_tasks.lock().unwrap();
                tasks.closed && tasks.handles.is_empty()
            };
            if moved {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    drainer.abort();
    assert!(drainer.await.unwrap_err().is_cancelled());
    assert!(!runtime.inner.mutation_tasks.lock().unwrap().all_finished());
    let mut next = Box::pin(runtime.join_owned_mutations());
    assert!(futures_util::poll!(&mut next).is_pending());
    release.send(()).unwrap();
    next.await.unwrap();
}

#[tokio::test]
async fn legacy_shutdown_cannot_overwrite_a_committed_unpublished_posture() {
    let (runtime, _data, _workspace) = stale_runtime().await;
    runtime.inject_next_transition_fault(TransitionFaultPoint::BeforeCacheUpdate);
    SchedulerDecisionExecutor::new(&runtime)
        .reconcile_stale_run_projection(StaleRunProjectionBoundary::RunLoopPoll)
        .await
        .unwrap_err();
    let committed = runtime
        .inner
        .runtime_db
        .agent_states()
        .latest("default")
        .unwrap()
        .unwrap();
    assert_eq!(committed.status, AgentStatus::AwakeIdle);
    runtime.request_service_shutdown().await.unwrap();
    let cleaned = runtime
        .inner
        .runtime_db
        .agent_states()
        .latest("default")
        .unwrap()
        .unwrap();
    assert_eq!(cleaned.status, committed.status);
    assert_eq!(cleaned.current_run_id, committed.current_run_id);
    assert_eq!(runtime.inner.agent.lock().await.state, cleaned);
    assert_eq!(
        runtime
            .inner
            .mutation_owner
            .capture()
            .unwrap()
            .unwrap()
            .state
            .as_ref(),
        &cleaned
    );
}

#[tokio::test]
async fn legacy_force_write_cannot_bypass_an_unknown_posture_operation() {
    let (runtime, _data, _workspace) = stale_runtime().await;
    {
        let mut reservation = runtime.inner.mutation_owner.reserve().await.unwrap();
        reservation
            .begin("unknown-before-legacy-force-write".into())
            .unwrap();
    }
    let before = runtime
        .inner
        .runtime_db
        .agent_states()
        .latest("default")
        .unwrap()
        .unwrap();
    {
        let mut agent = runtime.inner.agent.lock().await;
        agent.state.status = AgentStatus::Stopped;
        agent.state.pending = 42;
        let error = agent.persist_state(&runtime.inner.storage).unwrap_err();
        assert!(error.downcast_ref::<MutationOwnerError>().is_some());
        assert_eq!(agent.state, before);
    }
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .agent_states()
            .latest("default")
            .unwrap()
            .unwrap(),
        before
    );
    assert!(matches!(
        runtime.inner.mutation_owner.capture(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
}

#[tokio::test]
async fn bootstrap_restores_known_posture_before_legacy_force_writes() {
    let (runtime, _data, _workspace) = stale_runtime().await;
    runtime.inject_next_transition_fault(TransitionFaultPoint::BeforeCacheUpdate);
    SchedulerDecisionExecutor::new(&runtime)
        .reconcile_stale_run_projection(StaleRunProjectionBoundary::RunLoopPoll)
        .await
        .unwrap_err();
    runtime
        .inner
        .shutdown_requested
        .store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(5), runtime.clone().run())
        .await
        .unwrap()
        .unwrap();
    assert!(runtime.inner.mutation_owner.capture().unwrap().is_some());
    let persisted = runtime
        .inner
        .runtime_db
        .agent_states()
        .latest("default")
        .unwrap()
        .unwrap();
    assert_eq!(persisted.status, AgentStatus::AwakeIdle);
    assert_eq!(runtime.inner.agent.lock().await.state, persisted);
}

#[tokio::test]
async fn transient_abort_intent_is_private_until_explicit_install() {
    let (runtime, _data, _workspace) = stale_runtime().await;
    let token = CancellationToken::new();
    let reason = Arc::new(StdMutex::new("running".to_owned()));
    {
        let mut agent = runtime.inner.agent.lock().await;
        agent.current_run_abort = Some(CurrentRunAbortHandle {
            run_id: "stale-run".into(),
            token: token.clone(),
            reason: reason.clone(),
        });
    }
    {
        let mut mutation = runtime.begin_mutation().await.unwrap();
        mutation.defer_abort_current_run("operator_aborted");
        assert!(!token.is_cancelled());
        assert_eq!(*reason.lock().unwrap(), "running");
    }
    assert!(!token.is_cancelled());
    let mut mutation = runtime.begin_mutation().await.unwrap();
    mutation.defer_abort_current_run("operator_aborted");
    mutation
        .persist_state(&runtime.inner.storage)
        .await
        .unwrap();
    assert!(token.is_cancelled());
    assert_eq!(*reason.lock().unwrap(), "operator_aborted");
}

#[tokio::test]
async fn whole_row_no_change_does_not_borrow_an_external_ack_or_install_candidate() {
    let (runtime, _data, _workspace) = stale_runtime().await;
    let mut mutation = runtime.begin_mutation().await.unwrap();
    let before = mutation.state.clone();
    let mut externally_persisted = before.clone();
    externally_persisted.total_input_tokens += 17;
    runtime
        .storage()
        .write_agent_for_fixture(&externally_persisted)
        .unwrap();
    mutation.state = externally_persisted.clone();
    mutation.queue.clear();
    let error = mutation
        .persist_state(&runtime.inner.storage)
        .await
        .unwrap_err();
    assert!(error
        .downcast_ref::<crate::runtime_db::RuntimeStateTransitionConflict>()
        .is_some());
    assert_eq!(runtime.inner.agent.lock().await.state, before);
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .agent_states()
            .latest("default")
            .unwrap()
            .unwrap(),
        externally_persisted
    );
    assert!(runtime.inner.mutation_owner.capture().is_ok());
    drop(mutation);
    assert!(runtime
        .refresh_enqueue_agent_state_baseline("default")
        .await
        .unwrap());
    assert_eq!(runtime.inner.agent.lock().await.state, externally_persisted);
}

#[tokio::test]
async fn candidate_identity_change_is_rejected_before_sql_and_keeps_gate_open() {
    let (runtime, _data, _workspace) = stale_runtime().await;
    let before = runtime.inner.agent.lock().await.state.clone();
    let events = runtime.storage().read_recent_events(100).unwrap();
    let mut mutation = runtime.begin_mutation().await.unwrap();
    mutation.state.id = "other-agent".into();
    let error = mutation.persist_state(runtime.storage()).await.unwrap_err();
    assert!(error
        .to_string()
        .contains("cannot write agent state for `other-agent`"));
    assert!(runtime.inner.mutation_owner.capture().is_ok());
    assert_eq!(runtime.inner.agent.lock().await.state, before);
    assert!(runtime
        .runtime_db()
        .agent_states()
        .latest("other-agent")
        .unwrap()
        .is_none());
    assert_eq!(runtime.storage().read_recent_events(100).unwrap(), events);
}

#[tokio::test]
async fn cold_metadata_group_recovers_without_inventing_a_child_state_or_repeating_sql() {
    let (runtime, _data, _workspace) = stale_runtime().await;
    let child = runtime
        .inner
        .standalone_related_mutation_owners
        .current_owner("cold-child", 1)
        .unwrap();
    let mut mutation = runtime
        .begin_mutation_with_owners(vec![runtime.inner.mutation_owner.clone(), child.clone()])
        .await
        .unwrap();
    mutation.state.total_output_tokens += 23;
    let expected = mutation.state.clone();
    runtime.inject_next_transition_fault(TransitionFaultPoint::BeforeCacheUpdate);
    let error = mutation.persist_state(runtime.storage()).await.unwrap_err();
    assert!(
        matches!(
            runtime.inner.mutation_owner.capture(),
            Err(MutationOwnerError::NeedsReconcile(_))
        ),
        "expected a committed publication fault, got {error:#}"
    );
    assert!(matches!(
        child.capture(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
    let child_recovery = mutation
        .reservations
        .iter()
        .find(|scope| scope.agent_id() == "cold-child")
        .unwrap()
        .recovery()
        .unwrap()
        .unwrap();
    assert!(
        matches!(child_recovery.known, Some(KnownCommit::Metadata(ref facts)) if facts.state.is_none())
    );
    drop(mutation);
    let events = runtime.storage().read_recent_events(100).unwrap();
    let recovered = runtime.begin_mutation().await.unwrap();
    assert_eq!(recovered.state, expected);
    drop(recovered);
    assert!(runtime.inner.mutation_owner.capture().is_ok());
    assert!(child.capture().unwrap().is_none());
    assert!(runtime
        .runtime_db()
        .agent_states()
        .latest("cold-child")
        .unwrap()
        .is_none());
    assert_eq!(runtime.storage().read_recent_events(100).unwrap(), events);
}

#[tokio::test]
async fn readonly_group_member_with_orphan_state_rejects_before_primary_commit() {
    let (runtime, _data, _workspace) = stale_runtime().await;
    let before = runtime.agent_state().await.unwrap();
    let child = runtime
        .inner
        .standalone_related_mutation_owners
        .current_owner("cold-child", 1)
        .unwrap();
    let orphan = AgentState::new("cold-child");
    runtime
        .runtime_db()
        .agent_states()
        .upsert_for_fixture(&orphan)
        .unwrap();
    let mut mutation = runtime
        .begin_mutation_with_owners(vec![runtime.inner.mutation_owner.clone(), child.clone()])
        .await
        .unwrap();
    mutation.state.total_output_tokens += 23;
    let error = mutation.persist_state(runtime.storage()).await.unwrap_err();
    assert!(format!("{error:#}").contains("State without a durable identity"));
    assert_eq!(
        runtime
            .runtime_db()
            .agent_states()
            .latest("default")
            .unwrap(),
        Some(before)
    );
    assert_eq!(
        runtime
            .runtime_db()
            .agent_states()
            .latest("cold-child")
            .unwrap(),
        Some(orphan)
    );
    assert!(runtime.inner.mutation_owner.capture().is_ok());
    assert!(child.capture().unwrap().is_none());
}

#[tokio::test]
async fn unknown_group_keeps_parent_and_absent_child_fenced() {
    let (runtime, _data, _workspace) = stale_runtime().await;
    let child = runtime
        .inner
        .standalone_related_mutation_owners
        .current_owner("cold-child", 1)
        .unwrap();
    let mut mutation = runtime
        .begin_mutation_with_owners(vec![runtime.inner.mutation_owner.clone(), child.clone()])
        .await
        .unwrap();
    let before = mutation.state.clone();
    let error = mutation
        .commit_transition("unknown-group".into(), |_scope| {
            Err(anyhow!("lost acknowledgement"))
        })
        .await
        .unwrap_err();
    assert!(error.to_string().contains("lost acknowledgement"));
    assert!(!mutation.reconcile_known_commit().await.unwrap());
    drop(mutation);
    assert!(runtime
        .reconcile_posture_observation()
        .await
        .unwrap_err()
        .to_string()
        .contains("outcome is unknown"));
    assert!(matches!(
        runtime.inner.mutation_owner.capture(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
    assert!(matches!(
        child.capture(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
    assert_eq!(runtime.inner.agent.lock().await.state, before);
}

#[tokio::test]
async fn definitely_rolled_back_group_opens_all_scopes_without_installing_candidate() {
    let (runtime, _data, _workspace) = stale_runtime().await;
    let child = runtime
        .inner
        .standalone_related_mutation_owners
        .current_owner("cold-child", 1)
        .unwrap();
    let mut mutation = runtime
        .begin_mutation_with_owners(vec![runtime.inner.mutation_owner.clone(), child.clone()])
        .await
        .unwrap();
    let before = mutation.state.clone();
    mutation.state.total_output_tokens += 29;
    runtime.inject_next_transition_fault(TransitionFaultPoint::BeforeCommit);
    mutation.persist_state(runtime.storage()).await.unwrap_err();
    assert!(runtime.inner.mutation_owner.capture().is_ok());
    assert!(child.capture().unwrap().is_none());
    assert_eq!(runtime.inner.agent.lock().await.state, before);
    assert_eq!(
        runtime
            .runtime_db()
            .agent_states()
            .latest("default")
            .unwrap()
            .unwrap(),
        before
    );
}

#[tokio::test]
async fn unchanged_input_commit_preserves_published_arc() {
    let (runtime, _data, _workspace) = stale_runtime().await;
    let mut mutation = runtime.begin_mutation().await.unwrap();
    let inputs = Arc::clone(mutation.input_evidence.as_ref().unwrap());
    let previous = mutation.committed_state().clone();
    let mut next = previous.clone();
    next.total_output_tokens += 11;
    let event = AuditEvent::legacy("unchanged_input_publication_fixture", serde_json::json!({}));
    let command = crate::runtime_db::transitions::AgentPostureTransitionCommand {
        agent_id: next.id.clone(),
        expected_incarnation: Some(runtime.inner.identity_incarnation),
        agent_state: crate::runtime_db::transitions::AgentStateMutation {
            expected: Some(Box::new(previous)),
            record: Box::new(next.clone()),
        },
        audit_events: vec![event.clone()],
        fault: None,
    };
    mutation
        .commit_transition(event.id.clone(), |scope| {
            let committed = runtime
                .inner
                .runtime_db
                .transitions_in_scope(scope)
                .commit_agent_posture(&command)?;
            assert!(committed.effects.input_evidence_delta.is_empty());
            Ok(committed)
        })
        .await
        .unwrap();
    assert!(Arc::ptr_eq(
        &inputs,
        mutation.input_evidence.as_ref().unwrap()
    ));
    drop(mutation);
    let installed = runtime.inner.mutation_owner.capture().unwrap().unwrap();
    assert_eq!(installed.state.as_ref(), &next);
    assert!(Arc::ptr_eq(
        &inputs,
        installed.input_evidence.as_ref().unwrap()
    ));
    assert_eq!(
        runtime
            .runtime_db()
            .agent_states()
            .latest("default")
            .unwrap(),
        Some(next)
    );
}

#[tokio::test]
async fn acknowledged_input_projection_error_keeps_known_state_and_original_effects() {
    use super::super::resident_input_evidence::{
        CommittedEvidenceRemoval, InputEvidenceFamily, InputEvidenceKey, InputEvidenceScope,
    };
    let (runtime, _data, _workspace) = stale_runtime().await;
    let mut mutation = runtime.begin_mutation().await.unwrap();
    assert!(mutation.input_evidence.is_some());
    let previous = mutation.committed_state().clone();
    let mut next = previous.clone();
    next.total_output_tokens += 11;
    let event = AuditEvent::legacy("input_projection_error_fixture", serde_json::json!({}));
    let command = crate::runtime_db::transitions::AgentPostureTransitionCommand {
        agent_id: next.id.clone(),
        expected_incarnation: Some(runtime.inner.identity_incarnation),
        agent_state: crate::runtime_db::transitions::AgentStateMutation {
            expected: Some(Box::new(previous)),
            record: Box::new(next.clone()),
        },
        audit_events: vec![event.clone()],
        fault: None,
    };
    let error = mutation
        .commit_transition(event.id.clone(), |scope| {
            let mut committed = runtime
                .inner
                .runtime_db
                .transitions_in_scope(scope)
                .commit_agent_posture(&command)?;
            committed
                .effects
                .input_evidence_delta
                .removals
                .push(CommittedEvidenceRemoval {
                    scope: InputEvidenceScope {
                        agent_id: "foreign-input".into(),
                        identity_incarnation: 1,
                    },
                    key: InputEvidenceKey::new(InputEvidenceFamily::Message, "never-installed"),
                    revision: 1,
                    previous_content_digest: None,
                });
            Ok(committed)
        })
        .await
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("committed; input publication requires preparation"));
    let recovery = mutation.reservations[mutation.primary_index]
        .recovery()
        .unwrap()
        .unwrap();
    let Some(KnownCommit::State {
        state,
        input_evidence: None,
        runtime: Some(facts),
        ..
    }) = recovery.known
    else {
        panic!("an acknowledged write must retain Known facts even when input projection fails");
    };
    assert_eq!(state.as_ref(), &next);
    assert_eq!(facts.effects.audit_events[0].id, event.id);
    drop(mutation);
    let events = runtime.storage().read_recent_events(100).unwrap();
    runtime.reconcile_posture_observation().await.unwrap();
    let root = runtime.inner.mutation_owner.capture().unwrap().unwrap();
    assert_eq!(root.state.as_ref(), &next);
    assert!(
        root.input_evidence.is_none(),
        "failed derived data remains explicitly unprepared"
    );
    assert_eq!(runtime.storage().read_recent_events(100).unwrap(), events);
    assert_eq!(
        runtime
            .runtime_db()
            .agent_states()
            .latest("default")
            .unwrap(),
        Some(next)
    );
}

#[tokio::test]
async fn acknowledged_work_delta_based_on_newer_revision_defers_to_named_preparation() {
    use crate::runtime::resident_work::{CommittedWorkDelta, WorkCaptureRequest};
    use std::collections::BTreeMap;

    let (runtime, _data, _workspace) = stale_runtime().await;
    let mut mutation = runtime.begin_mutation().await.unwrap();
    mutation
        .prepare_owner_work_request(&WorkCaptureRequest::current())
        .await
        .unwrap();
    let sql_revision = mutation
        .work
        .as_ref()
        .expect("prepared Work domain")
        .coverage()
        .revision;
    // A concurrent committed write advanced the Work domain after this owner
    // captured its projection, so the transaction below acknowledges a delta
    // based on revision sql_revision + 1 exactly as SQL would observe it.
    let mut concurrent_coverage = mutation
        .work
        .as_ref()
        .expect("prepared Work domain")
        .coverage()
        .clone();
    concurrent_coverage.revision = sql_revision + 1;
    let previous = mutation.committed_state().clone();
    let mut next = previous.clone();
    next.total_output_tokens += 11;
    let event = AuditEvent::legacy("concurrent_work_revision", serde_json::json!({}));
    let command = crate::runtime_db::transitions::AgentPostureTransitionCommand {
        agent_id: next.id.clone(),
        expected_incarnation: Some(runtime.inner.identity_incarnation),
        agent_state: crate::runtime_db::transitions::AgentStateMutation {
            expected: Some(Box::new(previous)),
            record: Box::new(next.clone()),
        },
        audit_events: vec![event.clone()],
        fault: None,
    };
    let committed = mutation
        .commit_transition(event.id.clone(), |scope| {
            let mut committed = runtime
                .inner
                .runtime_db
                .transitions_in_scope(scope)
                .commit_agent_posture(&command)?;
            committed.effects.work_delta = Some(CommittedWorkDelta {
                scope: scope.clone(),
                base_revision: sql_revision + 1,
                revision: sql_revision + 1,
                records: Vec::new(),
                removals: BTreeMap::new(),
                coverage: concurrent_coverage.clone(),
            });
            committed.effects.work_delta_requires_prepared_domain = true;
            Ok(committed)
        })
        .await
        .unwrap();
    assert!(
        committed.effects.work_delta.is_none(),
        "successful publication strips payload effects instead of returning the acknowledged delta"
    );
    assert!(
        mutation.work.is_none(),
        "a stale Work resident defers to a named full preparation"
    );
    drop(mutation);
    let root = runtime.inner.mutation_owner.capture().unwrap().unwrap();
    assert_eq!(root.state.as_ref(), &next);
    assert!(
        root.work.is_none(),
        "the stale Work projection stays explicitly unprepared"
    );
    assert_eq!(
        runtime
            .runtime_db()
            .agent_states()
            .latest("default")
            .unwrap(),
        Some(next.clone())
    );
    // The named full preparation republishes from the SQL truth at its own
    // current revision, never from the acknowledged stale-base delta.
    let mut reprepared = runtime.begin_mutation().await.unwrap();
    reprepared
        .prepare_owner_work_request(&WorkCaptureRequest::current())
        .await
        .unwrap();
    assert_eq!(
        reprepared
            .work
            .as_ref()
            .expect("re-prepared Work domain")
            .coverage()
            .revision,
        sql_revision
    );
}

/// #5044 deterministic red signature: after a concurrent committed write
/// drops the stale Work resident, a settlement-shaped Work read at the
/// published root must report the typed unprepared projection instead of a
/// string-only error, so the bounded re-preparation boundary can detect it.
#[tokio::test]
async fn settlement_work_read_reports_incomplete_live_after_committed_delta_drop() {
    use crate::runtime::resident_work::{CommittedWorkDelta, WorkCaptureRequest};
    use std::collections::BTreeMap;

    let (runtime, _data, _workspace) = stale_runtime().await;
    let mut mutation = runtime.begin_mutation().await.unwrap();
    mutation
        .prepare_owner_work_request(&WorkCaptureRequest::current())
        .await
        .unwrap();
    let sql_revision = mutation
        .work
        .as_ref()
        .expect("prepared Work domain")
        .coverage()
        .revision;
    let mut concurrent_coverage = mutation
        .work
        .as_ref()
        .expect("prepared Work domain")
        .coverage()
        .clone();
    concurrent_coverage.revision = sql_revision + 1;
    let previous = mutation.committed_state().clone();
    let mut next = previous.clone();
    next.total_output_tokens += 13;
    let event = AuditEvent::legacy("concurrent_work_revision_drop", serde_json::json!({}));
    let command = crate::runtime_db::transitions::AgentPostureTransitionCommand {
        agent_id: next.id.clone(),
        expected_incarnation: Some(runtime.inner.identity_incarnation),
        agent_state: crate::runtime_db::transitions::AgentStateMutation {
            expected: Some(Box::new(previous)),
            record: Box::new(next.clone()),
        },
        audit_events: vec![event.clone()],
        fault: None,
    };
    mutation
        .commit_transition(event.id.clone(), |scope| {
            let mut committed = runtime
                .inner
                .runtime_db
                .transitions_in_scope(scope)
                .commit_agent_posture(&command)?;
            committed.effects.work_delta = Some(CommittedWorkDelta {
                scope: scope.clone(),
                base_revision: sql_revision + 1,
                revision: sql_revision + 1,
                records: Vec::new(),
                removals: BTreeMap::new(),
                coverage: concurrent_coverage,
            });
            committed.effects.work_delta_requires_prepared_domain = true;
            Ok(committed)
        })
        .await
        .unwrap();
    assert!(
        mutation.work.is_none(),
        "the stale Work resident is explicitly dropped"
    );
    let error = mutation
        .capture_work(&WorkCaptureRequest::current())
        .expect_err("an unprepared Work projection must not read as complete");
    let is_incomplete_live = crate::runtime::state_mutation::work_read_incomplete(&error);
    assert!(
        is_incomplete_live,
        "the settlement read boundary must observe IncompleteLive, got {error:#}"
    );
}

/// #5044 green side: the settlement read boundary recovers the same dropped
/// resident with one bounded named re-preparation of the same request, never
/// from the acknowledged stale-base delta.
#[tokio::test]
async fn settlement_work_read_boundary_republishes_after_committed_delta_drop() {
    use crate::runtime::resident_work::{CommittedWorkDelta, WorkCaptureRequest};
    use std::collections::BTreeMap;

    let (runtime, _data, _workspace) = stale_runtime().await;
    let mut mutation = runtime.begin_mutation().await.unwrap();
    mutation
        .prepare_owner_work_request(&WorkCaptureRequest::current())
        .await
        .unwrap();
    let sql_revision = mutation
        .work
        .as_ref()
        .expect("prepared Work domain")
        .coverage()
        .revision;
    let mut concurrent_coverage = mutation
        .work
        .as_ref()
        .expect("prepared Work domain")
        .coverage()
        .clone();
    concurrent_coverage.revision = sql_revision + 1;
    let previous = mutation.committed_state().clone();
    let mut next = previous.clone();
    next.total_output_tokens += 17;
    let event = AuditEvent::legacy("concurrent_work_revision_boundary", serde_json::json!({}));
    let command = crate::runtime_db::transitions::AgentPostureTransitionCommand {
        agent_id: next.id.clone(),
        expected_incarnation: Some(runtime.inner.identity_incarnation),
        agent_state: crate::runtime_db::transitions::AgentStateMutation {
            expected: Some(Box::new(previous)),
            record: Box::new(next.clone()),
        },
        audit_events: vec![event.clone()],
        fault: None,
    };
    mutation
        .commit_transition(event.id.clone(), |scope| {
            let mut committed = runtime
                .inner
                .runtime_db
                .transitions_in_scope(scope)
                .commit_agent_posture(&command)?;
            committed.effects.work_delta = Some(CommittedWorkDelta {
                scope: scope.clone(),
                base_revision: sql_revision + 1,
                revision: sql_revision + 1,
                records: Vec::new(),
                removals: BTreeMap::new(),
                coverage: concurrent_coverage,
            });
            committed.effects.work_delta_requires_prepared_domain = true;
            Ok(committed)
        })
        .await
        .unwrap();
    assert!(mutation.work.is_none());
    let work = mutation
        .capture_owner_work_prepared_once(&WorkCaptureRequest::current())
        .await
        .expect("the settlement boundary must re-prepare the dropped resident once");
    assert_eq!(work.scope, mutation.input_evidence_scope());
    assert_eq!(work.revision, sql_revision);
}

/// #5770: after a confirmed commit, a rebuildable `input_evidence` publication
/// failure must rebuild the failed derived domain in place under the same
/// reservation so the same mutation can still capture input evidence and keep
/// its committed state instead of surfacing a misleading turn failure.
#[tokio::test]
async fn rebuildable_input_evidence_fault_rebuilds_in_place_for_later_capture() {
    let (runtime, _data, _workspace) = stale_runtime().await;
    let mut mutation = runtime.begin_mutation().await.unwrap();
    assert!(mutation.input_evidence.is_some());
    runtime.inject_next_post_commit_projection_fault(
        PostCommitProjectionFault::RecoverableInputEvidence,
    );
    let previous = mutation.committed_state().clone();
    let mut next = previous.clone();
    next.total_output_tokens += 3;
    let event = AuditEvent::legacy("rebuildable_input_fault_fixture", serde_json::json!({}));
    let command = crate::runtime_db::transitions::AgentPostureTransitionCommand {
        agent_id: next.id.clone(),
        expected_incarnation: Some(runtime.inner.identity_incarnation),
        agent_state: crate::runtime_db::transitions::AgentStateMutation {
            expected: Some(Box::new(previous)),
            record: Box::new(next.clone()),
        },
        audit_events: vec![event.clone()],
        fault: None,
    };
    mutation
        .commit_transition(event.id.clone(), |scope| {
            let committed = runtime
                .inner
                .runtime_db
                .transitions_in_scope(scope)
                .commit_agent_posture(&command)?;
            Ok(committed)
        })
        .await
        .expect("a rebuildable input-evidence failure must rebuild instead of failing");
    assert!(
        mutation.input_evidence.is_some(),
        "the failed input-evidence domain was rebuilt in place"
    );
    mutation
        .capture_input_evidence()
        .expect("the same mutation can still capture rebuilt input evidence");
    assert!(mutation.reservations[mutation.primary_index]
        .recovery()
        .unwrap()
        .is_none());
    drop(mutation);
    let published = runtime.inner.mutation_owner.capture().unwrap().unwrap();
    assert_eq!(published.state.as_ref(), &next);
    assert!(
        published.input_evidence.is_some(),
        "the published resident keeps rebuilt input evidence"
    );
    assert_eq!(
        runtime
            .runtime_db()
            .agent_states()
            .latest("default")
            .unwrap(),
        Some(next)
    );
}

/// #5770: an unsafe post-commit classification must never be auto-rebuilt.
#[tokio::test]
async fn unsafe_cross_scope_input_evidence_fault_is_not_rebuilt() {
    let (runtime, _data, _workspace) = stale_runtime().await;
    let mut mutation = runtime.begin_mutation().await.unwrap();
    runtime
        .inject_next_post_commit_projection_fault(PostCommitProjectionFault::CrossScopeInvariant);
    let previous = mutation.committed_state().clone();
    let mut next = previous.clone();
    next.total_output_tokens += 5;
    let event = AuditEvent::legacy("unsafe_input_fault_fixture", serde_json::json!({}));
    let command = crate::runtime_db::transitions::AgentPostureTransitionCommand {
        agent_id: next.id.clone(),
        expected_incarnation: Some(runtime.inner.identity_incarnation),
        agent_state: crate::runtime_db::transitions::AgentStateMutation {
            expected: Some(Box::new(previous)),
            record: Box::new(next.clone()),
        },
        audit_events: vec![event.clone()],
        fault: None,
    };
    let error = mutation
        .commit_transition(event.id.clone(), |scope| {
            let committed = runtime
                .inner
                .runtime_db
                .transitions_in_scope(scope)
                .commit_agent_posture(&command)?;
            Ok(committed)
        })
        .await
        .expect_err("an unsafe cross-scope failure must stay a hard post-commit error");
    assert!(
        error
            .to_string()
            .contains("committed; input publication requires preparation"),
        "unexpected error: {error:#}"
    );
    assert!(
        mutation.input_evidence.is_none(),
        "unsafe failure must not be rebuilt"
    );
}

/// #5770: the ordinary domain install fault for `input_evidence` is also
/// rebuilt in place, and the post-commit fault is consumed at most once.
#[tokio::test]
async fn ordinary_input_evidence_install_fault_rebuilds_once() {
    use crate::runtime::state_mutation::committed_publication::{
        CommittedPublicationDomainTag, PostCommitFaultHooks, PostCommitInjectedDomainFault,
    };
    let (runtime, _data, _workspace) = stale_runtime().await;
    let install_calls = Arc::new(std::sync::Mutex::new(0usize));
    let rebuild_calls = Arc::new(std::sync::Mutex::new(0usize));
    let counters = (Arc::clone(&install_calls), Arc::clone(&rebuild_calls));
    runtime.set_post_commit_fault_hooks_for_test(PostCommitFaultHooks {
        on_install: Some(Arc::new(move |_, _| {
            *counters.0.lock().unwrap() += 1;
            vec![PostCommitInjectedDomainFault::LocalDomain {
                domain: CommittedPublicationDomainTag::InputEvidence,
                raw_error_message: "injected local input evidence fault".into(),
            }]
        })),
        on_rebuild: Some(Arc::new(move |_, _, _| {
            *counters.1.lock().unwrap() += 1;
            crate::runtime::state_mutation::committed_publication::PostCommitInjectedRebuildFault::AllowRebuild
        })),
    });
    let mut mutation = runtime.begin_mutation().await.unwrap();
    let previous = mutation.committed_state().clone();
    let mut next = previous.clone();
    next.total_output_tokens += 7;
    let event = AuditEvent::legacy("ordinary_input_fault_fixture", serde_json::json!({}));
    let command = crate::runtime_db::transitions::AgentPostureTransitionCommand {
        agent_id: next.id.clone(),
        expected_incarnation: Some(runtime.inner.identity_incarnation),
        agent_state: crate::runtime_db::transitions::AgentStateMutation {
            expected: Some(Box::new(previous)),
            record: Box::new(next.clone()),
        },
        audit_events: vec![event.clone()],
        fault: None,
    };
    mutation
        .commit_transition(event.id.clone(), |scope| {
            let committed = runtime
                .inner
                .runtime_db
                .transitions_in_scope(scope)
                .commit_agent_posture(&command)?;
            Ok(committed)
        })
        .await
        .expect("the ordinary rebuildable input-evidence fault must rebuild in place");
    assert_eq!(*install_calls.lock().unwrap(), 1);
    assert_eq!(
        *rebuild_calls.lock().unwrap(),
        1,
        "exactly one in-place rebuild attempt"
    );
    mutation
        .capture_input_evidence()
        .expect("rebuilt input evidence is capturable");
    drop(mutation);
    runtime.set_post_commit_fault_hooks_for_test(PostCommitFaultHooks::default());
    let published = runtime.inner.mutation_owner.capture().unwrap().unwrap();
    assert_eq!(published.state.as_ref(), &next);
    assert!(published.input_evidence.is_some());
}

/// #5770: when the single in-place rebuild attempt fails, the boundary keeps a
/// typed post-commit error and does not retry or silently succeed.
#[tokio::test]
async fn failed_input_evidence_rebuild_keeps_typed_error_and_does_not_retry() {
    use crate::runtime::state_mutation::committed_publication::{
        CommittedPublicationDomainTag, PostCommitFaultHooks, PostCommitInjectedDomainFault,
        PostCommitInjectedRebuildFault,
    };
    let (runtime, _data, _workspace) = stale_runtime().await;
    let rebuild_calls = Arc::new(std::sync::Mutex::new(0usize));
    let counter = Arc::clone(&rebuild_calls);
    runtime.set_post_commit_fault_hooks_for_test(PostCommitFaultHooks {
        on_install: Some(Arc::new(|_, _| {
            vec![PostCommitInjectedDomainFault::LocalDomain {
                domain: CommittedPublicationDomainTag::InputEvidence,
                raw_error_message: "injected local input evidence fault".into(),
            }]
        })),
        on_rebuild: Some(Arc::new(move |_, _, _| {
            *counter.lock().unwrap() += 1;
            PostCommitInjectedRebuildFault::LocalRebuildFailure {
                raw_error_message: "injected rebuild failure".into(),
            }
        })),
    });
    let mut mutation = runtime.begin_mutation().await.unwrap();
    let previous = mutation.committed_state().clone();
    let mut next = previous.clone();
    next.total_output_tokens += 9;
    let event = AuditEvent::legacy("failed_rebuild_fixture", serde_json::json!({}));
    let command = crate::runtime_db::transitions::AgentPostureTransitionCommand {
        agent_id: next.id.clone(),
        expected_incarnation: Some(runtime.inner.identity_incarnation),
        agent_state: crate::runtime_db::transitions::AgentStateMutation {
            expected: Some(Box::new(previous)),
            record: Box::new(next.clone()),
        },
        audit_events: vec![event.clone()],
        fault: None,
    };
    let error = mutation
        .commit_transition(event.id.clone(), |scope| {
            let committed = runtime
                .inner
                .runtime_db
                .transitions_in_scope(scope)
                .commit_agent_posture(&command)?;
            Ok(committed)
        })
        .await
        .expect_err("a failed rebuild must surface a typed post-commit error");
    assert_eq!(
        *rebuild_calls.lock().unwrap(),
        1,
        "at most one in-place rebuild attempt"
    );
    assert!(
        error.is::<StateMutationPostCommitError>(),
        "typed post-commit error expected, got: {error:#}"
    );
    assert!(mutation.input_evidence.is_none());
    let capture_error = mutation
        .capture_input_evidence()
        .expect_err("unrebuilt input evidence stays explicitly unprepared");
    assert!(
        capture_error
            .is::<crate::runtime_db::input_evidence_snapshot::InputEvidenceSnapshotError>(),
        "unexpected capture error: {capture_error:#}"
    );
    runtime.set_post_commit_fault_hooks_for_test(PostCommitFaultHooks::default());
}

/// Outside startup bootstrap, in-place post-commit rebuild is scoped to
/// `InputEvidence` (#5770). A rebuildable `Work` installation failure must not
/// silently hydrate `Work`; it preserves `KnownCommit { work: None }` and
/// requires explicit reconciliation / named installation.
#[tokio::test]
async fn non_startup_work_install_fault_preserves_named_installation_boundary() {
    use crate::runtime::state_mutation::committed_publication::{
        CommittedPublicationDomainTag, PostCommitFaultHooks, PostCommitInjectedDomainFault,
        PostCommitInjectedRebuildFault,
    };
    let (runtime, _data, _workspace) = stale_runtime().await;
    let rebuild_calls = Arc::new(std::sync::Mutex::new(0usize));
    let counter = Arc::clone(&rebuild_calls);
    runtime.set_post_commit_fault_hooks_for_test(PostCommitFaultHooks {
        on_install: Some(Arc::new(|_, _| {
            vec![PostCommitInjectedDomainFault::LocalDomain {
                domain: CommittedPublicationDomainTag::Work,
                raw_error_message: "injected local work install fault".into(),
            }]
        })),
        on_rebuild: Some(Arc::new(move |_, _, _| {
            *counter.lock().unwrap() += 1;
            PostCommitInjectedRebuildFault::AllowRebuild
        })),
    });
    let mut mutation = runtime.begin_mutation().await.unwrap();
    let previous = mutation.committed_state().clone();
    let mut next = previous.clone();
    next.total_output_tokens += 11;
    let event = AuditEvent::legacy("non_startup_work_fault_fixture", serde_json::json!({}));
    let command = crate::runtime_db::transitions::AgentPostureTransitionCommand {
        agent_id: next.id.clone(),
        expected_incarnation: Some(runtime.inner.identity_incarnation),
        agent_state: crate::runtime_db::transitions::AgentStateMutation {
            expected: Some(Box::new(previous)),
            record: Box::new(next.clone()),
        },
        audit_events: vec![event.clone()],
        fault: None,
    };
    let error = mutation
        .commit_transition(event.id.clone(), |scope| {
            let committed = runtime
                .inner
                .runtime_db
                .transitions_in_scope(scope)
                .commit_agent_posture(&command)?;
            Ok(committed)
        })
        .await
        .expect_err("non-startup Work install failure must not auto-rebuild in place");
    runtime.set_post_commit_fault_hooks_for_test(PostCommitFaultHooks::default());
    assert_eq!(
        *rebuild_calls.lock().unwrap(),
        0,
        "non-startup Work failure must not invoke in-place rebuild"
    );
    let post_commit = error
        .downcast_ref::<StateMutationPostCommitError>()
        .expect("typed post-commit error expected");
    assert_eq!(
        post_commit.failed_domains,
        vec![DerivedPublicationDomain::Work]
    );
    assert!(post_commit.recoverable_derived_publication);
    assert!(mutation.work.is_none());
    let known = mutation.reservations[mutation.primary_index]
        .recovery()
        .unwrap()
        .unwrap()
        .known
        .unwrap();
    assert!(matches!(known, KnownCommit::State { work: None, .. }));
    assert!(matches!(
        runtime.inner.mutation_owner.capture(),
        Err(crate::runtime::mutation_owner::MutationOwnerError::NeedsReconcile(_))
    ));
}
