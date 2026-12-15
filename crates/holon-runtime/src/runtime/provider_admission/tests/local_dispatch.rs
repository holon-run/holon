use super::*;
use crate::domain::execution_protocol::{ExecutionAttemptState, WorkItemExecutionState};
use crate::runtime_error::{describe_runtime_error, RuntimeErrorDomain};
use std::sync::atomic::Ordering;

#[test]
fn local_dispatch_denial_survives_prior_http_timeline() {
    let error = crate::provider::provider_turn_error(
        "prior request failed, then local admission paused",
        crate::provider::ProviderAttemptTimeline {
            attempts: Vec::new(),
            requested_model_ref: "test".into(),
            active_model_ref: None,
            winning_model_ref: None,
            pending_fallback_model_ref: None,
            pending_fallback_disposition: None,
            aggregated_token_usage: None,
        },
        anyhow::Error::new(DispatchDeferred(
            LocalDispatchDenial::ScopeCooling {
                not_before: Utc::now(),
            },
            None,
        ))
        .context("send rejected"),
    )
    .context("outer request context");
    assert!(matches!(
        error
            .chain()
            .find_map(|source| source.downcast_ref::<DispatchDeferred>())
            .map(|error| error.0),
        Some(LocalDispatchDenial::ScopeCooling { .. })
    ));
}

#[test]
fn local_dispatch_rejection_stops_without_fallback_or_autonomous_replay() {
    run_local_dispatch_scenario(0);
}

#[test]
fn local_dispatch_rejection_with_timeline_keeps_canonical_settlement_and_single_audit() {
    run_local_dispatch_scenario(5);
}

#[test]
fn cooling_dispatch_rejection_resumes_at_the_original_deadline_after_restart() {
    run_local_dispatch_scenario(1);
}

#[test]
fn failed_cooldown_parking_needs_attention_without_replay() {
    run_local_dispatch_scenario(14);
}

#[test]
fn dispatch_guard_storage_error_keeps_its_domain_and_retryability() {
    run_local_dispatch_scenario(2);
}

#[test]
fn parked_source_readback_reconciles_unapplied_terminal_projection() {
    run_local_dispatch_scenario(3);
}

#[test]
fn parked_source_readback_preserves_newer_durable_stop() {
    run_local_dispatch_scenario(4);
}

#[test]
fn provider_pause_faults_and_changed_parking_do_not_publish_waiting() {
    run_local_dispatch_scenario(6);
}

#[test]
fn provider_pause_settlement_preserves_stop_before_commit_and_after_restart() {
    run_local_dispatch_scenario(7);
}

#[test]
fn provider_pause_requires_no_io_no_side_effects_and_recoverable_denial() {
    run_local_dispatch_scenario(8);
}

#[test]
fn provider_pause_projection_serializes_concurrent_enqueue() {
    run_local_dispatch_scenario(9);
}

#[test]
fn provider_pause_occ_retry_rebuilds_stopped_report() {
    run_local_dispatch_scenario(10);
}

#[test]
fn provider_pause_rejects_changed_original_run_before_acknowledgement() {
    run_local_dispatch_scenario(12);
}

#[test]
fn provider_pause_committed_source_precedes_concurrent_enqueue() {
    run_local_dispatch_scenario(11);
}

#[test]
fn operator_claim_revision_race_replans_provider_guard_before_dispatch() {
    run_local_dispatch_scenario(13);
}

fn run_local_dispatch_scenario(scenario: u8) {
    let thread = std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async move {
                    match scenario {
                        0 => local_dispatch_rejection_scenario(false).await,
                        1 => cooling_dispatch_rejection_scenario(None, 0).await,
                        2 => storage_dispatch_rejection_scenario().await,
                        3 => cooling_dispatch_rejection_scenario(Some(false), 0).await,
                        4 => cooling_dispatch_rejection_scenario(Some(true), 0).await,
                        5 => local_dispatch_rejection_scenario(true).await,
                        6 => cooling_dispatch_rejection_scenario(None, 1).await,
                        7 => cooling_dispatch_rejection_scenario(None, 2).await,
                        8 => unsafe_pause_denial_scenario().await,
                        9 => cooling_dispatch_rejection_scenario(None, 3).await,
                        10 => cooling_dispatch_rejection_scenario(None, 4).await,
                        14 => cooling_dispatch_rejection_scenario(None, 7).await,
                        11 => cooling_dispatch_rejection_scenario(None, 5).await,
                        12 => cooling_dispatch_rejection_scenario(None, 6).await,
                        13 => operator_claim_revision_race_scenario().await,
                        _ => unreachable!(),
                    }
                });
        })
        .unwrap();
    if let Err(panic) = thread.join() {
        std::panic::resume_unwind(panic);
    }
}

async fn operator_claim_revision_race_scenario() {
    let server = OutageServer::start(false).await;
    server.healthy.store(true, Ordering::SeqCst);
    let home = tempfile::tempdir().unwrap();
    let config = config_with_urls(home.path(), [&server.url, &server.url]);
    let clock = Arc::new(crate::runtime::clock::TestClock::new(Utc::now()));
    let runtime = open_runtime_with_clock(home.path(), config, clock);
    let work = runtime
        .create_work_item(
            "operator claim revision race".into(),
            Some(crate::types::WorkItemPlanStatus::Ready),
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    let mut input = operator();
    input.work_item_id = Some(work.id.clone());
    runtime.enqueue(input.clone()).await.unwrap();
    let old_admission = Arc::new(std::sync::Mutex::new(None));
    let captured_admission = old_admission.clone();
    let work_id = work.id.clone();
    *runtime.inner.claim_snapshot_before_commit.lock().unwrap() =
        Some(Box::new(move |runtime, admission| {
            Box::pin(async move {
                let admission = admission.expect("provider guard must precede the claim");
                *captured_admission.lock().unwrap() = Some(Arc::downgrade(&admission));
                let work = runtime.runtime_db().work_items().latest(&work_id)?.unwrap();
                let expected_revision = work.revision;
                assert_eq!(
                    admission.attempt.admitted_fences.work_item_source_revision,
                    Some(expected_revision)
                );
                let updated = runtime
                    .update_work_item_fields(
                        work_id,
                        Some("legitimate concurrent writer".into()),
                        None,
                        None,
                        None,
                        None,
                    )
                    .await?;
                assert_eq!(updated.revision, expected_revision + 1);
                Ok(())
            })
        }));
    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime)
        .poll()
        .await
        .unwrap()
    else {
        panic!("operator input must be replanned, not consumed by a stale guard");
    };
    assert_eq!(scheduled.message.id, input.id);
    assert!(old_admission
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .upgrade()
        .is_none());
    let durable = runtime
        .runtime_db()
        .work_items()
        .latest(&work.id)
        .unwrap()
        .unwrap();
    assert_eq!(durable.objective, "legitimate concurrent writer");
    assert_eq!(
        scheduled
            .dispatch_plan
            .provider_admission
            .as_ref()
            .unwrap()
            .attempt
            .admitted_fences
            .work_item_source_revision,
        Some(durable.revision)
    );
    assert_eq!(server.calls.load(Ordering::SeqCst), 0);
    let started = std::time::Instant::now();
    let result = runtime
        .process_message_with_plan_deferred(
            scheduled.message.clone(),
            scheduled.dispatch_plan,
            &scheduled.scheduler_decision,
        )
        .await;
    assert!(result.is_ok(), "{result:?}");
    runtime
        .finish_scheduled_message_processing(
            &scheduled.message,
            scheduled.running_state.current_run_id.as_deref().unwrap(),
            started,
            result,
        )
        .await
        .unwrap();
    assert_eq!(server.calls.load(Ordering::SeqCst), 1);
    let execution = runtime
        .runtime_db()
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap();
    assert!(matches!(
        execution.work_items[&work.id].state,
        WorkItemExecutionState::Runnable { .. }
    ));
    assert!(!runtime
        .storage()
        .read_recent_events(256)
        .unwrap()
        .iter()
        .any(|event| event.kind == "provider_dispatch_rejected"));
}

async fn cooling_dispatch_rejection_scenario(readback_stop: Option<bool>, test_mode: u8) {
    let server = OutageServer::start(false).await;
    server.healthy.store(true, Ordering::SeqCst);
    let home = tempfile::tempdir().unwrap();
    let mut config = config_with_urls(home.path(), [&server.url, &server.url]);
    config.fallback_models.clear();
    let now = chrono::DateTime::from_timestamp_millis(Utc::now().timestamp_millis()).unwrap();
    let clock = Arc::new(crate::runtime::clock::TestClock::new(now));
    let runtime = open_runtime_with_clock(home.path(), config.clone(), clock.clone());
    let work = runtime
        .create_work_item(
            "retain cooling source".into(),
            Some(crate::types::WorkItemPlanStatus::Ready),
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    let mut input = operator();
    input.work_item_id = Some(work.id.clone());
    runtime.enqueue(input.clone()).await.unwrap();
    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime)
        .poll()
        .await
        .unwrap()
    else {
        panic!("healthy input must be admitted");
    };
    let original_run_id = scheduled.running_state.current_run_id.as_deref().unwrap();
    let admission = scheduled.dispatch_plan.provider_admission.as_ref().unwrap();
    let episode_key = admission.episode_key.clone();
    let attempt_id = admission.attempt.attempt_id.clone();
    // Another request cools the scope after candidate selection but before
    // this send's atomic admit.
    let lease = stale_admission::concurrent_lease(&runtime, admission);
    let server_floor = runtime.now() + Duration::minutes(10);
    assert!(runtime
        .runtime_db()
        .record_provider_admission_failure(
            &lease,
            &admission.candidate.connection,
            ProviderCooldownPolicy::Transport,
            runtime.now(),
            Some(server_floor),
            &admission.candidate.model.as_string(),
        )
        .unwrap());
    let policy_deadline = runtime
        .runtime_db()
        .provider_admission_blocked(&admission.candidate.scopes, runtime.now())
        .unwrap()
        .unwrap()
        .not_before;
    // Operator probes bypass local padding, not the original server deadline.
    assert!(policy_deadline > server_floor);
    if test_mode == 7 {
        runtime
            .runtime_db()
            .transaction(|tx| {
                tx.execute_batch(
                    "CREATE TRIGGER reject_parking BEFORE INSERT ON provider_queue_parking
                BEGIN SELECT RAISE(FAIL, 'injected parking failure'); END;",
                )?;
                Ok(())
            })
            .unwrap();
    }
    let started = std::time::Instant::now();
    let result = runtime
        .process_message_with_plan_deferred(
            scheduled.message.clone(),
            scheduled.dispatch_plan,
            &scheduled.scheduler_decision,
        )
        .await;
    if test_mode == 7 {
        assert!(!is_parked_dispatch_rejection(result.as_ref().unwrap_err()));
        runtime
            .finish_scheduled_message_processing(&input, original_run_id, started, result)
            .await
            .unwrap();
        let state = runtime.agent_state().await.unwrap();
        assert!(state.provider_cooldown_wait.is_none());
        assert!(state.current_run_id.is_none());
        assert!(runtime
            .runtime_db()
            .provider_queue_parking("default", &input.id)
            .unwrap()
            .is_none());
        let events = runtime.storage().read_recent_events(128).unwrap();
        assert!(events.iter().any(|e| e.kind == "provider_dispatch_rejected"
            && e.data["recovery_disposition"] == "needs_attention"));
        assert!(!events.iter().any(|e| e.kind == "provider_dispatch_paused"));
        clock.advance(std::time::Duration::from_secs(3600));
        assert!(!matches!(
            SchedulerDecisionExecutor::new(&runtime)
                .poll()
                .await
                .unwrap(),
            RunLoopPoll::Message(_)
        ));
        assert_eq!(server.calls.load(Ordering::SeqCst), 0);
        return;
    }
    assert!(is_parked_dispatch_rejection(
        result
            .as_ref()
            .err()
            .expect("cooling must reject before HTTP")
    ));
    let unapplied_state = runtime.inner.agent.lock().await.state.clone();
    let original_turn = runtime.storage().read_recent_turns(1).unwrap().remove(0);
    assert_eq!(
        original_turn.run_id.as_deref(),
        Some(original_run_id),
        "the actual dispatch Turn must retain its admitted Run"
    );
    assert_eq!(
        unapplied_state.current_turn_id.as_deref(),
        Some(original_turn.turn_id.as_str())
    );
    assert!(original_turn.input_message_ids.contains(&input.id));
    if test_mode == 1 {
        use crate::runtime_db::transitions::TransitionFaultPoint;
        let error = result.as_ref().unwrap_err();
        let pause = dispatch_pause(error).unwrap();
        let before_state = runtime
            .runtime_db()
            .agent_states()
            .latest("default")
            .unwrap();
        let before_queue = runtime
            .runtime_db()
            .queue_entries()
            .latest(&input.id)
            .unwrap();
        let before_execution = runtime
            .runtime_db()
            .transitions()
            .load_execution_protocol_state_if_initialized("default")
            .unwrap();
        let before_turns = runtime.storage().read_recent_turns(8).unwrap();
        let before_events = runtime.storage().read_recent_events(256).unwrap();
        for fault in [
            TransitionFaultPoint::AfterValidation,
            TransitionFaultPoint::AfterTerminalAgentStateWrite,
            TransitionFaultPoint::AfterTerminalTurnRecordWrite,
            TransitionFaultPoint::AfterCanonicalWrites,
            TransitionFaultPoint::AfterAuditWrites,
            TransitionFaultPoint::BeforeCommit,
        ] {
            runtime.inject_next_transition_fault(fault);
            assert!(
                runtime
                    .settle_provider_dispatch_pause(
                        &scheduled.message,
                        original_run_id,
                        error,
                        pause,
                        0,
                    )
                    .await
                    .is_err(),
                "{fault:?}"
            );
            assert_eq!(
                runtime
                    .runtime_db()
                    .agent_states()
                    .latest("default")
                    .unwrap(),
                before_state,
                "{fault:?}"
            );
            assert_eq!(
                runtime
                    .runtime_db()
                    .queue_entries()
                    .latest(&input.id)
                    .unwrap(),
                before_queue,
                "{fault:?}"
            );
            assert_eq!(
                runtime
                    .runtime_db()
                    .transitions()
                    .load_execution_protocol_state_if_initialized("default")
                    .unwrap(),
                before_execution,
                "{fault:?}"
            );
            assert_eq!(
                runtime.storage().read_recent_turns(8).unwrap(),
                before_turns,
                "{fault:?}"
            );
            assert_eq!(
                runtime.storage().read_recent_events(256).unwrap(),
                before_events,
                "{fault:?}"
            );
        }
        // A durable rejection alone is not a committed recovery promise.
        runtime
            .runtime_db()
            .clear_provider_queue_parking("default", &input.id)
            .unwrap();
        assert!(runtime
            .settle_provider_dispatch_pause(&scheduled.message, original_run_id, error, pause, 0,)
            .await
            .is_err());
        let mut changed = pause.parking.clone();
        changed.not_before += Duration::seconds(1);
        runtime.runtime_db().park_provider_queue(&changed).unwrap();
        assert!(runtime
            .settle_provider_dispatch_pause(&scheduled.message, original_run_id, error, pause, 0,)
            .await
            .is_err());
        assert_eq!(
            runtime.storage().read_recent_events(256).unwrap(),
            before_events
        );
        runtime
            .runtime_db()
            .park_provider_queue(&pause.parking)
            .unwrap();
    }
    let original_workspace = unapplied_state
        .active_workspace_entry
        .clone()
        .expect("the cooling source must retain its selected workspace");
    assert!(original_workspace.occupancy_id.is_none());
    let stop_facts = |runtime: &crate::runtime::RuntimeHandle| {
        let turn = runtime.storage().read_recent_turns(1).unwrap().remove(0);
        assert_eq!(turn.turn_id, original_turn.turn_id);
        assert_eq!(turn.run_id, original_turn.run_id);
        assert_eq!(turn.input_message_ids, original_turn.input_message_ids);
        assert_eq!(
            turn.terminal.as_ref().unwrap().reason.as_deref(),
            Some("agent_stopped")
        );
        let execution = runtime
            .runtime_db()
            .transitions()
            .load_execution_protocol_state_if_initialized("default")
            .unwrap()
            .unwrap();
        let attempt = execution.attempts.get(&attempt_id).unwrap().clone();
        assert_eq!(attempt.state, ExecutionAttemptState::Interrupted);
        let queue = runtime
            .runtime_db()
            .queue_entries()
            .latest(&input.id)
            .unwrap()
            .unwrap();
        let state = runtime
            .runtime_db()
            .agent_states()
            .latest_for_incarnation("default", runtime.inner.identity_incarnation)
            .unwrap()
            .unwrap();
        assert_eq!(state.status, crate::types::AgentStatus::Stopped);
        assert_eq!(state.pending, 0);
        assert!(state.current_run_id.is_none());
        assert_eq!(
            state.active_workspace_entry.as_ref(),
            Some(&original_workspace),
            "Stop must not detach a selected workspace without an occupancy"
        );
        assert_eq!(
            state.current_turn_id.as_deref(),
            Some(turn.turn_id.as_str())
        );
        (turn, attempt, queue, state)
    };
    let mut original_stop = None;
    if matches!(test_mode, 2 | 6) {
        runtime
            .control(crate::types::ControlAction::Stop)
            .await
            .unwrap();
        original_stop = Some(stop_facts(&runtime));
    }
    if test_mode == 6 {
        let before_events = runtime.storage().read_recent_events(256).unwrap();
        let error = result.as_ref().unwrap_err();
        let pause = dispatch_pause(error).unwrap();
        assert!(runtime
            .settle_provider_dispatch_pause(
                &scheduled.message,
                &format!("{original_run_id}:changed"),
                error,
                pause,
                0,
            )
            .await
            .is_err());
        assert_eq!(&stop_facts(&runtime), original_stop.as_ref().unwrap());
        assert_eq!(
            runtime.storage().read_recent_events(256).unwrap(),
            before_events
        );
    }
    if test_mode == 3 {
        let checkpoint = Arc::new(crate::runtime::TransitionTestCheckpoint::default());
        *runtime
            .inner
            .queued_message_projection_checkpoint
            .lock()
            .unwrap() = Some(checkpoint.clone());
        let settling = {
            let runtime = runtime.clone();
            tokio::spawn(async move {
                runtime
                    .finish_scheduled_message_processing(
                        &scheduled.message,
                        scheduled.running_state.current_run_id.as_deref().unwrap(),
                        started,
                        result,
                    )
                    .await
            })
        };
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            checkpoint.reached.notified(),
        )
        .await
        .unwrap();
        let projection_locked = matches!(
            runtime.inner.mutation_owner.try_reserve(),
            Err(crate::runtime::mutation_owner::MutationOwnerError::Busy)
        );
        let mut later = operator();
        later.work_item_id = Some(work.id.clone());
        let enqueue = {
            let runtime = runtime.clone();
            tokio::spawn(async move { runtime.enqueue(later).await })
        };
        // On the broken path, finish enqueue inside the exposed projection gap.
        let enqueue = if projection_locked {
            Some(enqueue)
        } else {
            tokio::time::timeout(std::time::Duration::from_secs(5), enqueue)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            None
        };
        checkpoint.release.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(5), settling)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        if let Some(enqueue) = enqueue {
            tokio::time::timeout(std::time::Duration::from_secs(5), enqueue)
                .await
                .unwrap()
                .unwrap()
                .unwrap();
        }
        let guard = runtime.inner.agent.lock().await;
        assert_eq!(guard.queue.len(), 2);
        assert_eq!(guard.state.pending, 2);
        assert_eq!(
            runtime
                .inner
                .mutation_owner
                .capture()
                .unwrap()
                .unwrap()
                .state
                .pending,
            2
        );
        assert_eq!(
            runtime
                .runtime_db()
                .agent_states()
                .latest("default")
                .unwrap()
                .unwrap()
                .pending,
            2
        );
        assert!(
            projection_locked,
            "state and source must share one Owner reservation"
        );
        assert_eq!(server.calls.load(Ordering::SeqCst), 0);
        return;
    }
    if test_mode == 5 {
        // Hold unrelated notifications after the original mutation installed.
        let checkpoint = Arc::new(crate::runtime::TransitionTestCheckpoint::default());
        *runtime
            .inner
            .transition_notifications_checkpoint
            .lock()
            .unwrap() = Some(checkpoint.clone());
        let settling = {
            let runtime = runtime.clone();
            tokio::spawn(async move {
                runtime
                    .finish_scheduled_message_processing(
                        &scheduled.message,
                        scheduled.running_state.current_run_id.as_deref().unwrap(),
                        started,
                        result,
                    )
                    .await
            })
        };
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            checkpoint.reached.notified(),
        )
        .await
        .unwrap();
        let mut later = operator();
        later.work_item_id = Some(work.id.clone());
        let later_id = later.id.clone();
        let enqueue = {
            let runtime = runtime.clone();
            tokio::spawn(async move { runtime.enqueue(later).await })
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            // An accepted input may itself wait for the held cache; a rejection
            // finishes without durable message evidence.
            while !enqueue.is_finished()
                && runtime
                    .storage()
                    .read_message_by_id(&later_id)
                    .unwrap()
                    .is_none()
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        checkpoint.release.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(5), settling)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let admitted = tokio::time::timeout(std::time::Duration::from_secs(5), enqueue)
            .await
            .unwrap()
            .unwrap();
        assert!(
            admitted.is_ok(),
            "a committed pause must not reject a concurrent new input: {admitted:?}"
        );
        let guard = runtime.inner.agent.lock().await;
        assert_eq!(guard.queue.len(), 2);
        assert_eq!(guard.state.pending, 2);
        assert_eq!(
            runtime
                .inner
                .mutation_owner
                .capture()
                .unwrap()
                .unwrap()
                .state
                .pending,
            2
        );
        assert_eq!(
            runtime
                .runtime_db()
                .agent_states()
                .latest("default")
                .unwrap()
                .unwrap()
                .pending,
            2
        );
        assert_eq!(server.calls.load(Ordering::SeqCst), 0);
        return;
    }
    if test_mode == 4 {
        let checkpoint = Arc::new(crate::runtime::TransitionTestCheckpoint::default());
        *runtime
            .inner
            .provider_pause_commit_checkpoint
            .lock()
            .unwrap() = Some(checkpoint.clone());
        let settling = {
            let runtime = runtime.clone();
            tokio::spawn(async move {
                runtime
                    .finish_scheduled_message_processing(
                        &scheduled.message,
                        scheduled.running_state.current_run_id.as_deref().unwrap(),
                        started,
                        result,
                    )
                    .await
            })
        };
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            checkpoint.reached.notified(),
        )
        .await
        .unwrap();
        assert_ne!(
            runtime.agent_state().await.unwrap().status,
            crate::types::AgentStatus::Stopped
        );
        // Stop changes the durable baseline after the first command was built.
        runtime
            .control(crate::types::ControlAction::Stop)
            .await
            .unwrap();
        original_stop = Some(stop_facts(&runtime));
        checkpoint.release.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(5), settling)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
    } else {
        runtime
            .finish_scheduled_message_processing(
                &scheduled.message,
                scheduled.running_state.current_run_id.as_deref().unwrap(),
                started,
                result,
            )
            .await
            .unwrap();
    }
    let parking = runtime
        .runtime_db()
        .provider_queue_parking("default", &input.id)
        .unwrap()
        .unwrap();
    assert_eq!(parking.not_before, policy_deadline);
    assert!(parking.not_before >= server_floor);
    assert_eq!(parking.episode_key, episode_key);
    let paused = runtime.agent_state().await.unwrap();
    assert!(
        paused.last_runtime_failure.is_none(),
        "a committed availability pause must not project a terminal failure"
    );
    let stopped = matches!(test_mode, 2 | 4 | 6);
    if stopped {
        let original_state = &original_stop.as_ref().unwrap().3;
        assert_eq!(&paused, original_state);
        let guard = runtime.inner.agent.lock().await;
        assert_eq!(&guard.state, original_state);
        assert_eq!(
            runtime
                .inner
                .mutation_owner
                .capture()
                .unwrap()
                .unwrap()
                .state
                .as_ref(),
            original_state
        );
        assert!(guard
            .queue
            .peek_next_matching(|queued| queued.id == input.id)
            .is_none());
    } else {
        assert_eq!(paused.pending, 1);
    }
    let turn = runtime.storage().read_recent_turns(1).unwrap().remove(0);
    assert!(turn.runtime_failure.is_none());
    assert_eq!(
        turn.terminal.as_ref().unwrap().kind,
        crate::types::TurnTerminalKind::Interrupted
    );
    let events = runtime.storage().read_recent_events(256).unwrap();
    assert!(!events.iter().any(|event| event.kind == "runtime_error"));
    let pause = events
        .iter()
        .find(|event| event.kind == "provider_dispatch_paused")
        .expect("confirmed pause must publish its committed disposition");
    assert_eq!(pause.data["message_id"], input.id);
    assert_eq!(pause.data["attempt_id"], attempt_id);
    assert_eq!(pause.data["not_before"], policy_deadline.to_rfc3339());
    let disposition = if stopped {
        "suspended_by_control"
    } else {
        "waiting"
    };
    assert_eq!(pause.data["recovery_disposition"], disposition);
    let settled = events
        .iter()
        .find(|event| {
            event.kind == "queue_entry_settled"
                && event.data["message_id"] == input.id
                && event.data["reason"] == "provider_dispatch_parked"
        })
        .unwrap();
    assert_eq!(settled.data["recovery_disposition"], disposition);
    let pause_brief = runtime
        .storage()
        .read_brief_by_id(
            pause.data["brief_id"]
                .as_str()
                .expect("pause audit must identify its acknowledgement"),
        )
        .unwrap()
        .expect("the committed pause must have a non-terminal acknowledgement");
    assert_eq!(pause_brief.kind, crate::types::BriefKind::Ack);
    assert!(pause_brief.text.contains(&policy_deadline.to_rfc3339()));
    if !stopped {
        assert!(turn.produced_brief_ids.contains(&pause_brief.id));
    }
    if stopped {
        let original_stop = original_stop.expect("stopped pause must retain its original Stop");
        assert!(!turn.produced_brief_ids.contains(&pause_brief.id));
        assert_eq!(stop_facts(&runtime), original_stop);
        assert!(pause_brief.text.contains("explicit Start is required"));
        assert!(!pause_brief.text.starts_with("Waiting"));
        assert!(!pause_brief.text.contains("will be retried"));
        assert!(!pause_brief.text.contains("Automatic retry"));
        assert_eq!(paused.status, crate::types::AgentStatus::Stopped);
        assert_eq!(
            runtime.inner.agent.lock().await.state.status,
            crate::types::AgentStatus::Stopped
        );
        drop(runtime);
        let restored = open_runtime_with_clock(home.path(), config, clock.clone());
        clock.advance(
            (policy_deadline - restored.now() + Duration::seconds(1))
                .to_std()
                .unwrap(),
        );
        assert!(!matches!(
            SchedulerDecisionExecutor::new(&restored)
                .poll()
                .await
                .unwrap(),
            RunLoopPoll::Message(_)
        ));
        assert_eq!(server.calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            restored.agent_state().await.unwrap().status,
            crate::types::AgentStatus::Stopped
        );
        assert_eq!(stop_facts(&restored), original_stop);
        assert_eq!(restored.agent_state().await.unwrap(), original_stop.3);
        assert_eq!(
            restored
                .storage()
                .read_brief_by_id(&pause_brief.id)
                .unwrap()
                .unwrap(),
            pause_brief
        );
        return;
    }
    assert!(pause_brief
        .text
        .starts_with("Waiting for provider cooldown"));
    assert!(pause_brief
        .text
        .contains("only while the agent is running and all recovery fences hold"));
    if let Some(stop) = readback_stop {
        let record = runtime
            .runtime_db()
            .queue_entries()
            .latest(&input.id)
            .unwrap()
            .unwrap();
        let projected = runtime.agent_state().await.unwrap();
        assert_eq!(
            projected.provider_cooldown_wait.unwrap().not_before,
            policy_deadline
        );
        let mut durable = runtime
            .runtime_db()
            .agent_states()
            .latest("default")
            .unwrap()
            .unwrap();
        assert!(durable.provider_cooldown_wait.is_none());
        let terminal = durable.last_turn_terminal.clone().unwrap();
        let transition = crate::runtime::turn::TurnTerminalTransition {
            turn_record: crate::runtime::turn::inputs::BuiltTurnRecord::fixture(
                runtime
                    .storage()
                    .read_turn_by_id(&terminal.turn_id)
                    .unwrap()
                    .unwrap(),
            ),
            terminal,
            prepared_work_item_completion: None,
            prepared_wait_for: None,
            provider_recovery_message: None,
            terminal_tool_executions: Vec::new(),
        };
        assert_eq!(
            runtime
                .terminal_settlement_readback(&record, &transition, None)
                .unwrap(),
            crate::runtime::TerminalSettlementReadback::Committed
        );
        assert!(durable.current_run_id.is_none());
        assert!(durable.last_runtime_failure.is_none());
        assert_ne!(durable.status, crate::types::AgentStatus::AwakeRunning);
        assert_eq!(
            unapplied_state.status,
            crate::types::AgentStatus::AwakeRunning
        );
        if stop {
            durable.status = crate::types::AgentStatus::Stopped;
            runtime
                .runtime_db()
                .agent_states()
                .upsert_for_fixture(&durable)
                .unwrap();
        }
        {
            // The writer committed, but its in-memory effects never ran.
            let mut guard = runtime.inner.agent.lock().await;
            guard.state = unapplied_state.clone();
            let root = runtime.inner.mutation_owner.capture().unwrap().unwrap();
            runtime
                .inner
                .mutation_owner
                .publish_fixture_state(&root, Arc::new(unapplied_state))
                .unwrap();
            assert!(guard
                .queue
                .pop_next_matching(|queued| queued.id == input.id)
                .is_some());
        }
        for _ in 0..2 {
            runtime
                .restore_parked_provider_source(&input.id)
                .await
                .unwrap();
            let guard = runtime.inner.agent.lock().await;
            assert_eq!(guard.queue.len(), 1);
            assert_eq!(guard.state, durable);
            assert_eq!(
                runtime
                    .inner
                    .mutation_owner
                    .capture()
                    .unwrap()
                    .unwrap()
                    .state
                    .as_ref(),
                &durable
            );
            assert_eq!(
                runtime
                    .runtime_db()
                    .agent_states()
                    .latest("default")
                    .unwrap(),
                Some(durable.clone())
            );
        }
        assert_eq!(
            runtime
                .runtime_db()
                .provider_queue_parking("default", &input.id)
                .unwrap(),
            Some(parking)
        );
        assert_eq!(server.calls.load(Ordering::SeqCst), 0);
        return;
    }
    assert_eq!(
        runtime
            .runtime_db()
            .queue_entries()
            .latest(&input.id)
            .unwrap()
            .unwrap()
            .status,
        crate::types::QueueEntryStatus::Interrupted
    );
    for _ in 0..3 {
        clock.advance(std::time::Duration::from_secs(1));
        assert!(!matches!(
            SchedulerDecisionExecutor::new(&runtime)
                .poll()
                .await
                .unwrap(),
            RunLoopPoll::Message(_)
        ));
    }
    assert_eq!(server.calls.load(Ordering::SeqCst), 0);
    drop(runtime);
    let restored = open_runtime_with_clock(home.path(), config, clock.clone());
    assert_eq!(
        restored
            .runtime_db()
            .provider_queue_parking("default", &input.id)
            .unwrap(),
        Some(parking)
    );
    clock.advance(
        (policy_deadline - restored.now() + Duration::seconds(1))
            .to_std()
            .unwrap(),
    );
    let RunLoopPoll::Message(resumed) = SchedulerDecisionExecutor::new(&restored)
        .poll()
        .await
        .unwrap()
    else {
        panic!("retained source must resume after its original deadline");
    };
    let admission = resumed.dispatch_plan.provider_admission.as_ref().unwrap();
    assert_eq!(admission.episode_key, episode_key);
    assert_eq!(
        admission.attempt.recovery_of_attempt_id.as_deref(),
        Some(attempt_id.as_str())
    );
    assert_eq!(admission.episode().unwrap().total_requests, 0);
    assert_eq!(admission.episode().unwrap().candidate_cursor, 0);
    let result = restored
        .process_message_with_plan_deferred(
            resumed.message,
            resumed.dispatch_plan,
            &resumed.scheduler_decision,
        )
        .await;
    assert!(result.is_ok(), "{:?}", result.err());
    assert_eq!(server.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        restored
            .runtime_db()
            .provider_recovery_episode(&episode_key)
            .unwrap()
            .unwrap()
            .total_requests,
        1
    );
}

async fn unsafe_pause_denial_scenario() {
    let server = OutageServer::start(false).await;
    let (_home, runtime) = runtime_with_urls([&server.url, &server.url]);
    let input = operator();
    runtime.enqueue(input.clone()).await.unwrap();
    let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime)
        .poll()
        .await
        .unwrap()
    else {
        panic!("input must be admitted");
    };
    let admission = scheduled.dispatch_plan.provider_admission.as_ref().unwrap();
    let deadline = runtime.now() + Duration::minutes(10);
    for (dispatched, unknown_dispatch, side_effect_boundary, reason) in [
        (
            true,
            false,
            false,
            LocalDispatchDenial::ScopeCooling {
                not_before: deadline,
            },
        ),
        (
            false,
            true,
            false,
            LocalDispatchDenial::ScopeCooling {
                not_before: deadline,
            },
        ),
        (
            false,
            false,
            true,
            LocalDispatchDenial::ScopeCooling {
                not_before: deadline,
            },
        ),
        (
            false,
            false,
            false,
            LocalDispatchDenial::Dispatch(ProviderRecoveryDispatchDenial::BudgetExhausted),
        ),
        (false, false, false, LocalDispatchDenial::EpisodeChanged),
    ] {
        let mut state = RequestState {
            cooldown_elapsed: Duration::zero(),
            lease: None,
            dispatch: None,
            main_dispatch: false,
            empty_length_dispatch: None,
            dispatched,
            unknown_dispatch,
            adapter_correctable_dispatch: false,
            auth_refreshable_dispatch: false,
            side_effect_boundary,
        };
        let error = admission.deny(&mut state, reason).unwrap_err();
        assert!(
            error
                .downcast_ref::<DispatchDeferred>()
                .unwrap()
                .1
                .is_none(),
            "{reason:?}"
        );
        assert!(runtime
            .runtime_db()
            .provider_queue_parking("default", &input.id)
            .unwrap()
            .is_none());
        // Prior IO, an unknown result, and side effects do not become "unsent".
        let error = error.context(
            crate::runtime_error::RuntimeError::new(
                RuntimeErrorDomain::Conflict,
                "provider_dispatch_rejected",
                "Local provider dispatch admission rejected this send before IO.",
            )
            .with_safe_context("recovery_disposition", "pause_requested"),
        );
        let summary = RuntimeHandle::concise_runtime_failure_text(&input, &error);
        let reason = match reason {
            LocalDispatchDenial::ScopeCooling { .. } => {
                "The model channel is cooling down. This send was blocked."
            }
            _ => "A local safety check blocked this model send.",
        };
        assert_eq!(
            summary,
            format!("{reason} Check the diagnostics for recovery status.")
        );
    }
    let mut clean = RequestState {
        cooldown_elapsed: Duration::zero(),
        lease: None,
        dispatch: None,
        main_dispatch: false,
        empty_length_dispatch: None,
        dispatched: false,
        unknown_dispatch: false,
        adapter_correctable_dispatch: false,
        auth_refreshable_dispatch: false,
        side_effect_boundary: false,
    };
    // A paused episode without a persisted deadline cannot promise recovery.
    let error = admission
        .deny(
            &mut clean,
            LocalDispatchDenial::Reservation(ProviderRecoveryDispatchDenial::EpisodePaused),
        )
        .unwrap_err();
    assert!(error.to_string().contains("deadline missing"));
    assert!(runtime
        .runtime_db()
        .provider_queue_parking("default", &input.id)
        .unwrap()
        .is_none());
    assert!(runtime
        .runtime_db()
        .park_provider_recovery_episode(
            &admission.episode().unwrap(),
            deadline,
            false,
            runtime.now()
        )
        .unwrap());
    let episode_deadline = admission.episode().unwrap().not_before.unwrap();
    for (reason, expected_deadline) in [
        (
            LocalDispatchDenial::ScopeCooling {
                not_before: deadline,
            },
            deadline,
        ),
        (
            LocalDispatchDenial::Reservation(ProviderRecoveryDispatchDenial::EpisodePaused),
            episode_deadline,
        ),
        (
            LocalDispatchDenial::Dispatch(ProviderRecoveryDispatchDenial::EpisodePaused),
            episode_deadline,
        ),
    ] {
        let error = admission.deny(&mut clean, reason).unwrap_err();
        let deferred = error.downcast_ref::<DispatchDeferred>().unwrap();
        let replanned = if matches!(reason, LocalDispatchDenial::ScopeCooling { .. }) {
            assert!(
                deferred.1.is_none(),
                "cooling first permits legal reselection"
            );
            admission
                .availability_pause(&clean, reason, Some(expected_deadline))
                .unwrap()
        } else {
            None
        };
        let pause = replanned.as_ref().or(deferred.1.as_ref()).unwrap();
        assert_eq!(pause.parking.not_before, expected_deadline);
        assert_eq!(
            runtime
                .runtime_db()
                .provider_queue_parking("default", &input.id)
                .unwrap()
                .as_ref(),
            Some(&pause.parking),
        );
        runtime
            .runtime_db()
            .clear_provider_queue_parking("default", &input.id)
            .unwrap();
    }
    assert_eq!(server.calls.load(Ordering::SeqCst), 0);
    assert_eq!(admission.episode().unwrap().total_requests, 0);
}

async fn storage_dispatch_rejection_scenario() {
    #[derive(Debug)]
    struct BusyGuard;
    impl ProviderDispatchGuard for BusyGuard {
        fn before_dispatch(&self) -> anyhow::Result<()> {
            Err(crate::runtime_db::RuntimeDbRetryableError::new(
                "before_dispatch",
                std::path::Path::new("fixture.sqlite"),
                "busy",
            )
            .into())
        }
    }
    let server = OutageServer::start(false).await;
    let home = tempfile::tempdir().unwrap();
    let config = config_with_urls(home.path(), [&server.url, &server.url]);
    let provider = build_provider_from_config(&config).unwrap();
    let runtime = open_runtime(home.path(), config);
    let mut request = ProviderTurnRequest::plain(
        "storage failure",
        vec![crate::provider::ConversationMessage::UserText(
            "hello".into(),
        )],
        Vec::new(),
    );
    request.dispatch_guard = Some(Arc::new(BusyGuard));
    let error = provider.complete_turn(request).await.unwrap_err();
    assert!(crate::provider::is_dispatch_guard_rejected(&error));
    let error = runtime.local_provider_dispatch_error(error).await;
    let descriptor = describe_runtime_error(&error);
    assert_eq!(descriptor.domain, RuntimeErrorDomain::Storage);
    assert_eq!(descriptor.code, "runtime_db_busy");
    assert!(descriptor.retryable);
    assert_eq!(server.calls.load(Ordering::SeqCst), 0);
    assert!(!runtime
        .storage()
        .read_recent_events(64)
        .unwrap()
        .iter()
        .any(|event| {
            matches!(
                event.kind.as_str(),
                "provider_attempt_failed" | "provider_fallback"
            )
        }));
}

async fn local_dispatch_rejection_scenario(with_timeline: bool) {
    let server = OutageServer::start(false).await;
    let home = tempfile::tempdir().unwrap();
    let config = config_with_urls(home.path(), [&server.url, &server.url]);
    let clock = Arc::new(crate::runtime::clock::TestClock::new(Utc::now()));
    let runtime = open_runtime_with_clock(home.path(), config.clone(), clock.clone());
    let chain = runtime
        .provider_admission_chain(&runtime.agent_state().await.unwrap())
        .unwrap()
        .unwrap();
    let past = runtime.now() - Duration::days(1);
    let crate::runtime_db::provider_admission::ProviderAdmissionReservation::Granted(lease) =
        runtime
            .inner
            .runtime_db
            .reserve_provider_admission(&chain.candidates[0].scopes, past, PROBE_LEASE)
            .unwrap()
    else {
        panic!("initial healthy lease");
    };
    runtime
        .inner
        .runtime_db
        .record_provider_admission_failure(
            &lease,
            &chain.candidates[0].connection,
            ProviderCooldownPolicy::Transport,
            past,
            None,
            &chain.candidates[0].model.as_string(),
        )
        .unwrap();
    let work = runtime
        .create_work_item(
            "retain rejected source".into(),
            Some(crate::types::WorkItemPlanStatus::Ready),
            None,
            Vec::new(),
        )
        .await
        .unwrap();
    let mut input = operator();
    input.work_item_id = Some(work.id.clone());
    runtime.enqueue(input.clone()).await.unwrap();
    let RunLoopPoll::Message(mut scheduled) = SchedulerDecisionExecutor::new(&runtime)
        .poll()
        .await
        .unwrap()
    else {
        panic!("operator input must be admitted");
    };
    let admission = scheduled.dispatch_plan.provider_admission.as_mut().unwrap();
    assert!(admission.state.lock().unwrap().lease.is_none());
    // Corrupt only the pre-send comparison snapshot, not canonical authority.
    // This models a post-claim stale guard while the execution still owns its lane.
    Arc::get_mut(admission)
        .expect("scheduled guard has one owner")
        .attempt
        .admitted_fences
        .host_registry_revision += 1;
    let episode_key = admission.episode_key.clone();
    let attempt_id = admission.attempt.attempt_id.clone();
    let processing_started = std::time::Instant::now();
    let result = runtime
        .process_message_with_plan_deferred(
            scheduled.message.clone(),
            scheduled.dispatch_plan,
            &scheduled.scheduler_decision,
        )
        .await;
    let expected = describe_runtime_error(result.as_ref().unwrap_err());
    // Exercise timeline attachment after the real, audited local conversion.
    let result = if with_timeline {
        result.map_err(|error| {
            crate::provider::provider_turn_error(
                error.to_string(),
                crate::provider::ProviderAttemptTimeline {
                    attempts: Vec::new(),
                    requested_model_ref: "test".into(),
                    active_model_ref: None,
                    winning_model_ref: None,
                    pending_fallback_model_ref: None,
                    pending_fallback_disposition: None,
                    aggregated_token_usage: None,
                },
                error,
            )
        })
    } else {
        result
    };
    let error = result.as_ref().err().expect("guard must reject the send");
    let failure = describe_runtime_error(error);
    assert_eq!(failure.domain, RuntimeErrorDomain::Conflict);
    assert_eq!(failure.code, "provider_dispatch_rejected");
    assert!(!failure.retryable);
    assert_eq!(failure.safe_context, expected.safe_context);
    assert_eq!(failure.recovery_hint, expected.recovery_hint);
    runtime
        .finish_scheduled_message_processing(
            &scheduled.message,
            scheduled.running_state.current_run_id.as_deref().unwrap(),
            processing_started,
            result,
        )
        .await
        .unwrap();

    let protocol = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap();
    assert!(matches!(
        &protocol.work_items[&work.id].state,
        WorkItemExecutionState::Runnable {
            recovery_ref: Some(recovery_ref),
            ..
        } if recovery_ref.starts_with("provider_dispatch_rejected")
    ));
    assert_ne!(
        protocol.attempts[&attempt_id].state,
        ExecutionAttemptState::Open
    );
    runtime.inspect_scheduler_repair().await.unwrap();
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .transitions()
            .load_execution_protocol_state_if_initialized("default")
            .unwrap()
            .unwrap(),
        protocol,
        "inspection must not unlock a lane or rewrite its original source"
    );
    let episode = runtime
        .inner
        .runtime_db
        .provider_recovery_episode(&episode_key)
        .unwrap()
        .unwrap();
    assert_eq!(episode.total_requests, 0);
    assert_eq!(episode.candidate_cursor, 0);
    assert_eq!(server.calls.load(Ordering::SeqCst), 0);
    let crate::runtime_db::provider_admission::ProviderAdmissionReservation::Granted(released) =
        runtime
            .inner
            .runtime_db
            .reserve_provider_admission(&chain.candidates[0].scopes, runtime.now(), PROBE_LEASE)
            .unwrap()
    else {
        panic!("undispatched probe lease must have been released");
    };
    runtime
        .inner
        .runtime_db
        .release_provider_admission(&released)
        .unwrap();
    let turns = runtime.storage().read_recent_turns(20).unwrap();
    assert_eq!(turns.len(), 1);
    let expected_summary = "A local safety check blocked this model send. The WorkItem re-enters the queue automatically after this pre-IO stop; persistent conflicts pause it until the blocker is cleared.";
    let last_failure = runtime
        .agent_state()
        .await
        .unwrap()
        .last_runtime_failure
        .unwrap();
    assert_eq!(last_failure.summary, expected_summary);
    let artifact = last_failure.failure_artifact.unwrap();
    assert_eq!(artifact.summary, expected_summary);
    assert!(!artifact.source_chain.is_empty());
    assert!(turns[0].produced_brief_ids.iter().any(|id| {
        runtime
            .storage()
            .read_brief_by_id(id)
            .unwrap()
            .is_some_and(|brief| brief.text == expected_summary)
    }));
    let transcript = runtime.storage().read_recent_transcript(20).unwrap();
    let failure_entry = transcript
        .iter()
        .find(|entry| entry.kind == crate::types::TranscriptEntryKind::RuntimeFailure)
        .unwrap();
    assert_eq!(failure_entry.data["text"], expected_summary);
    assert_eq!(
        failure_entry.data["failure_artifact"]["summary"],
        expected_summary
    );
    assert_eq!(failure_entry.data["error"], failure.operator_message);
    let events = runtime.storage().read_recent_events(256).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| {
                event.kind == "provider_dispatch_rejected"
                    && event.data["dispatch_occurred"] == false
            })
            .count(),
        1,
        "timeline attachment must not repeat the audited local conversion"
    );
    assert!(!events.iter().any(|event| {
        matches!(
            event.kind.as_str(),
            "provider_attempt_failed" | "provider_fallback" | "provider_recovery_enqueued"
        )
    }));
    // The outage only existed to shape the recorded admission failure; the
    // re-entered attempt must genuinely succeed at the provider.
    server
        .healthy
        .store(true, std::sync::atomic::Ordering::SeqCst);
    // The re-entered WorkItem re-queues from a fresh snapshot; its next
    // attempt passes the guard and succeeds without replaying the input.
    let mut requeued = None;
    for _ in 0..30 {
        clock.advance(std::time::Duration::from_secs(2));
        if let RunLoopPoll::Message(scheduled) = SchedulerDecisionExecutor::new(&runtime)
            .poll()
            .await
            .unwrap()
        {
            let is_reentry = scheduled
                .message
                .metadata
                .as_ref()
                .and_then(|metadata| metadata.get("work_queue"))
                .and_then(|work_queue| work_queue.get("work_item_id"))
                .and_then(serde_json::Value::as_str)
                == Some(work.id.as_str());
            if is_reentry {
                requeued = Some(scheduled);
                break;
            }
        }
    }
    let requeued = requeued.expect("the re-entered WorkItem must re-queue");
    assert_ne!(
        requeued.message.id, input.id,
        "the retained input must not replay"
    );
    let restart_started = std::time::Instant::now();
    let result = runtime
        .process_message_with_plan_deferred(
            requeued.message.clone(),
            requeued.dispatch_plan,
            &requeued.scheduler_decision,
        )
        .await;
    assert!(result.is_ok(), "{result:?}");
    runtime
        .finish_scheduled_message_processing(
            &requeued.message,
            requeued.running_state.current_run_id.as_deref().unwrap(),
            restart_started,
            result,
        )
        .await
        .unwrap();
    assert_eq!(server.calls.load(Ordering::SeqCst), 1);
    let settled = runtime
        .inner
        .runtime_db
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap();
    assert!(matches!(
        &settled.work_items[&work.id].state,
        WorkItemExecutionState::Runnable {
            recovery_ref: None,
            ..
        }
    ));
    assert!(runtime
        .storage()
        .read_message_by_id(&input.id)
        .unwrap()
        .is_some());
    drop(runtime);
    let restored = open_runtime_with_clock(home.path(), config, clock);
    assert!(matches!(
        restored
            .inner
            .runtime_db
            .transitions()
            .load_execution_protocol_state_if_initialized("default")
            .unwrap()
            .unwrap()
            .work_items[&work.id]
            .state,
        WorkItemExecutionState::Runnable {
            recovery_ref: None,
            ..
        }
    ));
    assert!(!matches!(
        SchedulerDecisionExecutor::new(&restored)
            .poll()
            .await
            .unwrap(),
        RunLoopPoll::Message(_)
    ));
    assert_eq!(server.calls.load(Ordering::SeqCst), 1);
}
