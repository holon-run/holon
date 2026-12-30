use super::*;
use crate::runtime::tests::support::context_config;
use tempfile::{tempdir, TempDir};

async fn timer_runtime() -> (TempDir, TempDir, RuntimeHandle, TimerRecord) {
    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        home.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    let now = runtime.now();
    let timer = TimerRecord {
        paused_remaining_ms: None,
        schedule_generation: 0,
        calendar: None,
        id: crate::ids::timer_id(),
        agent_id: "default".into(),
        created_at: now,
        duration_ms: 1_000,
        interval_ms: Some(1_000),
        repeat: true,
        status: TimerStatus::Active,
        content: holon_domain::TimerContent::default(),
        next_fire_at: Some(now),
        last_fired_at: None,
        fire_count: 0,
    };
    crate::runtime::tests::support::persist_timer_creation_for_restart(&runtime, &timer)
        .await
        .unwrap();
    (home, workspace, runtime, timer)
}

#[tokio::test]
async fn timer_pause_resume_fences_stale_producer() {
    let (_home, _workspace, runtime, _) = timer_runtime().await;
    let original = runtime
        .schedule_timer(60_000, None, Some("pause".into()))
        .await
        .unwrap();
    let paused = runtime.pause_timer(&original.id).await.unwrap();
    assert_eq!(paused.status, TimerStatus::Paused);
    assert!(paused.next_fire_at.is_none());
    assert!(paused
        .paused_remaining_ms
        .is_some_and(|ms| ms > 0 && ms <= 60_000));
    assert_eq!(runtime.pause_timer(&original.id).await.unwrap(), paused);
    let resumed = runtime.resume_timer(&original.id).await.unwrap();
    assert_eq!(resumed.status, TimerStatus::Active);
    assert_eq!(resumed.id, original.id);
    assert_eq!(resumed.content, original.content);
    assert_eq!(resumed.duration_ms, original.duration_ms);
    assert_eq!(resumed.last_fired_at, None);
    assert_eq!(runtime.resume_timer(&original.id).await.unwrap(), resumed);
    let mut stale = original;
    runtime.fire_timer_record(&mut stale).await.unwrap();
    assert_eq!(stale, resumed);
    assert!(runtime
        .runtime_db()
        .timers()
        .pending_wake(&resumed.id)
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn timer_pause_keeps_committed_wake_and_fire_history() {
    let (_home, _workspace, runtime, mut timer) = timer_runtime().await;
    runtime.fire_timer_record(&mut timer).await.unwrap();
    let original = runtime
        .runtime_db()
        .timers()
        .pending_wake(&timer.id)
        .unwrap()
        .unwrap();
    let paused = runtime.pause_timer(&timer.id).await.unwrap();
    assert_eq!(paused.fire_count, 1);
    assert_eq!(paused.last_fired_at, timer.last_fired_at);
    let pending = runtime
        .runtime_db()
        .timers()
        .pending_wake(&timer.id)
        .unwrap()
        .unwrap();
    assert_eq!(pending, original);
    assert_eq!(
        runtime.cancel_timer(&timer.id).await.unwrap().status,
        TimerStatus::Cancelled
    );
    assert!(runtime
        .runtime_db()
        .timers()
        .pending_wake(&timer.id)
        .unwrap()
        .is_none());
    assert!(runtime.resume_timer(&timer.id).await.is_err());
}

fn sample_active_timer(now: DateTime<Utc>) -> TimerRecord {
    TimerRecord {
        paused_remaining_ms: None,
        schedule_generation: 0,
        calendar: None,
        id: crate::ids::timer_id(),
        agent_id: "default".into(),
        created_at: now,
        duration_ms: 1_000,
        interval_ms: Some(1_000),
        repeat: true,
        status: TimerStatus::Active,
        content: holon_domain::TimerContent::default(),
        next_fire_at: Some(now),
        last_fired_at: None,
        fire_count: 0,
    }
}

#[test]
fn overdue_timer_pause_freezes_zero_and_interval_resumes_from_new_anchor() {
    let timer = sample_active_timer(Utc::now());
    let due = timer.next_fire_at.unwrap();
    let paused = rescheduled_timer(&timer, true, due + chrono::Duration::seconds(5))
        .unwrap()
        .unwrap();
    assert_eq!(paused.paused_remaining_ms, Some(0));
    let restart = due + chrono::Duration::hours(3);
    let resumed = rescheduled_timer(&paused, false, restart).unwrap().unwrap();
    assert_eq!(resumed.next_fire_at, Some(restart));
    assert_eq!(resumed.fire_count, 0);
    assert_eq!(resumed.interval_ms, Some(1_000));
    assert!(resumed.paused_remaining_ms.is_none());
    assert_eq!(
        next_repeating_fire_at(
            resumed.next_fire_at.unwrap(),
            restart,
            resumed.interval_ms.unwrap()
        )
        .unwrap(),
        restart + chrono::Duration::seconds(1)
    );
}

#[test]
fn calendar_timer_resume_skips_missed_and_exact_occurrences_across_dst() {
    let utc = |value: &str| value.parse::<DateTime<Utc>>().unwrap();
    let mut timer = sample_active_timer(utc("2026-03-06T13:00:00Z"));
    timer.calendar =
        Some(crate::calendar::CalendarSchedule::new("0 9 * * *", "America/New_York").unwrap());
    timer.interval_ms = None;
    timer.next_fire_at = Some(utc("2026-03-06T14:00:00Z"));
    let paused = rescheduled_timer(&timer, true, utc("2026-03-06T13:50:00Z"))
        .unwrap()
        .unwrap();
    assert!(paused.paused_remaining_ms.is_none());
    assert_eq!(paused.calendar, timer.calendar);
    for (case, now, next) in [
        (
            "dst_spring_forward_skips_missed",
            "2026-03-07T14:00:00Z",
            "2026-03-08T13:00:00Z",
        ),
        (
            "exact_occurrence_advances_to_next_day",
            "2026-03-09T13:00:00Z",
            "2026-03-10T13:00:00Z",
        ),
    ] {
        let resumed = rescheduled_timer(&paused, false, utc(now))
            .unwrap()
            .unwrap();
        assert_eq!(resumed.next_fire_at, Some(utc(next)), "case={case}");
        assert_eq!(resumed.fire_count, 0, "case={case}");
        assert_eq!(resumed.calendar, timer.calendar, "case={case}");
    }
}

#[tokio::test]
async fn terminal_timer_queue_keeps_generated_current_and_history() {
    use crate::runtime_db::transitions::{
        AgentStateMutation, PreparedQueueTransition, QueueMutation, QueueOperation,
        QueueTransitionCommand,
    };
    for status in [QueueEntryStatus::Dropped, QueueEntryStatus::Quarantined] {
        let (_home, _workspace, runtime, mut timer) = timer_runtime().await;
        runtime.await_initial_resources().await;
        let _refresh = runtime.hold_resource_refresh_for_test().await.unwrap();
        runtime.fire_timer_record(&mut timer).await.unwrap();
        let wake = runtime
            .runtime_db()
            .timers()
            .pending_wake(&timer.id)
            .unwrap()
            .unwrap();
        let expected = runtime
            .runtime_db()
            .queue_entries()
            .latest(&wake.message_id)
            .unwrap()
            .unwrap();
        let mut terminal = expected.clone();
        terminal.status = status;
        let mut owner = runtime.begin_mutation().await.unwrap();
        owner
            .prepare_current_query(Some(&crate::runtime_db::current_query::CurrentSelection {
                events_after: Some(0),
                ..Default::default()
            }))
            .await
            .unwrap();
        let mut next = owner.state.clone();
        next.pending = next.pending.saturating_sub(1);
        let queue = PreparedQueueTransition::new(QueueTransitionCommand {
            agent_id: "default".into(),
            operation: QueueOperation::Settle,
            mutation: QueueMutation::CompareAndSet {
                expected,
                record: terminal,
            },
            scheduler_claim_work_item: None,
            agent_state: Some(AgentStateMutation {
                expected: Some(Box::new(owner.state.clone())),
                record: Box::new(next),
            }),
            message_evidence: Vec::new(),
            transcript_entries: Vec::new(),
            turn_record: None,
            audit_events: vec![AuditEvent::legacy(
                "terminal_timer_test",
                serde_json::json!({}),
            )],
            notify_scheduler: false,
            fault: None,
            brief_evidence: Vec::new(),
        });
        owner
            .commit_prepared_queue(crate::ids::audit_event_id(), queue)
            .await
            .unwrap();
        drop(owner);
        assert!(runtime
            .runtime_db()
            .timers()
            .pending_wake(&timer.id)
            .unwrap()
            .is_none());
        let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
            agent_id: "default".into(),
            identity_incarnation: runtime.inner.identity_incarnation,
        };
        runtime
                .runtime_db()
                .transaction(|tx| {
                    tx.execute_batch(
                        "DROP TABLE IF EXISTS current_read_qualification; DROP TABLE IF EXISTS current_read_revisions;",
                    )?;
                    let page = crate::runtime_db::current_query::prepare_event_page(
                        tx,
                        &scope,
                        &runtime.inner.input_evidence_budget,
                        None,
                        Some(0),
                        100,
                        crate::storage::EventLogPageOrder::Asc,
                        |_| true,
                    )?;
                    assert!(page
                        .events()
                        .any(|event| event.kind == "timer_wake_terminal_retired"));
                    Ok(())
                })
                .unwrap();
    }
}

#[tokio::test]
async fn timer_queue_head_quarantine_keeps_current_and_scheduling_ack() {
    use crate::runtime_db::transitions::{
        AgentStateMutation, PreparedInputTransition, QueueHeadNoProgressCommand,
        QueueHeadNoProgressOutcome,
    };
    let (_home, _workspace, runtime, mut timer) = timer_runtime().await;
    runtime.await_initial_resources().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await.unwrap();
    runtime.fire_timer_record(&mut timer).await.unwrap();
    let wake = runtime
        .runtime_db()
        .timers()
        .pending_wake(&timer.id)
        .unwrap()
        .unwrap();
    let expected = runtime
        .runtime_db()
        .queue_entries()
        .latest(&wake.message_id)
        .unwrap()
        .unwrap();
    let mut terminal = expected.clone();
    terminal.status = QueueEntryStatus::Quarantined;
    let mut owner = runtime.begin_mutation().await.unwrap();
    owner
        .prepare_current_query(Some(&crate::runtime_db::current_query::CurrentSelection {
            events_after: Some(0),
            ..Default::default()
        }))
        .await
        .unwrap();
    let mut next = owner.state.clone();
    next.pending = next.pending.saturating_sub(1);
    let command = QueueHeadNoProgressCommand {
        agent_id: "default".into(),
        expected,
        quarantined: terminal,
        agent_state: AgentStateMutation {
            expected: Some(Box::new(owner.state.clone())),
            record: Box::new(next),
        },
        reason: "timer queue recovery fixture".into(),
        scenario_class: None,
        max_attempts: 1,
        fault: None,
    };
    let prepared = PreparedInputTransition::queue_head_no_progress(
        owner.input_evidence_scope(),
        crate::ids::audit_event_id(),
        runtime.now(),
        command,
    )
    .unwrap();
    let (commit, outcome) = owner
        .commit_prepared_queue_progress(prepared)
        .await
        .unwrap();
    assert!(matches!(
        outcome,
        Some(QueueHeadNoProgressOutcome::Quarantined { .. })
    ));
    // The owner consumes and strips the authoritative delta on publication.
    let published = runtime.inner.mutation_owner.capture().unwrap().unwrap();
    let scheduling = published
        .scheduling
        .as_ref()
        .expect("published Timer domain");
    assert!(scheduling.coverage().pending_wakes_complete);
    assert!(scheduling.coverage().pending_wakes.is_empty());
    assert!(commit
        .effects
        .audit_events
        .iter()
        .any(|event| event.kind == "timer_wake_terminal_retired"));
    assert!(commit
        .effects
        .audit_events
        .windows(2)
        .all(|events| events[0].event_seq < events[1].event_seq));
    assert!(runtime
        .runtime_db()
        .timers()
        .pending_wake(&timer.id)
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn timer_current_recovery_scheduler_consumes_wait_wake() {
    let (_home, _workspace, runtime, mut timer) = timer_runtime().await;
    runtime.await_initial_resources().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await.unwrap();
    let work = Box::pin(runtime.create_work_item(
        "original timer recovery".into(),
        Some(crate::types::WorkItemPlanStatus::Ready),
        None,
        Vec::new(),
    ))
    .await
    .unwrap();
    runtime.pick_work_item(work.id.clone()).await.unwrap();
    Box::pin(runtime.register_wait_for(
        "default",
        Some(work.id),
        WaitForWakeKind::Timer,
        Some(timer.id.clone()),
        "wait for timer".into(),
        None,
    ))
    .await
    .unwrap();
    let selection = crate::runtime_db::current_query::CurrentSelection {
        events_after: Some(0),
        ..Default::default()
    };
    let mut owner = runtime.begin_mutation().await.unwrap();
    owner.prepare_current_query(Some(&selection)).await.unwrap();
    drop(owner);
    runtime.fire_timer_record(&mut timer).await.unwrap();
    drop(_refresh);
    let outcome = tokio::time::timeout(
        Duration::from_secs(5),
        crate::runtime::scheduler_executor::SchedulerDecisionExecutor::new(&runtime).poll(),
    )
    .await
    .unwrap()
    .unwrap();
    let crate::runtime::scheduler_executor::RunLoopPoll::Message(scheduled) = outcome else {
        panic!("Timer wait must be runnable")
    };
    assert_eq!(scheduled.message.kind, MessageKind::TimerTick);
}

#[tokio::test]
async fn timer_current_recovery_archive_keeps_original_suppression_event() {
    let (_home, _workspace, runtime, mut timer) = timer_runtime().await;
    runtime.await_initial_resources().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await.unwrap();
    runtime.fire_timer_record(&mut timer).await.unwrap();
    runtime.fire_timer_record(&mut timer).await.unwrap();
    let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
        agent_id: "default".into(),
        identity_incarnation: runtime.inner.identity_incarnation,
    };
    runtime
            .runtime_db()
            .transaction(|tx| {
                tx.execute_batch(
                    "DROP TABLE IF EXISTS current_read_qualification; DROP TABLE IF EXISTS current_read_revisions;",
                )?;
                let page = crate::runtime_db::current_query::prepare_event_page(
                    tx,
                    &scope,
                    &runtime.inner.input_evidence_budget,
                    None,
                    Some(0),
                    100,
                    crate::storage::EventLogPageOrder::Asc,
                    |_| true,
                )?;
                assert!(page
                    .events()
                    .any(|event| event.kind == "timer_wake_suppressed"));
                Ok(())
            })
            .unwrap();
}

#[tokio::test(start_paused = true)]
async fn repeat_timer_suppressed_wake_keeps_complete_current_event_ack() {
    let (_home, _workspace, runtime, mut timer) = timer_runtime().await;
    runtime.await_initial_resources().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await.unwrap();
    let selection = crate::runtime_db::current_query::CurrentSelection {
        events_after: Some(0),
        ..Default::default()
    };
    let mut owner = runtime.begin_mutation().await.unwrap();
    owner.prepare_current_query(Some(&selection)).await.unwrap();
    drop(owner);
    runtime.fire_timer_record(&mut timer).await.unwrap();
    let first = runtime
        .runtime_db()
        .timers()
        .pending_wake(&timer.id)
        .unwrap()
        .unwrap();
    tokio::time::advance(Duration::from_millis(1_000)).await;
    runtime.fire_timer_record(&mut timer).await.unwrap();
    assert_eq!(timer.fire_count, 2);
    assert_eq!(
        runtime
            .runtime_db()
            .timers()
            .pending_wake(&timer.id)
            .unwrap()
            .unwrap()
            .message_id,
        first.message_id
    );
    assert_eq!(runtime.agent_state().await.unwrap().pending, 1);
    assert!(runtime.inner.mutation_owner.capture().unwrap().is_some());
    let events = runtime.storage().read_recent_events(100).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "timer_wake_suppressed")
            .count(),
        1
    );
}

#[tokio::test]
async fn timer_cancel_bound_work_keeps_complete_current_event_ack() {
    let (_home, _workspace, runtime, timer) = timer_runtime().await;
    runtime.await_initial_resources().await;
    let _refresh = runtime.hold_resource_refresh_for_test().await.unwrap();
    let work = Box::pin(runtime.create_work_item(
        "cancel exact timer wait".into(),
        None,
        None,
        Vec::new(),
    ))
    .await
    .unwrap();
    let registration = Box::pin(runtime.register_wait_for(
        "default",
        Some(work.id.clone()),
        WaitForWakeKind::Timer,
        Some(timer.id.clone()),
        "waiting".into(),
        None,
    ))
    .await
    .unwrap();
    let selection = crate::runtime_db::current_query::CurrentSelection {
        events_after: Some(0),
        ..Default::default()
    };
    let mut owner = runtime.begin_mutation().await.unwrap();
    owner.prepare_current_query(Some(&selection)).await.unwrap();
    drop(owner);
    assert_eq!(
        runtime.cancel_timer(&timer.id).await.unwrap().status,
        TimerStatus::Cancelled
    );
    let wait = runtime
        .runtime_db()
        .wait_conditions()
        .latest_for_agent("default")
        .unwrap()
        .into_iter()
        .find(|wait| wait.id == registration.condition.id)
        .unwrap();
    assert_eq!(wait.status, WaitConditionStatus::Cancelled);
    let work = runtime.latest_work_item(&work.id).await.unwrap().unwrap();
    assert!(work.blocked_by.is_none());
    assert!(work.blocked_by_wait_id.is_none());
    let execution = runtime
        .runtime_db()
        .transitions()
        .load_execution_protocol_state_if_initialized("default")
        .unwrap()
        .unwrap();
    assert!(matches!(
        &execution.work_items[&work.id].state,
        crate::domain::execution_protocol::WorkItemExecutionState::Paused { reason, .. }
            if reason == "timer_cancelled"
    ));
    assert!(runtime.inner.mutation_owner.capture().unwrap().is_some());
    let events = runtime.storage().read_recent_events(100).unwrap();
    assert!(events.iter().any(|event| event.id
        == format!(
            "audit:timer-work-item-cancelled:{}:{}",
            work.id, work.revision
        )));
    runtime.cancel_timer(&timer.id).await.unwrap();
    assert_eq!(runtime.storage().read_recent_events(100).unwrap(), events);
    let scope = crate::runtime::resident_input_evidence::InputEvidenceScope {
        agent_id: "default".into(),
        identity_incarnation: runtime.inner.identity_incarnation,
    };
    runtime
            .runtime_db()
            .transaction(|tx| {
                tx.execute_batch(
                    "DROP TABLE IF EXISTS current_read_qualification; DROP TABLE IF EXISTS current_read_revisions;",
                )?;
                let page = crate::runtime_db::current_query::prepare_event_page(
                    tx,
                    &scope,
                    &runtime.inner.input_evidence_budget,
                    None,
                    Some(0),
                    100,
                    crate::storage::EventLogPageOrder::Asc,
                    |_| true,
                )?;
                assert!(page
                    .events()
                    .any(|event| event.kind == "wait_condition_cancelled"));
                Ok(())
            })
            .unwrap();
}

#[tokio::test]
async fn repeat_timer_cancel_preserves_first_original_audit() {
    let (_home, _workspace, runtime, timer) = timer_runtime().await;
    let cancelled = runtime.cancel_timer(&timer.id).await.unwrap();
    assert_eq!(cancelled.status, TimerStatus::Cancelled);
    assert!(cancelled.next_fire_at.is_none());
    let events = runtime.storage().read_recent_events(100).unwrap();
    let original = events
        .iter()
        .find(|event| {
            event.kind == "timer_cancelled"
                && event.data["timer_id"] == serde_json::json!(timer.id)
                && event.data.get("fire_count").is_some()
        })
        .expect("first cancellation preserves the original audit");
    assert_eq!(
        original.data["fire_count"],
        serde_json::json!(timer.fire_count)
    );
    assert_eq!(
        original.data["status"],
        serde_json::to_value(TimerStatus::Cancelled).unwrap()
    );
    assert!(original.data["dropped_message_id"].is_null());
    assert_eq!(runtime.cancel_timer(&timer.id).await.unwrap(), cancelled);
    assert_eq!(runtime.storage().read_recent_events(100).unwrap(), events);
}

async fn cancelled_timer_schedule_finishes_owned_installation(fault: Option<TransitionFaultPoint>) {
    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let runtime = RuntimeHandle::new(
        "default",
        home.path().to_path_buf(),
        workspace.path().to_path_buf(),
        "http://127.0.0.1:7878".into(),
        Arc::new(crate::provider::StubProvider::new("unused")),
        "default".into(),
        context_config(),
    )
    .unwrap();
    if let Some(fault) = fault {
        runtime.inject_next_transition_fault(fault);
    }
    let installation = runtime.inner.installation_barrier.lock().await;
    let caller = tokio::spawn({
        let runtime = runtime.clone();
        async move {
            runtime
                .schedule_timer(0, None, Some("owned timer".into()))
                .await
        }
    });
    let timer = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(timer) = runtime.storage().latest_timer_records().unwrap().pop() {
                assert!(runtime.inner.mutation_owner.capture().is_err());
                break timer;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("creation SQL must finish while installation is blocked");
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    drop(installation);
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        runtime.join_idle_owned_tasks(),
    )
    .await
    .unwrap()
    .unwrap();
    let latest = runtime
        .storage()
        .latest_timer_record(&timer.id)
        .unwrap()
        .unwrap();
    assert_eq!(latest.status, TimerStatus::Completed);
    assert_eq!(latest.fire_count, 1);
    assert_eq!(runtime.storage().latest_timer_records().unwrap().len(), 1);
    assert_eq!(runtime.agent_state().await.unwrap().pending, 1);
    assert_eq!(runtime.inner.agent.lock().await.queue.len(), 1);
    assert_eq!(
        runtime
            .storage()
            .read_recent_events(64)
            .unwrap()
            .iter()
            .filter(|event| event.kind == "timer_created")
            .count(),
        1
    );
}

#[tokio::test]
async fn cancelled_timer_schedule_finishes_installation_with_and_without_fault() {
    for (case, fault) in [
        ("clean_commit", None),
        (
            "before_cache_update_fault",
            Some(TransitionFaultPoint::BeforeCacheUpdate),
        ),
    ] {
        let _ = case;
        cancelled_timer_schedule_finishes_owned_installation(fault).await;
    }
}

#[tokio::test]
async fn accepted_timer_blocked_on_owner_remains_active_without_spawning_after_retirement() {
    let (_home, _workspace, runtime, _) = timer_runtime().await;
    let owner = runtime.begin_mutation().await.unwrap();
    let mut caller = Box::pin(runtime.schedule_timer(
        3_600_000,
        Some(3_600_000),
        Some("accepted before retirement".into()),
    ));
    assert!(futures_util::poll!(caller.as_mut()).is_pending());
    runtime.retire_instance_locally("runtime_unloaded").await;
    runtime.inner.control_cancellations.cancel_local_producers();
    drop(owner);
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        runtime.join_owned_mutations(),
    )
    .await
    .unwrap()
    .unwrap();
    runtime.inner.control_cancellations.cancel_local_producers();
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        runtime.inner.control_cancellations.drain_retiring(),
    )
    .await
    .unwrap()
    .unwrap();
    let timer = caller.await.unwrap();
    let saved = runtime
        .inner
        .runtime_db
        .timers()
        .latest(&timer.id)
        .unwrap()
        .unwrap();
    assert_eq!(saved.status, TimerStatus::Active);
    assert_eq!(saved.fire_count, 0);
    assert!(runtime
        .inner
        .control_cancellations
        .timer_for(&timer.id)
        .is_empty());
    assert_ne!(
        runtime.agent_state().await.unwrap().status,
        AgentStatus::Stopped
    );
}

#[tokio::test]
async fn timer_fire_precommit_failure_keeps_state_and_queue_private() {
    let (_home, _workspace, runtime, mut timer) = timer_runtime().await;
    let previous = runtime.agent_state().await.unwrap();
    runtime.inject_next_transition_fault(TransitionFaultPoint::AfterCanonicalWrites);
    assert!(runtime.fire_timer_record(&mut timer).await.is_err());
    assert_eq!(runtime.agent_state().await.unwrap(), previous);
    assert_eq!(runtime.storage().read_agent().unwrap().unwrap(), previous);
    assert!(runtime.inner.agent.lock().await.queue.is_empty());
    assert_eq!(
        runtime
            .storage()
            .latest_timer_record(&timer.id)
            .unwrap()
            .unwrap()
            .fire_count,
        0
    );
    assert!(runtime
        .inner
        .runtime_db
        .timers()
        .pending_wake(&timer.id)
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn timer_known_publication_recovery_preserves_compound_queue_and_cancel() {
    let (_home, _workspace, runtime, mut timer) = timer_runtime().await;
    let work = Box::pin(runtime.create_work_item(
        "recover triggered timer Wait".into(),
        None,
        None,
        Vec::new(),
    ))
    .await
    .unwrap();
    let registration = Box::pin(runtime.register_wait_for(
        "default",
        Some(work.id),
        WaitForWakeKind::Timer,
        Some(timer.id.clone()),
        "timer wake".into(),
        None,
    ))
    .await
    .unwrap();
    runtime.inject_next_transition_fault(TransitionFaultPoint::BeforeCacheUpdate);
    assert!(runtime.fire_timer_record(&mut timer).await.is_err());
    assert!(runtime.inner.mutation_owner.capture().is_err());
    assert!(runtime.inner.agent.lock().await.queue.is_empty());
    assert_eq!(
        runtime
            .storage()
            .latest_timer_record(&timer.id)
            .unwrap()
            .unwrap()
            .fire_count,
        1
    );
    let mutation = runtime.begin_mutation().await.unwrap();
    assert_eq!(mutation.state.pending, 1);
    assert_eq!(mutation.queue.len(), 1);
    let message_id = mutation.queue.selections().next().unwrap().id.clone();
    let message_key = crate::runtime::resident_input_evidence::InputEvidenceKey::new(
        crate::runtime::resident_input_evidence::InputEvidenceFamily::Message,
        &message_id,
    );
    let inputs = mutation
        .capture_scoped_input_roots_read(
            "test.waiting.mutation",
            [message_key.clone()].into(),
            Default::default(),
            false,
            None,
            None,
        )
        .unwrap();
    assert!(inputs.lookup(&message_key).unwrap().is_some());
    drop(inputs);
    let work = mutation
        .capture_work(&super::super::resident_work::WorkCaptureRequest::current())
        .unwrap();
    let wait = work
        .lookup(&super::super::resident_work::WorkKey::new(
            super::super::resident_work::WorkFamily::Wait,
            &registration.condition.id,
        ))
        .unwrap()
        .unwrap();
    assert!(matches!(
        &wait.record,
        super::super::resident_work::CanonicalWorkRecord::Wait(wait)
            if wait.status == WaitConditionStatus::Triggered
                && wait.trigger_message_id() == Some(message_id.as_str())
    ));
    drop(work);
    drop(mutation);
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .timers()
            .pending_wake(&timer.id)
            .unwrap()
            .unwrap()
            .message_id,
        message_id
    );
    let cancelled = runtime.cancel_timer(&timer.id).await.unwrap();
    assert_eq!(cancelled.status, TimerStatus::Cancelled);
    assert_eq!(runtime.agent_state().await.unwrap().pending, 0);
    assert!(runtime.inner.agent.lock().await.queue.is_empty());
    assert_eq!(
        runtime
            .inner
            .runtime_db
            .queue_entries()
            .latest(&message_id)
            .unwrap()
            .unwrap()
            .status,
        QueueEntryStatus::Dropped
    );
}
