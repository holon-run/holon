#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn parent_cleanup_requires_current_supervision_and_incarnation() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let child = retained_cleanup_fixture(&host, "parent-cleanup-auth");
    let denied = host
        .runtime_db()
        .agent_deletions()
        .begin_parent_cleanup(&child.agent_id, "peer", child.incarnation, 1)
        .unwrap_err();
    assert!(denied.to_string().contains("parent_not_authorized"));
    let stale_parent = host
        .runtime_db()
        .agent_deletions()
        .begin_parent_cleanup(
            &child.agent_id,
            &host.config().default_agent_id,
            child.incarnation,
            parent.instance_incarnation() + 1,
        )
        .unwrap_err();
    assert!(stale_parent
        .to_string()
        .contains("stale_parent_incarnation"));
    let stale = host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation + 1)
        .await
        .unwrap_err();
    assert!(stale.to_string().contains("stale_incarnation"));
    assert_eq!(
        host.agent_identity_record(&child.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active
    );
    assert!(host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&child.agent_id)
        .unwrap()
        .is_none());
    let job = host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap();
    assert_eq!(job.mode, AgentDeletionMode::ParentCleanup);
    let repeated = host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap();
    assert_eq!(repeated.deletion_id, job.deletion_id);
    assert!(host
        .runtime_db()
        .agent_deletions()
        .begin_parent_cleanup(&child.agent_id, "peer", child.incarnation, 1)
        .is_err());
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn idle_retirement_retries_child_followup_after_runtime_lookup() {
    let (_home, host) = test_host();
    let (parent, child) = completed_retained_child(&host).await;
    let old = host.try_get_loaded_runtime(&child.agent_id).await.unwrap();
    let generation = observe_idle_candidate(&host, &child.agent_id).await;
    host.try_retire_idle_runtime(&child.agent_id, generation)
        .await
        .unwrap();
    let mut message = MessageEnvelope::new(
        &child.agent_id,
        MessageKind::InternalFollowup,
        MessageOrigin::Task {
            task_id: child.task_handle.task_id.clone(),
        },
        AuthorityClass::ExternalEvidence,
        Priority::Normal,
        MessageBody::Text {
            text: "follow-up crossing idle exit".into(),
        },
    )
    .with_admission(
        MessageDeliverySurface::RuntimeSystem,
        AdmissionContext::RuntimeOwned,
    );
    message.metadata =
        Some(json!({"followup_via":"task_input","parent_agent_id":host.config().default_agent_id}));
    assert!(host
        .bridge()
        .enqueue_child_followup(old.clone(), message.clone())
        .await
        .unwrap());
    assert!(host.inner.runtimes.read().await.agents[&child.agent_id].generation > generation);
    let messages = host
        .agent_storage_read_only(&child.agent_id)
        .unwrap()
        .read_recent_messages(100)
        .unwrap();
    let delivered = messages
        .iter()
        .filter(|m| m.id == message.id)
        .collect::<Vec<_>>();
    assert_eq!(delivered.len(), 1);
    assert_eq!(
        delivered[0].authority_class,
        AuthorityClass::ExternalEvidence
    );
    assert!(old
        .task_input("irrelevant", "late input")
        .await
        .unwrap_err()
        .to_string()
        .contains("admission has closed"));
    assert!(old
        .task_input_with_trust(
            "irrelevant",
            "late input",
            &AuthorityClass::ExternalEvidence
        )
        .await
        .unwrap_err()
        .to_string()
        .contains("admission has closed"));
    drop(parent);
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn parent_cleanup_serializes_with_pending_settlement_without_losing_result() {
    use crate::runtime_db::task_result_settlement::{
        TaskResultSettlementDisposition, TaskResultSettlementState,
    };
    fn terminal_result(
        db: &crate::runtime_db::RuntimeDb,
        agent_id: &str,
    ) -> (TaskRecord, MessageEnvelope) {
        let task_id = format!("terminal-{agent_id}");
        let message = MessageEnvelope::new(
            agent_id,
            MessageKind::TaskResult,
            MessageOrigin::Task {
                task_id: task_id.clone(),
            },
            AuthorityClass::RuntimeInstruction,
            Priority::Normal,
            MessageBody::Text {
                text: "durable terminal result".into(),
            },
        );
        let task = TaskRecord {
            id: task_id.clone(),
            agent_id: agent_id.into(),
            kind: TaskKind::CommandTask,
            status: TaskStatus::Completed,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            parent_message_id: Some(message.id.clone()),
            work_item_id: None,
            summary: None,
            detail: Some(
                json!({"rejoin_obligation_id":task_id,"rejoin_generation":1,"parent_turn_id":"parent-turn","result":"durable terminal result"}),
            ),
            recovery: None,
        };
        db.tasks().upsert(&task).unwrap();
        (task, message)
    }
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let child = retained_cleanup_fixture(&host, "settlement-first");
    let (task, message) = terminal_result(host.runtime_db(), &child.agent_id);
    let record = host
        .runtime_db()
        .task_result_settlements()
        .ensure_pending(&task, &message, Utc::now())
        .unwrap()
        .unwrap();
    let error = host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("pending_result_settlement"));
    assert_eq!(
        host.runtime_db()
            .task_result_settlements()
            .latest_for_message(&message.id)
            .unwrap()
            .unwrap(),
        record
    );
    host.runtime_db()
        .task_result_settlements()
        .settle_owner_unavailable(
            &message.id,
            TaskResultSettlementDisposition::OwnerClosed,
            Utc::now(),
        )
        .unwrap();
    host.begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap();
    let replay = host
        .runtime_db()
        .task_result_settlements()
        .ensure_pending(&task, &message, Utc::now())
        .unwrap()
        .unwrap();
    assert_eq!(replay.state, TaskResultSettlementState::Settled);

    let child = retained_cleanup_fixture(&host, "cleanup-before-settlement");
    host.begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap();
    let (task, message) = terminal_result(host.runtime_db(), &child.agent_id);
    let error = host
        .runtime_db()
        .task_result_settlements()
        .ensure_pending(&task, &message, Utc::now())
        .unwrap_err();
    assert!(error.to_string().contains("cleanup_fenced"));
    assert!(host
        .runtime_db()
        .task_result_settlements()
        .latest_for_message(&message.id)
        .unwrap()
        .is_none());
    assert_eq!(
        host.runtime_db().tasks().latest(&task.id).unwrap().unwrap(),
        task
    );
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn parent_cleanup_serializes_with_queued_work_without_cancelling_it() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let child = retained_cleanup_fixture(&host, "parent-cleanup-queue-wins");
    let now = Utc::now();
    let queued = QueueEntryRecord {
        message_id: "cleanup-queued".into(),
        agent_id: child.agent_id.clone(),
        priority: Priority::Normal,
        status: QueueEntryStatus::Queued,
        created_at: now,
        updated_at: now,
    };
    host.runtime_db().queue_entries().upsert(&queued).unwrap();
    let error = host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("queued_or_claimed_input"));
    assert_eq!(
        host.runtime_db()
            .queue_entries()
            .latest(&queued.message_id)
            .unwrap()
            .unwrap(),
        queued
    );
    assert!(host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&child.agent_id)
        .unwrap()
        .is_none());

    let child = retained_cleanup_fixture(&host, "parent-cleanup-delete-wins");
    let job = host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap();
    let later = QueueEntryRecord {
        agent_id: child.agent_id.clone(),
        message_id: "cleanup-later".into(),
        ..queued
    };
    assert!(host
        .runtime_db()
        .queue_entries()
        .upsert(&later)
        .unwrap_err()
        .to_string()
        .contains("cleanup_fenced"));
    assert!(host
        .runtime_db()
        .queue_entries()
        .latest(&later.message_id)
        .unwrap()
        .is_none());
    assert_eq!(
        host.runtime_db()
            .agent_deletions()
            .latest_for_agent(&child.agent_id)
            .unwrap()
            .unwrap()
            .deletion_id,
        job.deletion_id
    );
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn parent_cleanup_protects_active_work_and_home_artifacts() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let child = retained_cleanup_fixture(&host, "parent-cleanup-task-blocker");
    let task = test_child_supervision_task(&child.agent_id, "cleanup-active-task");
    host.runtime_db().tasks().upsert(&task).unwrap();
    assert!(host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap_err()
        .to_string()
        .contains("active_task"));
    assert_eq!(
        host.runtime_db()
            .tasks()
            .latest(&task.id)
            .unwrap()
            .unwrap()
            .status,
        TaskStatus::Running
    );

    let child = retained_cleanup_fixture(&host, "parent-cleanup-artifact-blocker");
    let artifact = host.agent_data_dir(&child.agent_id).join("work/report.md");
    fs::create_dir_all(artifact.parent().unwrap()).unwrap();
    fs::write(&artifact, "durable result").unwrap();
    assert!(host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap_err()
        .to_string()
        .contains("home_artifact"));
    assert_eq!(fs::read_to_string(&artifact).unwrap(), "durable result");
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn parent_cleanup_recovers_only_consumed_sleep_deadlines() {
    use crate::types::{
        AdmissionContext, MessageDeliverySurface, TurnRecord, TurnTerminalSummary,
        TurnTriggerSummary,
    };

    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let now = Utc::now();
    let old = now - chrono::Duration::weeks(4);
    for (id, deadline, recoverable) in [
        ("clean", None, true),
        ("residue", Some(old), true),
        ("unconsumed", Some(old + chrono::Duration::days(1)), false),
        ("future", Some(now + chrono::Duration::days(1)), false),
        ("unknown", Some(old), false),
        ("not-admitted", Some(old), false),
    ] {
        let child = retained_cleanup_fixture(&host, id);
        let mut state = host
            .runtime_db()
            .agent_states()
            .latest(id)
            .unwrap()
            .unwrap();
        state.status = AgentStatus::Asleep;
        state.sleeping_until = deadline;
        state.turn_index = 1;
        state.last_turn_terminal = Some(TurnTerminalRecord {
            turn_id: format!("settled-{id}"),
            turn_index: 1,
            kind: TurnTerminalKind::Completed,
            reason: None,
            last_assistant_message: None,
            no_brief_reason: None,
            checkpoint: None,
            completed_at: now,
            duration_ms: 4,
        });
        let terminal = state.last_turn_terminal.as_ref().unwrap();
        let mut turn = TurnRecord::new(id, &terminal.turn_id, 1);
        turn.created_at = now - chrono::Duration::days(27);
        turn.terminal = Some(TurnTerminalSummary::from_terminal(terminal));
        if id != "unknown" {
            let mut tick = MessageEnvelope::new(
                id,
                MessageKind::SystemTick,
                MessageOrigin::System {
                    subsystem: "sleep_duration".into(),
                },
                AuthorityClass::RuntimeInstruction,
                Priority::Next,
                MessageBody::Text {
                    text: "sleep duration elapsed".into(),
                },
            )
            .with_admission(
                MessageDeliverySurface::RuntimeSystem,
                AdmissionContext::RuntimeOwned,
            );
            tick.created_at = old;
            tick.metadata = Some(serde_json::json!({"sleep_wait":{"sleeping_until":old}}));
            turn.trigger = Some(TurnTriggerSummary::from_message(&tick));
            if id != "not-admitted" {
                turn.input_message_ids.push(tick.id.clone());
            }
            host.runtime_db().messages().upsert(&tick).unwrap();
        }
        host.runtime_db().turn_records().upsert(&turn).unwrap();
        host.runtime_db()
            .agent_states()
            .upsert_for_fixture(&state)
            .unwrap();
        for recovered in [false, true] {
            if recovered {
                let runtime = host.get_or_create_agent(id).await.unwrap();
                runtime.wait_for_bootstrap().await.unwrap();
            }
            let blocked = deadline.is_some() && !(recovered && recoverable);
            let listed = ready_observer(|| parent.list_subagents(None, None, true)).await;
            let diagnostic = listed
                .subagents
                .iter()
                .find(|row| row.agent_id == id)
                .unwrap()
                .cleanup
                .as_ref()
                .unwrap();
            assert_eq!(
                diagnostic.blocker.as_deref(),
                blocked.then_some("runtime_execution_or_wake"),
                "{id} recovered={recovered}"
            );
            if blocked {
                let error = host
                    .begin_parent_agent_deletion(&parent, id, child.incarnation)
                    .await
                    .unwrap_err();
                assert!(
                    error.to_string().contains("runtime_execution_or_wake"),
                    "{error}"
                );
                assert_eq!(
                    host.runtime_db()
                        .agent_states()
                        .latest(id)
                        .unwrap()
                        .unwrap()
                        .sleeping_until,
                    deadline
                );
            } else if recovered {
                let job = host
                    .begin_parent_agent_deletion(&parent, id, child.incarnation)
                    .await
                    .unwrap();
                host.execute_deletion_job(job).await.unwrap();
            }
        }
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn parent_cleanup_allows_historical_failure_without_cancelling_live_work() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let child = retained_cleanup_fixture(&host, "parent-cleanup-historical-failure");
    let mut state = host
        .runtime_db()
        .agent_states()
        .latest(&child.agent_id)
        .unwrap()
        .unwrap();
    state.status = AgentStatus::Asleep;
    state.last_turn_terminal = Some(TurnTerminalRecord {
        turn_id: "failed-turn".into(),
        turn_index: 2,
        kind: TurnTerminalKind::Aborted,
        reason: Some("provider failed".into()),
        last_assistant_message: None,
        no_brief_reason: None,
        checkpoint: None,
        completed_at: Utc::now(),
        duration_ms: 4,
    });
    state.last_runtime_failure = Some(RuntimeFailureSummary {
        occurred_at: Utc::now(),
        summary: "provider_dispatch_rejected".into(),
        phase: RuntimeFailurePhase::RuntimeTurn,
        detail_hint: Some("settled after failure".into()),
        failure_artifact: None,
        daemon_pid: None,
    });
    let diagnostic = state.last_runtime_failure.clone();
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&state)
        .unwrap();
    let job = host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap();
    assert_eq!(
        host.runtime_db()
            .agent_states()
            .latest(&child.agent_id)
            .unwrap()
            .unwrap()
            .last_runtime_failure,
        diagnostic
    );
    host.execute_deletion_job(job).await.unwrap();
    assert_eq!(
        host.agent_identity_record(&child.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );

    let child = retained_cleanup_fixture(&host, "parent-cleanup-failure-plus-task");
    let mut state = host
        .runtime_db()
        .agent_states()
        .latest(&child.agent_id)
        .unwrap()
        .unwrap();
    state.last_runtime_failure = diagnostic;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&state)
        .unwrap();
    let task = test_child_supervision_task(&child.agent_id, "cleanup-failure-active-task");
    host.runtime_db().tasks().upsert(&task).unwrap();
    assert!(host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap_err()
        .to_string()
        .contains("active_task"));
    assert_eq!(
        host.runtime_db()
            .tasks()
            .latest(&task.id)
            .unwrap()
            .unwrap()
            .status,
        TaskStatus::Running
    );
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn parent_cleanup_allows_retention_state_and_retained_outputs() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();

    // Real runtime output and WorkItem state no longer block cleanup.
    let child = retained_cleanup_fixture(&host, "parent-cleanup-output");
    let home = host.agent_data_dir(&child.agent_id);
    for path in [
        "tool-artifacts/result.log",
        "task-output/task.log",
        "work-items/work-id/plan.md",
    ] {
        let artifact = home.join(path);
        fs::create_dir_all(artifact.parent().unwrap()).unwrap();
        fs::write(artifact, "runtime output").unwrap();
    }
    let mut task = test_child_supervision_task(&child.agent_id, "cleanup-output-task");
    task.status = TaskStatus::Completed;
    task.detail = Some(json!({"output_path": home.join("task-output/task.log")}));
    host.runtime_db().tasks().upsert(&task).unwrap();
    let job = host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap();
    host.execute_deletion_job(job).await.unwrap();
    assert!(!home.exists());
    assert_eq!(
        host.agent_identity_record(&child.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );

    // An open WorkItem is the parent's call, not a cleanup blocker.
    let child = retained_cleanup_fixture(&host, "parent-cleanup-work-item");
    let work_item = WorkItemRecord::new(&child.agent_id, "still open", WorkItemState::Open);
    host.runtime_db()
        .work_items()
        .insert_new(&work_item)
        .unwrap();
    host.begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap();

    // An active timer is the parent's call too.
    let child = retained_cleanup_fixture(&host, "parent-cleanup-timer");
    host.runtime_db()
        .timers()
        .upsert(&startup_timer_fixture(
            "cleanup-active-timer",
            &child.agent_id,
            TimerStatus::Active,
            None,
            Some(Utc::now() + chrono::Duration::hours(1)),
        ))
        .unwrap();
    let wake_created_at = crate::runtime_db::migrations::timestamp(Utc::now());
    host.runtime_db()
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO timer_wakes (timer_id, message_id, fire_count, status, created_at, updated_at) \
                     VALUES ('cleanup-active-timer', 'cleanup-timer-wake-message', 1, 'pending', ?1, ?1)",
                    [wake_created_at.as_str()],
                )?;
                Ok(())
            })
            .unwrap();
    let job = host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap();
    // Inspect cancellation before the timer and wake history are purged.
    pause_deletion_before_private_purge(&host, job).await;
    assert_eq!(
        host.runtime_db()
            .timers()
            .latest("cleanup-active-timer")
            .unwrap()
            .unwrap()
            .status,
        TimerStatus::Cancelled
    );
    let wake_status = host
        .runtime_db()
        .transaction(|tx| {
            let status: String = tx.query_row(
                "SELECT status FROM timer_wakes WHERE message_id = 'cleanup-timer-wake-message'",
                [],
                |row| row.get(0),
            )?;
            Ok(status)
        })
        .unwrap();
    assert_eq!(wake_status, "cancelled");
    resume_deletion_after_archive_failure(&host, &child.agent_id).await;
    assert!(host
        .runtime_db()
        .timers()
        .latest("cleanup-active-timer")
        .unwrap()
        .is_none());

    // Protected artifacts still block.
    let child = retained_cleanup_fixture(&host, "parent-cleanup-protected-artifact");
    let created_at = crate::runtime_db::migrations::timestamp(Utc::now());
    host.runtime_db()
            .transaction(|tx| {
                tx.execute(
                    "INSERT INTO artifact_metadata (evidence_id, agent_id, created_at, kind, payload_json) \
                     VALUES ('evidence-protected', ?1, ?2, 'result', '{}')",
                    [child.agent_id.as_str(), created_at.as_str()],
                )?;
                Ok(())
            })
            .unwrap();
    assert!(host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap_err()
        .to_string()
        .contains("protected_artifact"));
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn subagent_reminder_reports_retention_state_and_defers_busy_parent() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let child = retained_cleanup_fixture(&host, "reminder-retention");
    let work_item = WorkItemRecord::new(&child.agent_id, "still open", WorkItemState::Open);
    host.runtime_db()
        .work_items()
        .insert_new(&work_item)
        .unwrap();

    let now = Utc::now();
    host.runtime_db()
        .scan_subagent_cleanup(None, 16, now, chrono::Duration::zero(), true)
        .unwrap();
    let message = host
        .runtime_db()
        .pending_subagent_reminders(None, 16)
        .unwrap()
        .pop()
        .expect("retention state must not suppress a reminder");
    let MessageBody::Text { text } = &message.body else {
        panic!("reminder body should be text");
    };
    assert!(text.contains("reminder-retention"), "{text}");
    assert!(text.contains("open_work_item"), "{text}");

    // A busy parent defers delivery and keeps the outbox pending.
    let mut state = parent.agent_state().await.unwrap();
    state.status = AgentStatus::AwakeRunning;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&state)
        .unwrap();
    assert!(!host
        .runtime_db()
        .subagent_reminder_is_current(&message)
        .unwrap());
    assert_eq!(
        host.runtime_db()
            .pending_subagent_reminders(None, 16)
            .unwrap()[0]
            .id,
        message.id
    );

    // Once the parent is idle again, the same reminder is deliverable.
    state.status = AgentStatus::AwakeIdle;
    host.runtime_db()
        .agent_states()
        .upsert_for_fixture(&state)
        .unwrap();
    assert!(host
        .runtime_db()
        .subagent_reminder_is_current(&message)
        .unwrap());
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_trash_uses_full_ids_and_recovers_only_unambiguous_legacy_paths() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let mut jobs = Vec::new();
    for id in ["unique.a", "unique.b"] {
        let child = retained_cleanup_fixture(&host, id);
        let home = host.agent_data_dir(id);
        fs::create_dir_all(home.join("tool-artifacts")).unwrap();
        fs::write(home.join("tool-artifacts/output.log"), id).unwrap();
        let mut job = host
            .begin_parent_agent_deletion(&parent, id, child.incarnation)
            .await
            .unwrap();
        job.phase = AgentDeletionPhase::Home;
        host.runtime_db().agent_deletions().update(&job).unwrap();
        let trash = home.with_file_name(format!("{id}.deleting_trash"));
        fs::rename(home, &trash).unwrap();
        jobs.push((job, trash));
    }
    let (job, first) = jobs.remove(0);
    host.execute_deletion_job(job).await.unwrap();
    assert!(!first.exists());
    assert_eq!(
        fs::read_to_string(jobs[0].1.join("tool-artifacts/output.log")).unwrap(),
        "unique.b"
    );
    let (job, second) = jobs.remove(0);
    host.execute_deletion_job(job).await.unwrap();
    assert!(!second.exists());

    for ambiguous in [false, true] {
        let id = if ambiguous {
            "legacy-ambiguous.a"
        } else {
            "legacy-unique.a"
        };
        let child = retained_cleanup_fixture(&host, id);
        let home = host.agent_data_dir(id);
        fs::create_dir_all(home.join("tool-artifacts")).unwrap();
        fs::write(home.join("tool-artifacts/output.log"), "retained").unwrap();
        let mut job = host
            .begin_parent_agent_deletion(&parent, id, child.incarnation)
            .await
            .unwrap();
        job.phase = AgentDeletionPhase::Home;
        host.runtime_db().agent_deletions().update(&job).unwrap();
        let legacy = home.with_extension("deleting_trash");
        fs::rename(home, &legacy).unwrap();
        if ambiguous {
            retained_cleanup_fixture(&host, "legacy-ambiguous.b");
            let error = host.execute_deletion_job(job).await.unwrap_err();
            assert!(error
                .to_string()
                .contains("ambiguous legacy agent home trash"));
            host.sweep_orphan_agent_home_trash().await.unwrap();
            assert_eq!(
                fs::read_to_string(legacy.join("tool-artifacts/output.log")).unwrap(),
                "retained"
            );
        } else {
            host.execute_deletion_job(job).await.unwrap();
            assert!(!legacy.exists());
            assert_eq!(
                host.agent_identity_record(id).unwrap().unwrap().status,
                AgentRegistryStatus::Deleted
            );
        }
    }
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn both_deletion_policies_preserve_other_identity_trash_aliases() {
    for operator in [false, true] {
        for target_uses_full_alias in [false, true] {
            for target_home_present in [false, true] {
                let (_home, host) = test_host();
                let parent = host.default_runtime().await.unwrap();
                let (target_id, other_id) = if target_uses_full_alias {
                    ("trash-alias.a", "trash-alias.a.b")
                } else {
                    ("trash-alias.a.b", "trash-alias.a")
                };
                let target = retained_cleanup_fixture(&host, target_id);
                let other = retained_cleanup_fixture(&host, other_id);
                let target_home = host.agent_data_dir(target_id);
                let other_home = host.agent_data_dir(other_id);
                if target_home_present {
                    fs::create_dir_all(target_home.join("tool-artifacts")).unwrap();
                    fs::write(target_home.join("tool-artifacts/output.log"), "target").unwrap();
                }
                fs::create_dir_all(other_home.join("tool-artifacts")).unwrap();
                let mut other_job = host
                    .begin_parent_agent_deletion(&parent, other_id, other.incarnation)
                    .await
                    .unwrap();
                other_job.phase = AgentDeletionPhase::Home;
                host.runtime_db()
                    .agent_deletions()
                    .update(&other_job)
                    .unwrap();
                // A safe job must preserve a deliverable added after admission,
                // including when a crash has already renamed its home.
                fs::create_dir_all(other_home.join("work")).unwrap();
                fs::write(other_home.join("work/deliverable.md"), "protected").unwrap();
                let alias = if target_uses_full_alias {
                    other_home.with_extension("deleting_trash")
                } else {
                    other_home.with_file_name(format!("{other_id}.deleting_trash"))
                };
                fs::rename(&other_home, &alias).unwrap();
                let mut job = if operator {
                    host.begin_public_agent_deletion(target_id, false, "operator")
                        .await
                        .unwrap()
                        .1
                } else {
                    host.begin_parent_agent_deletion(&parent, target_id, target.incarnation)
                        .await
                        .unwrap()
                };
                job.phase = AgentDeletionPhase::Home;
                host.runtime_db().agent_deletions().update(&job).unwrap();
                let error = host.execute_deletion_job(job).await.unwrap_err();
                assert!(
                    error
                        .to_string()
                        .contains("ambiguous legacy agent home trash"),
                    "{error:#}"
                );
                host.sweep_orphan_agent_home_trash().await.unwrap();
                assert_eq!(
                    fs::read_to_string(alias.join("work/deliverable.md")).unwrap(),
                    "protected"
                );
                assert_eq!(target_home.exists(), target_home_present);
                for agent_id in [target_id, other_id] {
                    assert_eq!(
                        host.agent_identity_record(agent_id)
                            .unwrap()
                            .unwrap()
                            .status,
                        AgentRegistryStatus::Deleting
                    );
                }
                host.shutdown().await.unwrap();
            }
        }
    }
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn operator_deletion_replay_preserves_loaded_safe_cleanup_runtime() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let child = retained_cleanup_fixture(&host, "cleanup-loaded-replay");
    let runtime = host.get_or_create_agent(&child.agent_id).await.unwrap();
    runtime.wait_for_bootstrap().await.unwrap();
    observe_idle_candidate(&host, &child.agent_id).await;
    let identity = host
        .agent_identity_record(&child.agent_id)
        .unwrap()
        .unwrap();
    let exited = Arc::new(AtomicBool::new(false));
    let (original_sender, original_receiver) = tokio::sync::oneshot::channel::<JoinHandle<()>>();
    let (started_sender, started_receiver) = tokio::sync::oneshot::channel();
    let (release_sender, release_receiver) = tokio::sync::oneshot::channel();
    let replacement_task = {
        let exited = exited.clone();
        tokio::spawn(async move {
            let original = original_receiver.await.unwrap();
            let _exit_observed = AbortObserved(exited);
            started_sender.send(()).unwrap();
            original.await.unwrap();
            // Keep replay independent of scheduler polling or cooperative exit timing.
            release_receiver.await.unwrap();
        })
    };
    let generation = {
        let mut registry = host.inner.runtimes.write().await;
        let entry = registry.agents.get_mut(&child.agent_id).unwrap();
        let original = std::mem::replace(&mut entry.task, replacement_task);
        original_sender.send(original).unwrap();
        entry.generation
    };
    tokio::time::timeout(Duration::from_secs(5), started_receiver)
        .await
        .unwrap()
        .unwrap();
    let job = host
        .begin_parent_agent_deletion(&parent, &child.agent_id, identity.incarnation)
        .await
        .unwrap();
    let replay = tokio::time::timeout(
        Duration::from_secs(5),
        host.begin_public_agent_deletion(&child.agent_id, false, "operator"),
    )
    .await
    .unwrap()
    .unwrap()
    .1;
    assert_eq!(replay.deletion_id, job.deletion_id);
    assert_eq!(replay.mode, AgentDeletionMode::ParentCleanup);
    {
        let registry = host.inner.runtimes.read().await;
        let entry = registry
            .agents
            .get(&child.agent_id)
            .expect("safe replay must leave cooperative exit to the deletion Fence phase");
        assert_eq!(entry.generation, generation);
        assert!(!entry.task.is_finished());
    }
    assert!(!exited.load(Ordering::SeqCst));
    release_sender.send(()).unwrap();
    host.execute_deletion_job(replay).await.unwrap();
    assert!(!host
        .inner
        .runtimes
        .read()
        .await
        .agents
        .contains_key(&child.agent_id));
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn cross_entry_deletion_replay_preserves_admitted_policy() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    for parent_cleanup in [true, false] {
        let child = retained_cleanup_fixture(&host, &format!("cleanup-replay-{parent_cleanup}"));
        let first = if parent_cleanup {
            host.begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
                .await
                .unwrap()
        } else {
            host.begin_public_agent_deletion(&child.agent_id, false, "operator")
                .await
                .unwrap()
                .1
        };
        let artifact = host.agent_data_dir(&child.agent_id).join("work/report.md");
        fs::create_dir_all(artifact.parent().unwrap()).unwrap();
        fs::write(&artifact, "late protected result").unwrap();
        let replay = if parent_cleanup {
            host.begin_public_agent_deletion(&child.agent_id, false, "operator")
                .await
                .unwrap()
                .1
        } else {
            host.begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
                .await
                .unwrap()
        };
        assert_eq!(replay.deletion_id, first.deletion_id);
        assert_eq!(replay.mode, first.mode);
        assert_eq!(replay.phase, first.phase);
        let parent_replay = host
            .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
            .await
            .unwrap();
        assert_eq!(parent_replay.deletion_id, first.deletion_id);
        assert_eq!(parent_replay.mode, first.mode);
        assert!(host
            .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation + 1)
            .await
            .unwrap_err()
            .to_string()
            .contains("stale_incarnation"));
        if parent_cleanup {
            assert!(host
                .execute_deletion_job(replay)
                .await
                .unwrap_err()
                .to_string()
                .contains("unregistered_home_artifact"));
            assert_eq!(
                fs::read_to_string(&artifact).unwrap(),
                "late protected result"
            );
            let failed = host
                .runtime_db()
                .agent_deletions()
                .latest_for_agent(&child.agent_id)
                .unwrap()
                .unwrap();
            assert_eq!(failed.phase, AgentDeletionPhase::Home);
            let replay = host
                .begin_public_agent_deletion(&child.agent_id, false, "operator")
                .await
                .unwrap()
                .1;
            assert_eq!(replay, failed, "operator retry cannot upgrade a safe job");
            assert!(host
                .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation + 1)
                .await
                .unwrap_err()
                .to_string()
                .contains("stale_incarnation"));
            let mut retry = replay;
            retry.next_attempt_at = None;
            host.runtime_db().agent_deletions().update(&retry).unwrap();
            assert!(host
                .execute_deletion_job(retry)
                .await
                .unwrap_err()
                .to_string()
                .contains("unregistered_home_artifact"));
            assert_eq!(
                fs::read_to_string(&artifact).unwrap(),
                "late protected result"
            );
            fs::remove_file(&artifact).unwrap();
            let mut retry = host
                .runtime_db()
                .agent_deletions()
                .latest_for_agent(&child.agent_id)
                .unwrap()
                .unwrap();
            retry.next_attempt_at = None;
            host.runtime_db().agent_deletions().update(&retry).unwrap();
            host.execute_deletion_job(retry).await.unwrap();
        } else {
            host.execute_deletion_job(replay).await.unwrap();
        }
        assert!(!artifact.exists());
    }
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn tool_and_operator_deletion_remove_real_runtime_outputs() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    for parent_cleanup in [true, false] {
        let child = retained_cleanup_fixture(&host, &format!("cleanup-parity-{parent_cleanup}"));
        let home = host.agent_data_dir(&child.agent_id);
        for name in ["media", "apps"] {
            fs::create_dir_all(home.join(name)).unwrap();
        }
        for path in [
            "tool-artifacts/tool.log",
            "task-output/task.log",
            "work-items/work/plan.md",
        ] {
            let path = home.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, "runtime-owned output").unwrap();
        }
        let job = if parent_cleanup {
            crate::tool::tools::delete_agent::execute(
                &parent,
                &json!({"agent_id":child.agent_id, "incarnation":child.incarnation}),
            )
            .await
            .unwrap();
            host.runtime_db()
                .agent_deletions()
                .latest_for_agent(&child.agent_id)
                .unwrap()
                .unwrap()
        } else {
            host.begin_public_agent_deletion(&child.agent_id, false, "operator")
                .await
                .unwrap()
                .1
        };
        host.execute_deletion_job(job).await.unwrap();
        assert!(!home.exists());
        assert_eq!(
            host.agent_identity_record(&child.agent_id)
                .unwrap()
                .unwrap()
                .status,
            AgentRegistryStatus::Deleted
        );
        assert_eq!(
            host.runtime_db()
                .agent_deletions()
                .latest_for_agent(&child.agent_id)
                .unwrap()
                .unwrap()
                .status,
            AgentDeletionStatus::Completed
        );
    }
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn both_deletion_policies_remove_clean_owned_git_worktrees() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    for parent_cleanup in [true, false] {
        let child = retained_cleanup_fixture(&host, &format!("clean-worktree-{parent_cleanup}"));
        let dir = tempdir().unwrap();
        let repo = dir.path().join("repo");
        let worktree = dir.path().join("checkout");
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .args(args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            output
        };
        git(&["init", "--quiet", repo.to_str().unwrap()]);
        git(&[
            "-C",
            repo.to_str().unwrap(),
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "--allow-empty",
            "--quiet",
            "-m",
            "fixture",
        ]);
        git(&[
            "-C",
            repo.to_str().unwrap(),
            "worktree",
            "add",
            "--quiet",
            "-b",
            "cleanup-fixture",
            worktree.to_str().unwrap(),
        ]);
        let root = register_deletion_worktree_fixture(&host, &child, &repo, &worktree);
        host.runtime_db()
            .execution_root_entries()
            .upsert(&root)
            .unwrap();
        let job = if parent_cleanup {
            host.begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
                .await
                .unwrap()
        } else {
            host.begin_public_agent_deletion(&child.agent_id, false, "operator")
                .await
                .unwrap()
                .1
        };
        host.execute_deletion_job(job).await.unwrap();
        assert!(!worktree.exists());
        assert!(repo.exists());
        let listing = git(&[
            "-C",
            repo.to_str().unwrap(),
            "worktree",
            "list",
            "--porcelain",
        ]);
        assert!(!String::from_utf8_lossy(&listing.stdout).contains(worktree.to_str().unwrap()));
        assert!(host
            .runtime_db()
            .execution_root_entries()
            .get(&root.execution_root_id)
            .unwrap()
            .unwrap()
            .removed_at
            .is_some());
        assert_eq!(
            host.agent_identity_record(&child.agent_id)
                .unwrap()
                .unwrap()
                .status,
            AgentRegistryStatus::Deleted
        );
    }
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn safe_deletion_retry_preserves_user_files_even_after_home_rename() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    for renamed in [false, true] {
        let child = retained_cleanup_fixture(&host, &format!("cleanup-late-artifact-{renamed}"));
        let home = host.agent_data_dir(&child.agent_id);
        fs::create_dir_all(&home).unwrap();
        let mut job = host
            .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
            .await
            .unwrap();
        job.phase = AgentDeletionPhase::Home;
        host.runtime_db().agent_deletions().update(&job).unwrap();
        let data = if renamed {
            let trash = home.with_extension("deleting_trash");
            fs::rename(&home, &trash).unwrap();
            trash
        } else {
            home.clone()
        };
        fs::write(data.join("report.md"), "keep").unwrap();
        let error = host.execute_deletion_job(job).await.unwrap_err();
        assert!(error.to_string().contains("unregistered_home_artifact"));
        host.sweep_orphan_agent_home_trash().await.unwrap();
        assert_eq!(fs::read_to_string(data.join("report.md")).unwrap(), "keep");
        fs::remove_file(data.join("report.md")).unwrap();
        fs::create_dir_all(data.join("tool-artifacts")).unwrap();
        fs::write(data.join("tool-artifacts/output.log"), "disposable").unwrap();
        let mut job = host
            .runtime_db()
            .agent_deletions()
            .latest_for_agent(&child.agent_id)
            .unwrap()
            .unwrap();
        job.next_attempt_at = None;
        host.runtime_db().agent_deletions().update(&job).unwrap();
        host.execute_deletion_job(job).await.unwrap();
        assert!(!data.exists());
        assert_eq!(
            host.agent_identity_record(&child.agent_id)
                .unwrap()
                .unwrap()
                .status,
            AgentRegistryStatus::Deleted
        );
    }
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn tool_cleanup_preserves_user_home_deliverables_while_operator_deletion_discards_them() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let child = retained_cleanup_fixture(&host, "cleanup-user-data-policy");
    let artifact = host.agent_data_dir(&child.agent_id).join("work/report.md");
    fs::create_dir_all(artifact.parent().unwrap()).unwrap();
    fs::write(&artifact, "user result").unwrap();
    assert!(crate::tool::tools::delete_agent::execute(
        &parent,
        &json!({"agent_id":child.agent_id, "incarnation":child.incarnation}),
    )
    .await
    .unwrap_err()
    .to_string()
    .contains("unregistered_home_artifact"));
    assert_eq!(fs::read_to_string(&artifact).unwrap(), "user result");
    let (_, job, _) = host
        .begin_public_agent_deletion(&child.agent_id, false, "operator")
        .await
        .unwrap();
    host.execute_deletion_job(job).await.unwrap();
    assert!(!artifact.exists());
    assert_eq!(
        host.agent_identity_record(&child.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn safe_deletion_removes_nonempty_tmp_without_following_symlinks() {
    let (home_root, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let child = retained_cleanup_fixture(&host, "cleanup-tmp-scratch");
    let home = host.agent_data_dir(&child.agent_id);
    let tmp = home.join("tmp");
    fs::create_dir_all(tmp.join("nested")).unwrap();
    fs::write(tmp.join("scratch.txt"), "stale").unwrap();
    fs::write(tmp.join("nested/output.log"), "stale").unwrap();
    // A symlink inside tmp must be unlinked, never followed into its target.
    let victim = home_root.path().join("victim");
    fs::create_dir_all(&victim).unwrap();
    fs::write(victim.join("sentinel"), "keep").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&victim, tmp.join("escape")).unwrap();
    let job = host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap();
    host.execute_deletion_job(job).await.unwrap();
    assert!(!home.exists());
    assert_eq!(fs::read_to_string(victim.join("sentinel")).unwrap(), "keep");
    assert_eq!(
        host.agent_identity_record(&child.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
/// Await reconciliation convergence for a `default_runtime()` activation
/// instead of racing the production observer publication bound (issue #4035).
async fn default_runtime_settled(host: &RuntimeHost) -> RuntimeHandle {
    let settled = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match host.default_runtime().await {
                Ok(runtime) => break Ok(runtime),
                Err(error) if error.is::<crate::runtime_db::RuntimeDbRetryableError>() => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => break Err(error),
            }
        }
    })
    .await
    .expect("default runtime activation should settle within the test-local window");
    settled.expect("non-retryable default runtime error")
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn parent_cleanup_exits_runtime_and_preserves_parent_result() {
    let (_home, host) = test_host();
    let parent = default_runtime_settled(&host).await;
    let parent_id = agent_summary_settled(&parent)
        .await
        .identity
        .agent_id
        .clone();
    let created = parent
        .agent_invocation_service()
        .invoke(InvokeAgentRequest {
            target: InvokeAgentTarget::NewSubagent {
                template: None,
                name: None,
                workspace_mode: ChildAgentWorkspaceMode::Inherit,
                model_resolution: Some(inherited_model_resolution("openai", "gpt-5.4")),
            },
            message: "produce durable result".into(),
            authority_class: AuthorityClass::OperatorInstruction,
        })
        .await
        .unwrap();
    let task = wait_for_terminal_task(&parent, &created.task_handle.task_id).await;
    let detail = task.detail.as_ref().unwrap();
    let admitted_source = host
        .runtime_db()
        .messages()
        .by_id(
            Some(&created.agent_id),
            detail["source_message_id"]
                .as_str()
                .expect("runtime accepted the original typed admission ACK"),
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        admitted_source.origin,
        MessageOrigin::Task {
            task_id: task.id.clone()
        }
    );
    assert_eq!(admitted_source.task_id.as_deref(), Some(task.id.as_str()));
    assert_eq!(detail["source_turn_id"], json!(admitted_source.turn_id));
    let assert_parent_result = || {
        // This invocation predates the parent's first Turn. It has a
        // durable result, but cannot acquire a fabricated rejoin fence.
        let detail = task.detail.as_ref().unwrap();
        assert!(detail.get("parent_turn_id").is_none());
        assert!(detail.get("command_creation_id").is_none());
        assert_eq!(
            task.rejoin_fence().unwrap_err(),
            "task rejoin contract requires exactly one creation source"
        );
        let current = parent
            .storage()
            .latest_task_record(&task.id)
            .unwrap()
            .unwrap();
        assert_eq!(current.agent_id, parent_id);
        assert_eq!(current.parent_message_id, task.parent_message_id);
        assert_eq!(current.work_item_id, task.work_item_id);
        let detail = current.detail.as_ref().unwrap();
        assert!(detail.get("parent_turn_id").is_none());
        assert!(detail.get("command_creation_id").is_none());
        assert_eq!(
            current.rejoin_fence().unwrap_err(),
            "task rejoin contract requires exactly one creation source"
        );
        assert!(host
            .runtime_db()
            .task_result_settlements()
            .latest_for_message(task.parent_message_id.as_deref().unwrap())
            .unwrap()
            .is_none());
        assert_eq!(
            host.runtime_db()
                .task_result_settlements()
                .next_recheck_at(&parent_id)
                .unwrap(),
            None
        );
    };
    let before = parent.task_output(&task.id, false, 0).await.unwrap();
    let old = host
        .try_get_loaded_runtime(&created.agent_id)
        .await
        .unwrap();
    let delivered_briefs = old.storage().read_recent_briefs(10).unwrap();
    // Use the runtime writers, not just an output_path database reference.
    let artifact = old
        .persist_tool_text_artifact("cleanup-result", "tool output")
        .await
        .unwrap();
    assert!(std::path::Path::new(&artifact).is_file());
    let command = old
        .schedule_command_task(
            "produce retained command output".into(),
            crate::types::CommandTaskSpec {
                cmd: "printf 'retained command output'".into(),
                workdir: None,
                shell: None,
                login: false,
                tty: false,
                yield_time_ms: 100,
                max_output_tokens: None,
                accepts_input: false,
                terminal_reentry: true,
            },
            AuthorityClass::RuntimeInstruction,
        )
        .await
        .unwrap();
    let command = wait_for_terminal_task(&old, &command.id).await;
    assert_eq!(command.status, TaskStatus::Completed);
    assert!(host
        .agent_data_dir(&created.agent_id)
        .join("task-output")
        .join(format!("{}.log", command.id))
        .is_file());
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let settlement = host
                .runtime_db()
                .task_result_settlements()
                .latest_for_message(command.parent_message_id.as_deref().unwrap())
                .unwrap();
            let state = host
                .runtime_db()
                .agent_states()
                .latest(&created.agent_id)
                .unwrap()
                .unwrap();
            if settlement.is_some_and(|record| {
                record.state
                    == crate::runtime_db::task_result_settlement::TaskResultSettlementState::Settled
            }) && matches!(state.status, crate::types::AgentStatus::Asleep)
                && state.current_run_id.is_none()
                && state.pending == 0
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|error| {
        panic!(
            "command result must settle and runtime must sleep before the final producer turn: \
                 {error}; settlement={:?}; state={:?}",
            host.runtime_db()
                .task_result_settlements()
                .latest_for_message(command.parent_message_id.as_deref().unwrap()),
            host.runtime_db()
                .agent_states()
                .latest(&created.agent_id)
                .map(|state| state.map(|state| (
                    state.status,
                    state.current_run_id,
                    state.pending,
                    state.current_execution_binding,
                    state.last_turn_terminal
                ))),
        )
    });
    assert_eq!(
        old.storage().read_recent_briefs(10).unwrap(),
        delivered_briefs,
        "settling a delivered-parent result must not publish another brief"
    );
    assert_eq!(
        host.runtime_db()
            .task_result_settlements()
            .latest_for_message(command.parent_message_id.as_deref().unwrap())
            .unwrap()
            .unwrap()
            .disposition,
        Some(crate::runtime_db::TaskResultSettlementDisposition::InvalidOrStale),
        "a suppressed result must not be recorded as delivered to the model"
    );
    let state = old.agent_state().await.unwrap();
    assert_eq!(state.sleeping_until, None, "command result settled");
    let listed = ready_observer(|| parent.list_subagents(None, None, true)).await;
    let diagnostic = listed
        .subagents
        .iter()
        .find(|row| row.agent_id == created.agent_id)
        .unwrap()
        .cleanup
        .as_ref()
        .unwrap();
    assert_eq!(diagnostic.blocker, None);
    assert_eq!(
        state.last_turn_terminal.unwrap().reason.as_deref(),
        Some("reducer_only/parent_turn_already_delivered")
    );
    assert!(matches!(
        state
            .current_execution_binding
            .unwrap()
            .admission_provenance,
        Some(crate::types::ExecutionAdmissionProvenance::Canonical { .. })
    ));
    assert_ne!(created.agent_id, parent_id);
    let settlement = host
        .runtime_db()
        .task_result_settlements()
        .latest_for_message(command.parent_message_id.as_deref().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(settlement.task_id, command.id);
    assert_eq!(
        settlement.rejoin_generation,
        command.rejoin_fence().unwrap().generation
    );
    assert_eq!(
        settlement.disposition,
        Some(crate::runtime_db::TaskResultSettlementDisposition::InvalidOrStale)
    );
    assert_ne!(created.agent_id, parent_id);
    assert_parent_result();
    assert_eq!(
        host.runtime_db()
            .task_result_settlements()
            .next_recheck_at(&created.agent_id)
            .unwrap(),
        None
    );
    let turn_before_final = host
        .runtime_db()
        .agent_states()
        .latest(&created.agent_id)
        .unwrap()
        .unwrap()
        .turn_index;
    // A lifecycle nudge is not a producer turn. Use normal prompt admission
    // after settlement to finish producing artifacts and become idle.
    old.enqueue(MessageEnvelope::new(
        &created.agent_id,
        MessageKind::OperatorPrompt,
        MessageOrigin::Operator {
            actor_id: None,
            actor_display_name: None,
        },
        AuthorityClass::OperatorInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "finish producing retained artifacts".into(),
        },
    ))
    .await
    .unwrap();
    let identity = host
        .agent_identity_record(&created.agent_id)
        .unwrap()
        .unwrap();
    let mut last_cleanup_rejection = None;
    let job = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let state = host
                    .runtime_db()
                    .agent_states()
                    .latest(&created.agent_id)
                    .unwrap()
                    .unwrap();
                if state.turn_index <= turn_before_final
                    || state.status != crate::types::AgentStatus::Asleep
                    || state.current_run_id.is_some()
                    || state.pending != 0
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    continue;
                }
                assert_eq!(
                    state.sleeping_until, None,
                    "the child's final turn must not inherit its parent's result recheck"
                );
                assert_parent_result();
                match host
                    .begin_parent_agent_deletion(&parent, &identity.agent_id, identity.incarnation)
                    .await
                {
                    Ok(job) => break job,
                    Err(error)
                        if error.to_string().contains("live_execution")
                            || error.to_string().contains("runtime_execution_or_wake")
                            || error.to_string().contains("queued_or_claimed_input")
                            || error.to_string().contains("resource_refresh_exit_pending")
                            || error.to_string().contains("open_execution") =>
                    {
                        last_cleanup_rejection = Some(format!("{error:#}"));
                        tokio::time::sleep(Duration::from_millis(10)).await
                    }
                    Err(error) => panic!("unexpected cleanup rejection: {error:#}"),
                }
            }
        })
        .await
        .unwrap_or_else(|error| {
            let state = host
                .runtime_db()
                .agent_states()
                .latest(&identity.agent_id)
                .unwrap()
                .unwrap();
            panic!(
                "cleanup admission timed out: {error}; last_rejection={last_cleanup_rejection:?}; status={:?}; sleeping_until={:?}; pending={}; turns={}->{}; next_result_recheck={:?}; recent_events={:?}; result_settlements={:?}",
                state.status,
                state.sleeping_until,
                state.pending,
                turn_before_final,
                state.turn_index,
                host.runtime_db()
                    .task_result_settlements()
                    .next_recheck_at(&identity.agent_id),
                old.storage().read_recent_events(12),
                host.runtime_db()
                    .task_result_settlements()
                    .due_deferred(
                        &identity.agent_id,
                        Utc::now() + chrono::Duration::hours(1),
                        10,
                    )
            )
        });
    assert!(
        host.runtime_db()
            .agent_states()
            .latest(&created.agent_id)
            .unwrap()
            .unwrap()
            .turn_index
            > turn_before_final,
        "the final producer prompt must execute a real model turn"
    );
    host.execute_deletion_job(job.clone())
        .await
        .unwrap_or_else(|error| panic!("{error:#}; retained task detail={:?}", task.detail));
    assert!(host
        .try_get_loaded_runtime(&identity.agent_id)
        .await
        .is_none());
    assert!(!host.agent_data_dir(&identity.agent_id).exists());
    assert_eq!(
        host.agent_identity_record(&identity.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );
    let after = parent.task_output(&task.id, false, 0).await.unwrap();
    assert_parent_result();
    assert_eq!(after.task.output_preview, before.task.output_preview);
    assert_eq!(after.task.status, before.task.status);
    let message = MessageEnvelope::new(
        &identity.agent_id,
        MessageKind::InternalFollowup,
        MessageOrigin::System {
            subsystem: "test".into(),
        },
        AuthorityClass::RuntimeInstruction,
        Priority::Normal,
        MessageBody::Text {
            text: "late input".into(),
        },
    );
    assert!(old.enqueue(message).await.is_err());
    let repeated = host
        .begin_parent_agent_deletion(&parent, &identity.agent_id, identity.incarnation)
        .await
        .unwrap();
    assert_eq!(repeated.deletion_id, job.deletion_id);
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn operator_deletion_accepts_private_parent_supervised_child() {
    let (_home, host) = test_host();
    let parent_id = host.config().default_agent_id.clone();
    let child = AgentIdentityRecord::new(
        "delete-private-child",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_id.clone()),
        Some("task-private-child".into()),
    );
    host.append_agent_identity(&child).unwrap();
    host.runtime_db().agent_identities().upsert(&child).unwrap();

    let (deleting, job, created) = host
        .begin_public_agent_deletion(&child.agent_id, false, "operator")
        .await
        .unwrap();
    assert!(created);
    assert_eq!(deleting.status, AgentRegistryStatus::Deleting);
    assert_eq!(job.mode, AgentDeletionMode::Delete);
    assert_eq!(
        host.agent_identity_record(&parent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn operator_deletion_rejects_other_private_identity_shapes() {
    let (_home, host) = test_host();
    let mut private_named = AgentIdentityRecord::new(
        "delete-private-named",
        AgentKind::Named,
        AgentVisibility::Private,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PrivateChild,
        None,
        None,
    );
    private_named.durability = Some(AgentDurability::Ephemeral);
    host.append_agent_identity(&private_named).unwrap();
    host.runtime_db()
        .agent_identities()
        .upsert(&private_named)
        .unwrap();

    assert!(matches!(
        host.begin_public_agent_deletion(&private_named.agent_id, false, "operator")
            .await,
        Err(PublicAgentError::DeleteForbidden { .. })
    ));
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn cleanup_repair_clears_runtime_outbox_without_reopening_deleted_identity() {
    let (_home, host) = test_host();
    let mut child = AgentIdentityRecord::new(
        "repair-private-child",
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(host.config().default_agent_id.clone()),
        Some("task-repair-child".into()),
    );
    child.status = AgentRegistryStatus::Deleted;
    child.deleted_at = Some(child.updated_at);
    host.append_agent_identity(&child).unwrap();
    host.runtime_db().agent_identities().upsert(&child).unwrap();
    assert!(!host.agent_data_dir(&child.agent_id).exists());
    host.runtime_db()
        .runtime_index_outbox()
        .append_changes(&[crate::runtime_db::RuntimeIndexChange {
            agent_id: child.agent_id.clone(),
            source_kind: "brief".into(),
            source_id: "repair-source".into(),
            source_ref: "brief:repair-source".into(),
            operation: crate::runtime_db::RuntimeIndexOperation::Upsert,
            source_updated_at: Some(Utc::now()),
            reason: "test_cleanup_repair".into(),
        }])
        .unwrap();
    let produced = host
        .runtime_db()
        .runtime_index_outbox()
        .produced_watermark_for_agent(&child.agent_id)
        .unwrap();
    assert!(produced > 0);

    let outcome = host.scan_legacy_deletion_residue_batch().await.unwrap();
    assert_eq!(outcome.created, 1);
    let same_identity = host
        .runtime_db()
        .agent_identities()
        .latest(&child.agent_id)
        .unwrap()
        .unwrap();
    let job = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&child.agent_id)
        .unwrap()
        .expect("scanner should create cleanup repair");
    assert_eq!(same_identity.status, AgentRegistryStatus::Deleted);
    assert_eq!(job.mode, AgentDeletionMode::CleanupRepair);
    host.execute_deletion_job(job).await.unwrap();

    let final_identity = host
        .agent_identity_record(&child.agent_id)
        .unwrap()
        .unwrap();
    assert_eq!(final_identity.status, AgentRegistryStatus::Deleted);
    assert_eq!(final_identity.revision, child.revision);
    assert!(!host.agent_data_dir(&child.agent_id).exists());
    assert_eq!(
        host.runtime_db()
            .runtime_index_outbox()
            .pending_count_for_agent(&child.agent_id, 0)
            .unwrap(),
        0
    );
    assert_eq!(
        host.runtime_db()
            .runtime_index_outbox()
            .produced_watermark_for_agent(&child.agent_id)
            .unwrap(),
        0
    );
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn legacy_residue_scanner_replaces_completed_delete_once_for_partial_cleanup() {
    let (_home, host) = test_host();
    let agent = AgentIdentityRecord::new(
        "legacy-completed-delete",
        AgentKind::Named,
        AgentVisibility::Public,
        AgentOwnership::SelfOwned,
        AgentProfilePreset::PublicNamed,
        None,
        None,
    );
    host.append_agent_identity(&agent).unwrap();
    host.runtime_db().agent_identities().upsert(&agent).unwrap();
    fs::create_dir_all(host.agent_data_dir(&agent.agent_id)).unwrap();
    let (_, delete_job, created) = host
        .begin_public_agent_deletion(&agent.agent_id, false, "operator")
        .await
        .unwrap();
    assert!(created);
    // Persist an old Completed job without invoking the new cleanup gate.
    let mut deleted = host
        .agent_identity_record(&agent.agent_id)
        .unwrap()
        .unwrap();
    deleted.status = AgentRegistryStatus::Deleted;
    deleted.deleted_at = Some(Utc::now());
    host.runtime_db()
        .agent_identities()
        .upsert(&deleted)
        .unwrap();
    let mut completed_delete = delete_job;
    completed_delete.status = AgentDeletionStatus::Completed;
    completed_delete.phase = AgentDeletionPhase::Finalize;
    completed_delete.completed_at = Some(Utc::now());
    host.runtime_db()
        .agent_deletions()
        .update(&completed_delete)
        .unwrap();
    assert_eq!(completed_delete.mode, AgentDeletionMode::Delete);
    host.runtime_db()
        .runtime_index_outbox()
        .append_changes(&[crate::runtime_db::RuntimeIndexChange {
            agent_id: agent.agent_id.clone(),
            source_kind: "brief".into(),
            source_id: "legacy-completed-source".into(),
            source_ref: "brief:legacy-completed-source".into(),
            operation: crate::runtime_db::RuntimeIndexOperation::Upsert,
            source_updated_at: Some(Utc::now()),
            reason: "legacy_completed_partial_cleanup".into(),
        }])
        .unwrap();

    let outcome = host.scan_legacy_deletion_residue_batch().await.unwrap();
    assert_eq!(outcome.created, 1);
    let repair = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&agent.agent_id)
        .unwrap()
        .expect("cleanup repair should replace completed delete");
    assert_ne!(repair.deletion_id, completed_delete.deletion_id);
    assert_eq!(repair.mode, AgentDeletionMode::CleanupRepair);
    host.execute_deletion_job(repair.clone()).await.unwrap();
    assert!(!host.agent_data_dir(&agent.agent_id).exists());
    assert_eq!(
        host.runtime_db()
            .runtime_index_outbox()
            .pending_count_for_agent(&agent.agent_id, 0)
            .unwrap(),
        0
    );

    host.scan_legacy_deletion_residue_batch().await.unwrap();
    let repeated = host.scan_legacy_deletion_residue_batch().await.unwrap();
    assert_eq!(repeated.created, 0);
    assert_eq!(
        host.runtime_db()
            .agent_deletions()
            .latest_for_agent(&agent.agent_id)
            .unwrap()
            .unwrap()
            .deletion_id,
        repair.deletion_id
    );
}
