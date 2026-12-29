#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn explicit_safe_cleanup_enforces_caller_and_target_incarnation_without_supervision_gate() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let child = retained_cleanup_fixture(&host, "parent-cleanup-auth");
    // Missing/inactive caller is denied before any target inspection (#5526).
    let denied = host
        .runtime_db()
        .agent_deletions()
        .begin_parent_cleanup(&child.agent_id, "missing-peer", child.incarnation, 1)
        .unwrap_err();
    assert!(denied.to_string().contains("caller_unavailable"));
    // Active independent cleanup agent C with AgentCreation capability can
    // preflight and clean up B without supervising B (#5526).
    host.create_named_agent("independent-cleaner", None)
        .await
        .unwrap();
    let cleaner = host.get_or_create_agent("independent-cleaner").await.unwrap();
    // Stale incarnation on independent cleaner C is rejected with caller error code.
    let stale_cleaner = host
        .runtime_db()
        .agent_deletions()
        .begin_parent_cleanup(
            &child.agent_id,
            "independent-cleaner",
            child.incarnation,
            cleaner.instance_incarnation() + 1,
        )
        .unwrap_err();
    assert!(stale_cleaner
        .to_string()
        .contains("stale_caller_incarnation"));
    let preflight = host
        .preflight_agent_cleanup_for_agent(&cleaner, &child.agent_id, child.incarnation)
        .await
        .unwrap();
    assert_eq!(
        preflight.verdict,
        crate::types::AgentCleanupPreflightVerdict::Eligible
    );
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
        .contains("stale_caller_incarnation"));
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
        .begin_parent_agent_deletion(&cleaner, &child.agent_id, child.incarnation)
        .await
        .unwrap();
    assert_eq!(job.mode, AgentDeletionMode::ParentCleanup);
    // Replay from parent A returns the exact same durable job.
    let repeated = host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap();
    assert_eq!(repeated.deletion_id, job.deletion_id);
    // Missing/inactive caller is still denied even when a job exists.
    assert!(host
        .runtime_db()
        .agent_deletions()
        .begin_parent_cleanup(&child.agent_id, "missing-peer", child.incarnation, 1)
        .is_err());
    host.shutdown().await.unwrap();
}

/// Regression (#5526 acceptance item 3):
/// Concurrent cancellation before `create_child_identity` commits refuses to
/// create an orphan child identity or broken supervision link.
#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn new_spawn_cancellation_race_refuses_orphan_child_identity() {
    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let parent_state = parent.agent_state().await.unwrap();
    let now = parent.now();
    let cancelled_task = TaskRecord {
        id: "task-cancel-before-child-5526".into(),
        agent_id: parent_state.id.clone(),
        kind: TaskKind::ActorInvocation,
        status: TaskStatus::Cancelled,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: None,
        summary: Some("task-cancel-before-child-5526".into()),
        detail: Some(serde_json::json!({
            "created_new_subagent": true,
        })),
        recovery: Some(TaskRecoverySpec::AgentInvocation {
            summary: "task-cancel-before-child-5526".into(),
            prompt: "prompt".into(),
            authority_class: AuthorityClass::OperatorInstruction,
            target_agent_id: None,
            created_new_subagent: true,
            workspace_mode: ChildAgentWorkspaceMode::Inherit,
            lifecycle_disposition: AgentLifecycleDisposition::Retain,
        }),
    };
    parent.runtime_db().tasks().upsert(&cancelled_task).unwrap();
    let err = host
        .create_child_identity(
            &parent_state.id,
            &cancelled_task,
            None,
            None,
            &host.agent_data_dir(&parent_state.id),
        )
        .await
        .expect_err("create_child_identity must refuse an already-cancelled task");
    assert!(
        err.to_string()
            .contains("supervised_invocation_parent_task_not_active_child"),
        "unexpected error: {err:#}"
    );
    let orphan_count: usize = parent
        .runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM agent_identities WHERE delegated_from_task_id = ?1",
            [&cancelled_task.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        orphan_count, 0,
        "cancelled task must not leave an orphan child"
    );

    // Missing parent task row must also fail closed and refuse creating an orphan child.
    let missing_task = TaskRecord {
        id: "task-missing-before-child-5526".into(),
        agent_id: parent_state.id.clone(),
        kind: TaskKind::ActorInvocation,
        status: TaskStatus::Running,
        created_at: now,
        updated_at: now,
        parent_message_id: None,
        work_item_id: None,
        summary: Some("task-missing-before-child-5526".into()),
        detail: Some(serde_json::json!({
            "created_new_subagent": true,
        })),
        recovery: None,
    };
    let missing_err = host
        .create_child_identity(
            &parent_state.id,
            &missing_task,
            None,
            None,
            &host.agent_data_dir(&parent_state.id),
        )
        .await
        .expect_err("create_child_identity must refuse a missing parent task row");
    assert!(
        missing_err
            .to_string()
            .contains("supervised_invocation_missing_parent_task"),
        "unexpected error: {missing_err:#}"
    );
    let missing_orphan_count: usize = parent
        .runtime_db()
        .connection()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM agent_identities WHERE delegated_from_task_id = ?1",
            [&missing_task.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        missing_orphan_count, 0,
        "missing parent task row must not leave an orphan child"
    );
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
    let day7 = now + chrono::Duration::days(7);
    host.runtime_db()
        .scan_subagent_reminder_round(16, now, true)
        .unwrap();
    host.runtime_db()
        .scan_subagent_reminder_round(16, day7, true)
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
        .subagent_reminder_is_current(&message, day7)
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
        .subagent_reminder_is_current(&message, day7)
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
async fn settled_deletion_resources(
    host: &RuntimeHost,
    deletion: &str,
    incarnation: u64,
) -> Vec<holon_client::wire::DeletionResource> {
    tokio::time::timeout(std::time::Duration::from_secs(45), async {
        loop {
            let rows = host.operator_deletion_resources(Some((deletion, incarnation))).unwrap();
            if !rows.is_empty() && rows.iter().all(|r| !matches!(r.status.as_str(), "pending" | "checking")) {
                return rows;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }).await.unwrap()
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn deletion_handoff_rolls_back_and_restart_only_reconciles_old_intents() -> Result<()> {
    use crate::runtime_db::agent_deletion_cleanup::{handoff, purge_private_history, settle_execution};

    let (_home, host) = test_host();
    let config = (*host.config()).clone();
    let child = retained_cleanup_fixture(&host, "recover-worktree");
    let agent = &child.agent_id;
    let dir = tempdir()?;
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo)?;
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git").current_dir(&repo).args(args).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };
    git(&["init", "-q"]);
    git(&["-c", "user.name=Test", "-c", "user.email=test@example.com", "commit", "--allow-empty", "-m", "fixture"]);
    let db = host.runtime_db();
    for name in ["after-git", "before-git", "pending", "replacement", "missing", "sole-occupancy"] {
        let path = dir.path().join(name);
        git(&["worktree", "add", "-b", name, path.to_str().unwrap()]);
        let mut root = register_deletion_worktree_fixture(&host, &child, &repo, &path);
        root.execution_root_id = name.to_owned();
        if name == "sole-occupancy" {
            root.worktree = None;
        }
        db.execution_root_entries().upsert(&root)?;
        if name == "sole-occupancy" {
            let mut state = db.agent_states().latest(agent)?.unwrap();
            state.active_workspace_entry = Some(crate::types::ActiveWorkspaceEntry {
                workspace_id: root.workspace_id.clone(),
                workspace_anchor: repo.clone(),
                execution_root_id: root.execution_root_id.clone(),
                execution_root: root.filesystem_path.clone(),
                projection_kind: WorkspaceProjectionKind::GitWorktreeRoot,
                access_mode: WorkspaceAccessMode::ExclusiveWrite,
                cwd: root.filesystem_path.clone(),
                occupancy_id: Some("only".into()),
                projection_metadata: None,
            });
            db.agent_states().upsert_for_fixture(&state)?;
            db.workspace_occupancies().upsert(&crate::types::WorkspaceOccupancyRecord {
                occupancy_id: "only".into(),
                execution_root_id: root.execution_root_id,
                workspace_id: root.workspace_id,
                holder_agent_id: agent.clone(),
                access_mode: crate::system::WorkspaceAccessMode::ExclusiveWrite,
                acquired_at: Utc::now(),
                released_at: None,
            })?;
        }
    }
    let (_, job, _) = host.begin_public_agent_deletion(agent, false, "operator").await?;
    assert!(handoff::transfer_fixture(db, &job).is_err(), "exit is not settled");
    settle_execution(db, agent, child.incarnation, Utc::now())?;
    for event in ["UPDATE ON execution_root_entries", "INSERT ON deletion_resources",
                  "UPDATE OF handed_off_at ON deletion_handoffs"] {
        db.connection()?.execute_batch(&format!(
            "CREATE TRIGGER stop_handoff BEFORE {event} BEGIN SELECT RAISE(ABORT,'fault'); END;"
        ))?;
        assert!(handoff::transfer_fixture(db, &job).is_err(), "{event}");
        db.connection()?.execute_batch("DROP TRIGGER stop_handoff;")?;
        assert!(db.deletion_resource_counts(&job.deletion_id)?.is_none());
        assert!(db.execution_root_entries().get("pending")?.unwrap()
                .worktree.unwrap().authorized_agent_ids.contains(agent));
        assert!(db.agent_deletions().finalize(&job).is_err());
    }
    handoff::transfer_fixture(db, &job)?;
    handoff::transfer_fixture(db, &job)?;
    assert_eq!(db.deletion_resource_counts(&job.deletion_id)?.unwrap().pending, 6);
    // #5844/#5845: Policy v2 handoff leaves pre-existing `workspace_occupancies`
    // rows untouched; private-history purge below removes the deleted holder's row.
    assert!(db.workspace_occupancies().latest_all()?.iter()
        .any(|o| o.occupancy_id == "only" && o.released_at.is_none()));
    assert!(db.execution_root_entries().get("pending")?.unwrap().worktree.unwrap()
        .authorized_agent_ids.is_empty());
    assert!(host.operator_deletion_resources(None)?.is_empty());
    purge_private_history(db, agent, child.incarnation, Utc::now())?;
    db.agent_deletions().finalize(&job)?;
    // Two durable intents on opposite sides of Git, plus a completed identity
    // whose remaining roots were never dispatched.
    db.connection()?.execute_batch(
        "UPDATE deletion_resources SET status='checking',intent_at=updated_at,attempt_id=execution_root_id
         WHERE execution_root_id IN ('after-git','before-git');"
    )?;
    git(&["worktree", "remove", "../after-git"]);
    git(&["worktree", "remove", "../replacement"]);
    git(&["worktree", "add", "../replacement", "replacement"]);
    std::fs::rename(dir.path().join("missing"), dir.path().join("moved"))?;
    host.shutdown().await?;
    drop(host);
    let restarted = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done")))?;
    restarted.dispatch_deletion_resources(None);
    let rows = settled_deletion_resources(&restarted, &job.deletion_id, child.incarnation).await;
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[0].status, "removed", "{rows:?}");
    assert_eq!(rows[0].attempt_id.as_deref(), Some("after-git"));
    assert_eq!(rows[1].status, "retained");
    assert_eq!(rows[2].reason.as_deref(), Some("path_missing"));
    assert_eq!(rows[3].status, "removed");
    assert_eq!(rows[4].reason.as_deref(), Some("generation_unproven"));
    assert_eq!(rows[5].reason.as_deref(), Some("ownership_unproven"));
    assert!(dir.path().join("sole-occupancy").exists());
    assert!(dir.path().join("replacement").exists());
    assert!(dir.path().join("before-git").exists());
    assert!(!dir.path().join("pending").exists());
    restarted.shutdown().await?;
    Ok(())
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn both_deletion_policies_finish_before_git_and_settle_mixed_roots() {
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
        let dirty = dir.path().join("dirty");
        git(&["-C", repo.to_str().unwrap(), "worktree", "add", "-b", "dirty", dirty.to_str().unwrap()]);
        let mut dirty_root = register_deletion_worktree_fixture(&host, &child, &repo, &dirty);
        dirty_root.execution_root_id.push_str("-dirty");
        host.runtime_db().execution_root_entries().upsert(&dirty_root).unwrap();
        let sentinel = dirty.join("notes");
        std::fs::write(&sentinel, "preserve").unwrap();
        host.runtime_db()
            .execution_root_entries()
            .upsert(&root)
            .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let hook = dir.path().join("monitor");
            std::fs::write(&hook, r#"#!/bin/sh
cd "$(dirname "$0")"
touch waiting
for i in $(seq 1 200); do
    test -f release && break
    sleep .05
done
printf 'token\0/\0'
"#).unwrap();
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
            git(&["-C", repo.to_str().unwrap(), "config", "core.fsmonitor", hook.to_str().unwrap()]);
        }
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
        let id = job.deletion_id.clone();
        host.execute_deletion_job(job).await.unwrap();
        #[cfg(unix)]
        {
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                while !dir.path().join("waiting").exists() {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            }).await.unwrap();
            let job = host.runtime_db().agent_deletions().latest_for_agent(&child.agent_id).unwrap().unwrap();
            assert_eq!(job.status, AgentDeletionStatus::Completed);
            assert!(worktree.exists());
            let counts = host.runtime_db().deletion_resource_counts(&id).unwrap().unwrap();
            assert_eq!((counts.checking, counts.pending), (1, 1));
            // A late startup scan must not settle or steal a live check.
            host.dispatch_deletion_resources(None);
            // Exercise the same deadline machinery against the blocked
            // fixture, without shortening the production worker's budget.
            let probe = worktree.clone();
            let error = tokio::task::spawn_blocking(move || {
                use crate::runtime::worktree_evidence::{run_git, with_git_budget};
                with_git_budget(std::time::Duration::from_millis(150), || {
                    run_git(&probe, &["status", "--porcelain"])
                }).unwrap_err()
            }).await.unwrap();
            assert_eq!(error.downcast_ref::<std::io::Error>().unwrap().kind(), std::io::ErrorKind::TimedOut);
            std::fs::write(dir.path().join("release"), "").unwrap();
        }
        let rows = settled_deletion_resources(&host, &id, child.incarnation).await;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].status, "removed", "{rows:?}");
        assert_eq!(rows[1].reason.as_deref(), Some("dirty"));
        assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "preserve");
        git(&["-C", repo.to_str().unwrap(), "show-ref", "--verify", "refs/heads/cleanup-fixture"]);
        std::fs::remove_file(sentinel).unwrap();
        host.dispatch_deletion_resources(None);
        let retry = holon_client::wire::RetryDeletionResource {
            deletion_id: id.clone(),
            incarnation: child.incarnation,
            execution_root_id: dirty_root.execution_root_id,
            expected_version: rows[1].version,
        };
        assert!(host.retry_deletion_resource(&retry).unwrap());
        assert!(!host.retry_deletion_resource(&retry).unwrap());
        let retried = settled_deletion_resources(&host, &id, child.incarnation).await;
        assert_eq!(retried[0].attempt_id, rows[0].attempt_id);
        assert_eq!(retried[1].status, "removed", "{retried:?}");
        assert!(!dirty.exists());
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
async fn deletion_cannot_recursively_remove_a_linked_checkout_in_disposable_home_scratch() -> Result<()> {
    let (_home, host) = test_host();
    let child = retained_cleanup_fixture(&host, "cleanup-linked-scratch");
    let path = host.agent_data_dir(&child.agent_id).join("tmp/linked");
    fs::create_dir_all(&path)?;
    fs::write(path.join(".git"), "gitdir: unavailable")?;
    fs::write(path.join("artifact"), "keep")?;
    let (_, job, _) = host.begin_public_agent_deletion(&child.agent_id, false, "operator").await?;
    let error = host.execute_deletion_job(job).await.unwrap_err();
    assert!(error.to_string().contains("linked checkout"), "{error:#}");
    assert_eq!(fs::read_to_string(path.join("artifact"))?, "keep");
    assert!(host.operator_deletion_resources(None)?.is_empty());
    host.shutdown().await?;
    Ok(())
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
    #[derive(Default)]
    struct ProducerGate {
        started: Notify,
        release: Notify,
        armed: AtomicBool,
    }

    #[async_trait]
    impl AgentProvider for ProducerGate {
        async fn complete_turn(&self, request: ProviderTurnRequest) -> Result<ProviderTurnResponse> {
            if self.armed.swap(false, Ordering::SeqCst) {
                self.started.notify_one();
                self.release.notified().await;
            }
            StubProvider::new("done").complete_turn(request).await
        }
    }

    let gate = Arc::new(ProducerGate::default());
    let (_home, host) = test_host_with_provider(gate.clone());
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
    let before = parent.task_output(&task.id, false, 0).await.unwrap();
    let old = host
        .try_get_loaded_runtime(&created.agent_id)
        .await
        .unwrap();
    // Keep the invocation result independent of the command. A settled
    // Turn cannot own new tasks, so start a separate producer Turn.
    gate.armed.store(true, Ordering::SeqCst);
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
            text: "produce retained command output".into(),
        },
    ))
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), gate.started.notified())
        .await
        .unwrap();
    let command = old
        .schedule_command_task(
            "produce retained command output".into(),
            crate::types::CommandTaskSpec {
                cmd: "read -r line && printf 'retained command output'".into(),
                workdir: None,
                shell: None,
                login: false,
                tty: false,
                yield_time_ms: 100,
                max_output_tokens: None,
                accepts_input: true,
                terminal_reentry: true,
            },
            AuthorityClass::RuntimeInstruction,
        )
        .await
        .unwrap();
    gate.release.notify_one();
    // Release the command only after its producer delivered a brief.
    wait_for_agent_inputs_settled(&old).await;
    let delivered_briefs = old.storage().read_recent_briefs(10).unwrap();
    assert!(delivered_briefs.iter().any(|brief| {
        command.detail.as_ref().unwrap()["parent_turn_id"] == json!(brief.turn_id)
    }));
    assert!(old.task_input(&command.id, "release\n").await.unwrap().accepted_input);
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
    // Use the runtime writers, not just an output_path database reference.
    let artifact = old
        .persist_tool_text_artifact("cleanup-result", "tool output")
        .await
        .unwrap();
    assert!(std::path::Path::new(&artifact).is_file());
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
    assert!(state.current_turn_id.is_none());
    assert!(state.current_execution_binding.is_none());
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

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parent_state_remains_readable_across_batch_delete_agent_and_background_cleanup() {
    use crate::host::ParentDeletionAdmissionHook;
    use crate::runtime::mutation_owner::MutationOwnerError;
    use crate::runtime_db::RuntimeDbReadScope;
    use crate::types::AgentListObservationStatus;
    use std::time::Instant;

    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let parent_id = parent.instance_agent_id().to_string();
    parent.wait_for_bootstrap().await.unwrap();
    parent.await_initial_resources().await;
    // Freeze unrelated subsequent parent writes so a later turn/refresh cannot mask a broken cut.
    let run_loop = parent.pause_run_loop_for_monitor_test().await;
    let refresh = parent.hold_resource_refresh_for_test().await.unwrap();

    let read_agent_state = |host: &RuntimeHost, agent_id: &str| {
        let host = host.clone();
        let agent_id = agent_id.to_string();
        async move {
            let db = host.runtime_db().clone();
            let reader_before = db.reader_pool_stats_for_tests().checkout_attempts;
            let prep_before = db.preparation_pool_stats_for_tests().checkout_attempts;
            let writer = db.reader_pool_writer_weak_for_tests().upgrade().unwrap();
            let writes_before = writer.write_channel_admissions_for_tests().unwrap();
            let scoped_db = db.with_read_scope(RuntimeDbReadScope::new(
                Instant::now() + Duration::from_secs(30),
            ));
            let handle = tokio::runtime::Handle::current();
            let result = tokio::task::spawn_blocking(move || {
                host.operator_agent_state_projection_scoped(&agent_id, 10, 10, &scoped_db, &handle)
            })
            .await
            .unwrap();
            let reader_delta = db.reader_pool_stats_for_tests().checkout_attempts - reader_before;
            let prep_delta = db.preparation_pool_stats_for_tests().checkout_attempts - prep_before;
            let writes_delta = writer.write_channel_admissions_for_tests().unwrap() - writes_before;
            (result, reader_delta, prep_delta, writes_delta)
        }
    };

    let (initial, r_delta, p_delta, w_delta) = read_agent_state(&host, &parent_id).await;
    let initial = initial.expect("initial loaded parent /state must succeed");
    assert_eq!((r_delta, p_delta, w_delta), (0, 0, 0));
    let initial_obs = initial.observation.expect("loaded parent has observation");
    assert_eq!(initial_obs.status, AgentListObservationStatus::Current);
    let initial_root = crate::runtime::http_test_support::mutation_owner(&parent)
        .capture()
        .unwrap()
        .unwrap();
    let initial_cursor = initial_root
        .scheduler_events
        .expect("initial scheduler_events")
        .event_cursor;
    assert!(initial_root.queue_posture.is_some());
    assert!(initial_root.scheduling.is_some());

    let assert_parent_intact = |stage: &str,
                                check_zero_storage: bool,
                                outcome: (
        std::result::Result<crate::host::AgentStateReadProjection, crate::host::PublicAgentError>,
        u64,
        u64,
        u64,
    )| {
        let (result, rd, pd, wd) = outcome;
        let projection = match result {
            Ok(projection) => projection,
            Err(error) => {
                let owner = crate::runtime::http_test_support::mutation_owner(&parent);
                let root_diag = match owner.capture() {
                    Ok(Some(root)) => format!(
                        "recovery=None queue_posture={} scheduler_events={} scheduling={} work={} tasks={} scheduler_observer={}",
                        root.queue_posture.is_some(),
                        root.scheduler_events.is_some(),
                        root.scheduling.is_some(),
                        root.work.is_some(),
                        root.tasks.is_some(),
                        root.scheduler_observer.is_some(),
                    ),
                    Ok(None) => "root=None".into(),
                    Err(owner_err) => format!("owner_err={owner_err}"),
                };
                panic!("{stage}: parent /state failed: {error} | {root_diag}");
            }
        };
        if check_zero_storage {
            assert_eq!(
                (rd, pd, wd),
                (0, 0, 0),
                "{stage}: loaded parent /state hit storage"
            );
        }
        let obs = projection.observation.expect("loaded observation");
        assert_eq!(obs.status, AgentListObservationStatus::Current, "{stage}");
        assert_eq!(
            obs.identity_revision, initial_obs.identity_revision,
            "{stage}: parent identity_revision drifted"
        );
        assert_eq!(
            obs.publication_generation, initial_obs.publication_generation,
            "{stage}: parent publication_generation drifted"
        );
        let root = crate::runtime::http_test_support::mutation_owner(&parent)
            .capture()
            .unwrap()
            .unwrap();
        assert!(
            Arc::ptr_eq(&initial_root, &root),
            "{stage}: parent snapshot root was replaced unnecessarily"
        );
        assert_eq!(
            root.scheduler_events.unwrap().event_cursor,
            initial_cursor,
            "{stage}: parent scheduler event cursor drifted"
        );
    };

    // 1. Single loaded child deletion with deterministic pauses before SQL ACK and before reconcile.
    let loaded_child_identity = retained_cleanup_fixture(&host, "stage-paused-loaded-child");
    let loaded_child = host
        .get_or_create_agent(&loaded_child_identity.agent_id)
        .await
        .unwrap();
    loaded_child.wait_for_bootstrap().await.unwrap();
    loaded_child.await_initial_resources().await;
    let child_loop = loaded_child.pause_run_loop_for_monitor_test().await;
    let (child_before, ..) = read_agent_state(&host, &loaded_child_identity.agent_id).await;
    assert!(child_before.is_ok(), "loaded child initial state readable");

    let hook = ParentDeletionAdmissionHook::pause_before_sql_and_after_ack();
    host.install_parent_deletion_admission_hook_for_test(hook.clone());
    let delete_parent = parent.clone();
    let delete_child_id = loaded_child_identity.agent_id.clone();
    let delete_incarnation = loaded_child_identity.incarnation;
    let delete_task = tokio::spawn(async move {
        crate::tool::tools::delete_agent::execute(
            &delete_parent,
            &json!({
                "agent_id": delete_child_id,
                "incarnation": delete_incarnation,
            }),
        )
        .await
    });

    // Stage A: inside admission, after begin_all_identity_change on child, before SQL commit.
    tokio::time::timeout(Duration::from_secs(5), hook.wait_before_sql())
        .await
        .expect("admission should reach before_sql barrier");
    assert_parent_intact(
        "in_admission_before_sql",
        true,
        read_agent_state(&host, &parent_id).await,
    );
    let child_owner = crate::runtime::http_test_support::mutation_owner(&loaded_child);
    assert!(
        matches!(
            child_owner.capture_state_observation(),
            Err(MutationOwnerError::NeedsReconcile(_))
        ),
        "child undergoing real identity change must reject state reads during commit"
    );
    hook.release_before_sql();

    // Stage B: after SQL ACK on child, before reconcile_external_mutations.
    tokio::time::timeout(Duration::from_secs(5), hook.wait_after_ack())
        .await
        .expect("admission should reach after_ack barrier");
    assert_parent_intact(
        "post_ack_before_reconcile",
        true,
        read_agent_state(&host, &parent_id).await,
    );
    assert!(
        matches!(
            child_owner.capture_state_observation(),
            Err(MutationOwnerError::NeedsReconcile(_))
        ),
        "child must stay fenced until its Deleting identity reconciles"
    );
    hook.release_after_ack();

    // Stage C: after DeleteAgent returns (post-reconcile, before background job runs).
    let first_tool = delete_task.await.unwrap().unwrap();
    assert!(!first_tool.is_error(), "{first_tool:?}");
    assert_parent_intact(
        "post_reconcile_single_child",
        true,
        read_agent_state(&host, &parent_id).await,
    );
    assert!(
        read_agent_state(&host, &loaded_child_identity.agent_id)
            .await
            .0
            .is_err(),
        "deleting child must not return active state after reconcile"
    );
    drop(child_loop);

    let first_job = host
        .runtime_db()
        .agent_deletions()
        .latest_for_agent(&loaded_child_identity.agent_id)
        .unwrap()
        .expect("first deletion job created");

    // 2. Batch admit 5 additional supervised idle children via the real DeleteAgent tool path.
    let children: Vec<_> = (0..5)
        .map(|index| retained_cleanup_fixture(&host, &format!("batch-del-child-{index}")))
        .collect();
    let mut jobs = vec![first_job];
    for (idx, child) in children.iter().enumerate() {
        let tool_result = crate::tool::tools::delete_agent::execute(
            &parent,
            &json!({
                "agent_id": child.agent_id,
                "incarnation": child.incarnation,
            }),
        )
        .await
        .unwrap();
        assert!(!tool_result.is_error(), "{tool_result:?}");
        let job = host
            .runtime_db()
            .agent_deletions()
            .latest_for_agent(&child.agent_id)
            .unwrap()
            .expect("deletion job created");
        jobs.push(job);
        assert_parent_intact(
            &format!("after_batch_admit_{idx}"),
            true,
            read_agent_state(&host, &parent_id).await,
        );
    }

    // 3. Drive all background deletion jobs with concurrent reads during execution and in task gaps.
    for (idx, job) in jobs.into_iter().enumerate() {
        let job_host = host.clone();
        let job_task = tokio::spawn(async move { job_host.execute_deletion_job(job).await });
        assert_parent_intact(
            &format!("during_bg_job_{idx}"),
            false,
            read_agent_state(&host, &parent_id).await,
        );
        job_task.await.unwrap().unwrap();
        assert_parent_intact(
            &format!("after_bg_job_gap_{idx}"),
            true,
            read_agent_state(&host, &parent_id).await,
        );
    }

    // 4. Final read after all deletions finished, still with subsequent parent writes frozen.
    assert_parent_intact(
        "after_all_bg_jobs_complete",
        true,
        read_agent_state(&host, &parent_id).await,
    );

    drop((refresh, run_loop));
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn parent_state_remains_readable_when_legacy_residue_scanner_admits_terminal_child() {
    use crate::runtime_db::RuntimeDbReadScope;
    use crate::types::AgentListObservationStatus;
    use std::time::Instant;

    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let parent_id = parent.instance_agent_id().to_string();
    parent.wait_for_bootstrap().await.unwrap();
    parent.await_initial_resources().await;
    let run_loop = parent.pause_run_loop_for_monitor_test().await;
    let refresh = parent.hold_resource_refresh_for_test().await.unwrap();

    let child_id = "legacy-terminal-child-for-parent-state";
    let task_id = format!("task-{child_id}");
    let mut child = AgentIdentityRecord::new(
        child_id,
        AgentKind::Child,
        AgentVisibility::Private,
        AgentOwnership::ParentSupervised,
        AgentProfilePreset::PrivateChild,
        Some(parent_id.clone()),
        Some(task_id.clone()),
    );
    child.durability = Some(AgentDurability::Ephemeral);
    let relations = supervised_creation_records(&child, &parent_id, &task_id, None);
    host.runtime_db()
        .agent_identities()
        .create_with_relations(&child, &relations)
        .unwrap();
    host.cache_agent_identity(&child).unwrap();
    let terminal_task = TaskRecord {
        id: task_id.clone(),
        agent_id: parent_id.clone(),
        kind: TaskKind::SubagentTask,
        status: TaskStatus::Completed,
        created_at: Utc::now(),
        updated_at: Utc::now(),
        parent_message_id: None,
        work_item_id: None,
        summary: Some("terminal ephemeral subagent".into()),
        detail: Some(json!({ "child_agent_id": child_id })),
        recovery: None,
    };
    host.runtime_db().tasks().upsert(&terminal_task).unwrap();

    let before_root = crate::runtime::http_test_support::mutation_owner(&parent)
        .capture()
        .unwrap()
        .unwrap();
    let outcome = host.scan_legacy_deletion_residue_batch().await.unwrap();
    assert_eq!(outcome.created, 1);

    let db = host.runtime_db().clone();
    let reader_before = db.reader_pool_stats_for_tests().checkout_attempts;
    let prep_before = db.preparation_pool_stats_for_tests().checkout_attempts;
    let writer = db.reader_pool_writer_weak_for_tests().upgrade().unwrap();
    let writes_before = writer.write_channel_admissions_for_tests().unwrap();
    let scoped_db = db.with_read_scope(RuntimeDbReadScope::new(
        Instant::now() + Duration::from_secs(30),
    ));
    let read_host = host.clone();
    let read_parent_id = parent_id.clone();
    let handle = tokio::runtime::Handle::current();
    let projection = tokio::task::spawn_blocking(move || {
        read_host.operator_agent_state_projection_scoped(&read_parent_id, 10, 10, &scoped_db, &handle)
    })
    .await
    .unwrap()
    .expect("parent /state must stay readable after legacy residue scanner admits child deletion");
    assert_eq!(
        db.reader_pool_stats_for_tests().checkout_attempts,
        reader_before
    );
    assert_eq!(
        db.preparation_pool_stats_for_tests().checkout_attempts,
        prep_before
    );
    assert_eq!(
        writer.write_channel_admissions_for_tests().unwrap(),
        writes_before
    );
    assert_eq!(
        projection.observation.unwrap().status,
        AgentListObservationStatus::Current
    );
    let after_root = crate::runtime::http_test_support::mutation_owner(&parent)
        .capture()
        .unwrap()
        .unwrap();
    assert!(Arc::ptr_eq(&before_root, &after_root));
    assert!(after_root.queue_posture.is_some());
    assert!(after_root.scheduler_events.is_some());
    assert!(after_root.scheduling.is_some());

    drop((refresh, run_loop));
    host.shutdown().await.unwrap();
}

#[cfg(holon_lib_test_shard = "d")]
#[tokio::test]
async fn parent_cleanup_safety_and_identity_change_recovery_boundaries() {
    use crate::host::ParentDeletionAdmissionHook;
    use crate::runtime::mutation_owner::MutationOwnerError;
    use crate::runtime_db::RuntimeDbReadScope;
    use crate::types::AgentListObservationStatus;
    use std::time::Instant;

    let (_home, host) = test_host();
    let parent = host.default_runtime().await.unwrap();
    let parent_id = parent.instance_agent_id().to_string();
    parent.wait_for_bootstrap().await.unwrap();
    parent.await_initial_resources().await;
    let run_loop = parent.pause_run_loop_for_monitor_test().await;
    let refresh = parent.hold_resource_refresh_for_test().await.unwrap();

    let read_parent_zero_storage = |host: &RuntimeHost, parent_id: &str| {
        let host = host.clone();
        let parent_id = parent_id.to_string();
        async move {
            let db = host.runtime_db().clone();
            let reader_before = db.reader_pool_stats_for_tests().checkout_attempts;
            let prep_before = db.preparation_pool_stats_for_tests().checkout_attempts;
            let writer = db.reader_pool_writer_weak_for_tests().upgrade().unwrap();
            let writes_before = writer.write_channel_admissions_for_tests().unwrap();
            let scoped_db = db.with_read_scope(RuntimeDbReadScope::new(
                Instant::now() + Duration::from_secs(30),
            ));
            let handle = tokio::runtime::Handle::current();
            let result = tokio::task::spawn_blocking(move || {
                host.operator_agent_state_projection_scoped(&parent_id, 10, 10, &scoped_db, &handle)
            })
            .await
            .unwrap();
            assert_eq!(
                db.reader_pool_stats_for_tests().checkout_attempts,
                reader_before
            );
            assert_eq!(
                db.preparation_pool_stats_for_tests().checkout_attempts,
                prep_before
            );
            assert_eq!(
                writer.write_channel_admissions_for_tests().unwrap(),
                writes_before
            );
            result
        }
    };

    // 1. Rejection: stale incarnation and unregistered home artifact preserve safety & parent 200.
    let child = retained_cleanup_fixture(&host, "safety-boundary-child");
    let stale_err = host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation + 1)
        .await
        .unwrap_err();
    assert!(stale_err.to_string().contains("stale_incarnation"));
    assert_eq!(
        read_parent_zero_storage(&host, &parent_id)
            .await
            .unwrap()
            .observation
            .unwrap()
            .status,
        AgentListObservationStatus::Current
    );

    let child_home = host.agent_data_dir(&child.agent_id);
    std::fs::create_dir_all(&child_home).unwrap();
    let artifact = child_home.join("user-deliverable.txt");
    std::fs::write(&artifact, "keep me").unwrap();
    let dirty_err = host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap_err();
    assert!(
        dirty_err.is::<crate::deletion::UnregisteredHomeArtifact>(),
        "{dirty_err:#}"
    );
    assert_eq!(
        host.agent_identity_record(&child.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Active
    );
    assert!(read_parent_zero_storage(&host, &parent_id).await.is_ok());
    std::fs::remove_file(&artifact).unwrap();

    // 2. Duplicate DeleteAgent request preserves idempotency and parent readability.
    let job1 = host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap();
    let job2 = host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap();
    assert_eq!(job1.deletion_id, job2.deletion_id);
    assert!(read_parent_zero_storage(&host, &parent_id).await.is_ok());
    host.execute_deletion_job(job1).await.unwrap();
    assert_eq!(
        host.agent_identity_record(&child.agent_id)
            .unwrap()
            .unwrap()
            .status,
        AgentRegistryStatus::Deleted
    );

    // 2b. Child identity replacement (reincarnation): a stale incarnation request
    //     cannot delete or leak state from the successor incarnation.
    let successor = host
        .create_public_named_agent(&child.agent_id, None, None, None)
        .await
        .unwrap();
    assert_eq!(successor.identity.incarnation, child.incarnation + 1);
    let stale_after_replace = host
        .begin_parent_agent_deletion(&parent, &child.agent_id, child.incarnation)
        .await
        .unwrap_err();
    let denial = stale_after_replace
        .downcast_ref::<crate::tool::ToolError>()
        .expect("structured denial for the completed cleanup requester");
    assert_eq!(denial.kind, "agent_cleanup_stale_incarnation");
    assert_eq!(
        denial.details,
        Some(serde_json::json!({
            "category": "stale_incarnation",
            "unmet_conditions": ["stale_target_incarnation"],
            "expected_incarnation": child.incarnation,
        }))
    );
    let live_successor = host.agent_identity_record(&child.agent_id).unwrap().unwrap();
    assert_eq!(live_successor.incarnation, successor.identity.incarnation);
    assert_eq!(live_successor.status, AgentRegistryStatus::Active);
    assert_eq!(
        read_parent_zero_storage(&host, &parent_id)
            .await
            .unwrap()
            .observation
            .unwrap()
            .status,
        AgentListObservationStatus::Current
    );

    // 3. Unknown commit (Indeterminate) on child admission fences child while keeping parent readable.
    let unknown_child = retained_cleanup_fixture(&host, "indeterminate-child");
    let unknown_loaded = host
        .get_or_create_agent(&unknown_child.agent_id)
        .await
        .unwrap();
    unknown_loaded.wait_for_bootstrap().await.unwrap();
    unknown_loaded.await_initial_resources().await;
    host.install_parent_deletion_admission_hook_for_test(
        ParentDeletionAdmissionHook::fail_indeterminate(),
    );
    let err = host
        .begin_parent_agent_deletion(&parent, &unknown_child.agent_id, unknown_child.incarnation)
        .await
        .unwrap_err();
    assert_eq!(
        crate::runtime_db::persistence_certainty(&err),
        Some(crate::runtime_db::PersistenceCertainty::Indeterminate)
    );
    let child_owner = crate::runtime::http_test_support::mutation_owner(&unknown_loaded);
    assert!(
        matches!(
            child_owner.capture_state_observation(),
            Err(MutationOwnerError::NeedsReconcile(_))
        ),
        "unknown child deletion commit must remain fenced"
    );
    assert_eq!(
        read_parent_zero_storage(&host, &parent_id)
            .await
            .unwrap()
            .observation
            .unwrap()
            .status,
        AgentListObservationStatus::Current
    );

    // 4. Genuine identity change on parent (rename_agent):
    //    - Rollback restores immediate 200 without another write.
    let parent_owner = crate::runtime::http_test_support::mutation_owner(&parent);
    let before_identity = host.agent_identity_record(&parent_id).unwrap().unwrap();
    {
        let mut reservation = parent_owner.reserve().await.unwrap();
        reservation
            .begin_identity_rename(
                crate::ids::audit_event_id(),
                Arc::new(before_identity.clone()),
            )
            .unwrap();
        assert!(
            matches!(
                parent_owner.capture_state_observation(),
                Err(MutationOwnerError::NeedsReconcile(_))
            ),
            "genuine parent identity change must refuse reads during commit"
        );
        reservation.definitely_not_committed().unwrap();
    }
    let after_rollback = read_parent_zero_storage(&host, &parent_id).await.unwrap();
    let rollback_obs = after_rollback.observation.unwrap();
    assert_eq!(rollback_obs.status, AgentListObservationStatus::Current);
    assert_eq!(rollback_obs.identity_revision, before_identity.revision);

    //    - Unknown rename outcome (not committed on disk): fenced until reconcile, then first read 200.
    {
        let mut reservation = parent_owner.reserve().await.unwrap();
        reservation
            .begin_identity_rename(
                crate::ids::audit_event_id(),
                Arc::new(before_identity.clone()),
            )
            .unwrap();
    }
    assert!(matches!(
        parent_owner.capture_state_observation(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
    let reservations = host
        .reserve_mutation_scopes(&[(parent_id.clone(), parent.instance_incarnation())])
        .await
        .unwrap();
    drop(reservations);
    let after_unknown_rollback = read_parent_zero_storage(&host, &parent_id).await.unwrap();
    let unknown_rollback_obs = after_unknown_rollback.observation.unwrap();
    assert_eq!(
        unknown_rollback_obs.status,
        AgentListObservationStatus::Current
    );
    assert_eq!(
        unknown_rollback_obs.identity_revision,
        before_identity.revision
    );

    //    - Unknown rename outcome (committed on disk): fenced until reconcile, then first read 200 with new name.
    let rename_op = crate::ids::audit_event_id();
    {
        let mut reservation = parent_owner.reserve().await.unwrap();
        reservation
            .begin_identity_rename(rename_op.clone(), Arc::new(before_identity.clone()))
            .unwrap();
        host.runtime_db()
            .agent_identities()
            .rename(
                &before_identity,
                "Recovered Parent",
                "operator",
                None,
                &rename_op,
            )
            .unwrap();
    }
    assert!(matches!(
        parent_owner.capture_state_observation(),
        Err(MutationOwnerError::NeedsReconcile(_))
    ));
    let reservations = host
        .reserve_mutation_scopes(&[(parent_id.clone(), parent.instance_incarnation())])
        .await
        .unwrap();
    drop(reservations);
    let after_unknown_commit = read_parent_zero_storage(&host, &parent_id).await.unwrap();
    let unknown_commit_obs = after_unknown_commit.observation.unwrap();
    assert_eq!(
        unknown_commit_obs.status,
        AgentListObservationStatus::Current
    );
    assert_eq!(
        after_unknown_commit.agent.identity.name.as_deref(),
        Some("Recovered Parent")
    );
    assert!(unknown_commit_obs.identity_revision > before_identity.revision);

    //    - Normal rename_agent succeeds and leaves first read immediately 200 without another write.
    host.rename_agent(&parent_id, "Final Parent", "operator", None)
        .await
        .unwrap();
    let after_rename = read_parent_zero_storage(&host, &parent_id).await.unwrap();
    assert_eq!(
        after_rename.observation.unwrap().status,
        AgentListObservationStatus::Current
    );
    assert_eq!(
        after_rename.agent.identity.name.as_deref(),
        Some("Final Parent")
    );

    drop((refresh, run_loop));
    // Shutdown surfaces the intentionally unresolved Indeterminate child fence
    // rather than silently dropping it.
    let shutdown_err = host.shutdown().await.unwrap_err();
    assert!(
        format!("{shutdown_err:#}").contains("runtime commit outcome is unknown"),
        "{shutdown_err:#}"
    );
}
