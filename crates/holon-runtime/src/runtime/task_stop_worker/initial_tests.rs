use super::*;
use crate::provider::StubProvider;
use crate::runtime::{command_task::CommandTaskHandle, control_cancellation::SharedControlSignal};
use tokio::sync::{mpsc, oneshot};

#[tokio::test]
async fn terminal_wait_uses_original_stop_result_before_and_after_publication() -> Result<()> {
    for (published, bound_work) in [(false, false), (true, false), (false, true)] {
        let home = tempfile::tempdir()?;
        let runtime = RuntimeHandle::new(
            "default",
            home.path().into(),
            None::<crate::types::WorkspaceEntry>,
            String::new(),
            Arc::new(StubProvider::new("unused")),
            "default".into(),
            crate::context::ContextConfig::default(),
        )?;
        let work = if bound_work {
            Some(
                runtime
                    .create_work_item(
                        "wait for original Stop result".into(),
                        None,
                        None,
                        Vec::new(),
                    )
                    .await?,
            )
        } else {
            None
        };
        let at = runtime.now();
        let task = TaskRecord {
            id: "task:wait-original-stop-result".into(),
            agent_id: "default".into(),
            kind: TaskKind::ActorInvocation,
            status: TaskStatus::Running,
            created_at: at,
            updated_at: at,
            parent_message_id: None,
            work_item_id: work.as_ref().map(|w| w.id.clone()),
            summary: None,
            detail: Some(if bound_work {
                serde_json::json!({
                    "rejoin_obligation_id":"task:wait-original-stop-result",
                    "rejoin_generation":1,"parent_turn_id":"original-stop-parent-turn",
                })
            } else {
                serde_json::json!({})
            }),
            recovery: None,
        };
        runtime
            .persist_task_transition(&task, "wait_stop_seed")
            .await?;
        let lease = runtime.inner.control_cancellations.task(&task);
        lease.attach(tokio::spawn(std::future::pending::<()>()));
        runtime.inner.task_handles.lock().await.insert(
            task.id.clone(),
            ManagedTaskHandle::Async(control_cancellation::SharedControlTaskHandle(lease.clone())),
        );
        let accepted = runtime
            .prepare_task_stop_commit(&task.id, "wait-original-stop".into())
            .await?;
        let frozen = accepted.original.intent.result.as_ref().unwrap();
        if published {
            runtime
                .commit_original_task_stop_result(&accepted.original)
                .await?;
        }
        let outcome = runtime
            .register_wait_for_outcome(
                "default",
                work.as_ref().map(|w| w.id.clone()),
                WaitForWakeKind::TaskResult,
                Some(task.id.clone()),
                "wait for actual original Stop feedback".into(),
                None,
            )
            .await?;
        if published {
            assert!(
                matches!(outcome, WaitForRegistrationOutcome::TaskResultUnavailable {
                    result_message_id, reason, ..
                } if result_message_id == frozen.message.id && reason == "legacy_untracked_result")
            );
        } else {
            assert!(matches!(
                outcome,
                WaitForRegistrationOutcome::Registered { .. }
            ));
            runtime
                .commit_original_task_stop_result(&accepted.original)
                .await?;
        }
        assert!(
            !lease.is_finished(),
            "a Result wait must not join the physical monitor"
        );
        let current = runtime.runtime_db().tasks().latest(&task.id)?.unwrap();
        assert_eq!(current.status, TaskStatus::Cancelled);
        assert!(
            current.parent_message_id.is_none(),
            "Stop's original Task ACK stays immutable"
        );
        let count: u64 = runtime.runtime_db().connection()?.query_row(
            "SELECT COUNT(*) FROM messages WHERE message_id=?1",
            [&frozen.message.id],
            |r| r.get(0),
        )?;
        assert_eq!(count, 1);
        if bound_work {
            let results: u64 = runtime.runtime_db().connection()?.query_row(
                "SELECT COUNT(*) FROM task_result_settlements WHERE task_id=?1 AND message_id=?2",
                rusqlite::params![task.id, frozen.message.id],
                |r| r.get(0),
            )?;
            assert_eq!(
                results, 1,
                "bound Stop feedback retains the exact result obligation"
            );
        }
        lease.cancel();
        lease.join().await?;
    }
    Ok(())
}

#[tokio::test]
async fn command_stop_keeps_owner_ahead_of_a_queued_monitor_update() -> Result<()> {
    for status in [TaskStatus::Queued, TaskStatus::Running] {
        let home = tempfile::tempdir()?;
        let runtime = RuntimeHandle::new(
            "default",
            home.path().into(),
            None::<crate::types::WorkspaceEntry>,
            String::new(),
            Arc::new(StubProvider::new("unused")),
            "default".into(),
            crate::context::ContextConfig::default(),
        )?;
        let at = runtime.now();
        let task = TaskRecord {
            id: "task:stop-owner-order".into(),
            agent_id: "default".into(),
            kind: TaskKind::CommandTask,
            status,
            created_at: at,
            updated_at: at,
            parent_message_id: None,
            work_item_id: None,
            summary: None,
            detail: Some(serde_json::json!({"cancel_requested":false})),
            recovery: None,
        };
        runtime
            .persist_task_transition(&task, "stop_owner_seed")
            .await?;
        let (cancel, _) = oneshot::channel();
        let (force, _) = oneshot::channel();
        let cancel = SharedControlSignal::new(cancel);
        let force = SharedControlSignal::new(force);
        let lease =
            runtime
                .inner
                .control_cancellations
                .command(&task, cancel.clone(), force.clone());
        let (input_tx, _) = mpsc::channel(1);
        let mut handles = runtime.inner.task_handles.lock().await;
        handles.insert(
            task.id.clone(),
            ManagedTaskHandle::Command(CommandTaskHandle {
                cancel_tx: Some(cancel),
                force_stop_tx: Some(force),
                input_tx,
                control_lease: Some(lease),
            }),
        );
        let order = std::cell::RefCell::new(Vec::new());
        let stopping = async {
            let accepted = runtime
                .prepare_task_stop_commit(&task.id, "stop-owner-order".into())
                .await?;
            order.borrow_mut().push("stop-committed");
            Ok::<_, anyhow::Error>(accepted)
        };
        let monitor = async {
            let _owner = runtime.begin_mutation().await?;
            order.borrow_mut().push("monitor-acquired");
            Ok::<_, anyhow::Error>(())
        };
        tokio::pin!(stopping, monitor);
        // Stop holds the owner while waiting for the handle. Register the
        // monitor behind it without a sleep or a production-only test hook.
        assert!(futures_util::poll!(&mut stopping).is_pending());
        assert!(futures_util::poll!(&mut monitor).is_pending());
        drop(handles);
        let (stopped, monitored) = tokio::join!(stopping, monitor);
        assert_eq!(stopped?.original.ack_task.status, TaskStatus::Cancelling);
        monitored?;
        assert_eq!(*order.borrow(), ["stop-committed", "monitor-acquired"]);
    }
    Ok(())
}

#[tokio::test]
async fn original_initial_worker_claim_prevents_a_sweep_from_completing_before_ack_reply(
) -> Result<()> {
    let home = tempfile::tempdir()?;
    let runtime = RuntimeHandle::new(
        "default",
        home.path().into(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        crate::context::ContextConfig::default(),
    )?;
    let at = runtime.now();
    let task = TaskRecord {
        id: "task:initial-sweep-window".into(),
        agent_id: "default".into(),
        kind: TaskKind::ActorInvocation,
        status: TaskStatus::Running,
        created_at: at,
        updated_at: at,
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: Some(serde_json::json!({})),
        recovery: None,
    };
    runtime
        .persist_task_transition(&task, "initial_sweep_window_seed")
        .await?;
    let lease = runtime.inner.control_cancellations.task(&task);
    lease.attach(tokio::spawn(std::future::pending::<()>()));
    runtime.inner.task_handles.lock().await.insert(
        task.id.clone(),
        ManagedTaskHandle::Async(control_cancellation::SharedControlTaskHandle(lease)),
    );
    // Pause the actual initial producer after SQL/publication and before
    // its public reply. An owned sweep must coalesce with its held claim.
    let accepted = runtime
        .prepare_task_stop_commit(&task.id, "initial-sweep-window".into())
        .await?;
    runtime.continue_retained_task_stop_plans_owned().await?;
    let (physical,result,messages):(String,String,u64)=runtime.runtime_db().connection()?.query_row(
            "SELECT physical_state,result_state,(SELECT COUNT(*) FROM messages WHERE kind='task_result') FROM task_stop_effects WHERE task_id=?1",
            [&task.id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    assert_eq!(
        (physical, result, messages),
        ("pending".into(), "pending".into(), 0)
    );
    assert_eq!(accepted.original.ack_task.status, TaskStatus::Cancelled);
    let published = accepted
        .published
        .context("initial ACK must retain its actual publication capability")?;
    runtime
        .continue_published_task_stop_owned(accepted.original.clone(), published, accepted.worker)
        .await?;
    let (physical,result,messages):(String,String,u64)=runtime.runtime_db().connection()?.query_row(
            "SELECT physical_state,result_state,(SELECT COUNT(*) FROM messages WHERE kind='task_result') FROM task_stop_effects WHERE task_id=?1",
            [&task.id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
    assert_eq!(
        (physical, result, messages),
        ("monitor_joined".into(), "completed".into(), 1)
    );
    Ok(())
}

#[tokio::test]
async fn owned_initial_no_handle_stop_returns_confirmed_ack_without_a_pending_signal_capability(
) -> Result<()> {
    let home = tempfile::tempdir()?;
    let runtime = RuntimeHandle::new(
        "default",
        home.path().into(),
        None::<crate::types::WorkspaceEntry>,
        String::new(),
        Arc::new(StubProvider::new("unused")),
        "default".into(),
        crate::context::ContextConfig::default(),
    )?;
    let at = runtime.now();
    let task = TaskRecord {
        id: "task:owned-no-handle".into(),
        agent_id: "default".into(),
        kind: TaskKind::CommandTask,
        status: TaskStatus::Running,
        created_at: at,
        updated_at: at,
        parent_message_id: None,
        work_item_id: None,
        summary: None,
        detail: Some(serde_json::json!({"cancel_requested":false})),
        recovery: None,
    };
    runtime
        .persist_task_transition(&task, "owned_no_handle_seed")
        .await?;
    let response = runtime.start_original_task_stop_owned(&task.id)?.await??;
    assert_eq!(response.task.status, TaskStatus::Cancelled);
    drop(response);
    runtime.join_owned_mutations().await?;
    let (physical, result): (String, String) = runtime.runtime_db().connection()?.query_row(
        "SELECT physical_state,result_state FROM task_stop_effects WHERE task_id=?1",
        [&task.id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    assert_eq!(
        (physical, result),
        ("missing_proof".into(), "not_required".into())
    );
    Ok(())
}

#[tokio::test]
async fn owned_stop_registration_outlives_abandoned_caller_and_closed_gate_prevents_sql(
) -> Result<()> {
    for closed in [false, true] {
        let home = tempfile::tempdir()?;
        let runtime = RuntimeHandle::new(
            "default",
            home.path().into(),
            None::<crate::types::WorkspaceEntry>,
            String::new(),
            Arc::new(StubProvider::new("unused")),
            "default".into(),
            crate::context::ContextConfig::default(),
        )?;
        let at = runtime.now();
        let task = TaskRecord {
            id: "task:owned-stop-abandoned".into(),
            agent_id: "default".into(),
            kind: TaskKind::ActorInvocation,
            status: TaskStatus::Running,
            created_at: at,
            updated_at: at,
            parent_message_id: None,
            work_item_id: None,
            summary: None,
            detail: Some(serde_json::json!({})),
            recovery: None,
        };
        runtime
            .persist_task_transition(&task, "owned_stop_abandoned_seed")
            .await?;
        let lease = runtime.inner.control_cancellations.task(&task);
        lease.attach(tokio::spawn(std::future::pending::<()>()));
        runtime.inner.task_handles.lock().await.insert(
            task.id.clone(),
            ManagedTaskHandle::Async(control_cancellation::SharedControlTaskHandle(lease.clone())),
        );
        if closed {
            runtime.close_mutation_admission();
        }
        let result = runtime.start_original_task_stop_owned(&task.id);
        if closed {
            assert!(result.is_err());
        } else {
            drop(result?);
            runtime.join_owned_mutations().await?;
        }
        let (stops,messages):(u64,u64)=runtime.runtime_db().connection()?.query_row(
                "SELECT (SELECT COUNT(*) FROM task_stop_effects),(SELECT COUNT(*) FROM messages WHERE kind='task_result')",
                [],|r|Ok((r.get(0)?,r.get(1)?)))?;
        assert_eq!((stops, messages), if closed { (0, 0) } else { (1, 1) });
        if !closed {
            lease.join().await?;
        } else {
            lease.cancel();
            lease.join().await?;
        }
    }
    Ok(())
}

#[tokio::test]
async fn original_result_runtime_actor_survives_rollback_and_lost_publication_without_join_or_duplicate_input(
) -> Result<()> {
    for fault in [
        Some(TransitionFaultPoint::BeforeCommit),
        Some(TransitionFaultPoint::BeforeCacheUpdate),
        None,
    ] {
        let home = tempfile::tempdir()?;
        let runtime = RuntimeHandle::new(
            "default",
            home.path().into(),
            None::<crate::types::WorkspaceEntry>,
            String::new(),
            Arc::new(StubProvider::new("unused")),
            "default".into(),
            crate::context::ContextConfig::default(),
        )?;
        let at = runtime.now();
        let task = TaskRecord {
            id: "task:original-result-actor".into(),
            agent_id: "default".into(),
            kind: TaskKind::ActorInvocation,
            status: TaskStatus::Running,
            created_at: at,
            updated_at: at,
            parent_message_id: None,
            work_item_id: None,
            summary: None,
            detail: Some(serde_json::json!({})),
            recovery: None,
        };
        runtime
            .persist_task_transition(&task, "original_result_actor_seed")
            .await?;
        let lease = runtime.inner.control_cancellations.task(&task);
        lease.attach(tokio::spawn(std::future::pending::<()>()));
        runtime.inner.task_handles.lock().await.insert(
            task.id.clone(),
            ManagedTaskHandle::Async(control_cancellation::SharedControlTaskHandle(lease.clone())),
        );
        let accepted = runtime
            .prepare_task_stop_commit(&task.id, "original-result-stop".into())
            .await?;
        let frozen = accepted
            .original
            .intent
            .result
            .as_ref()
            .context("noncommand feedback missing")?;
        if let Some(fault) = fault {
            runtime.inject_next_transition_fault(fault);
        }
        let first = runtime
            .commit_original_task_stop_result(&accepted.original)
            .await;
        assert!(
            !lease.is_finished(),
            "Result delivery must not join or abort the original monitor"
        );
        let count = || -> Result<u64> {
            Ok(runtime.runtime_db().connection()?.query_row(
                "SELECT COUNT(*) FROM messages WHERE message_id=?1",
                [&frozen.message.id],
                |r| r.get(0),
            )?)
        };
        if fault == Some(TransitionFaultPoint::BeforeCommit) {
            assert!(first.is_err());
            assert_eq!(count()?, 0);
        } else if fault == Some(TransitionFaultPoint::BeforeCacheUpdate) {
            assert!(first.is_err());
            assert_eq!(count()?, 1);
            runtime.reconcile_posture_observation().await?;
        } else {
            first?;
            assert_eq!(count()?, 1);
        }
        runtime
            .commit_original_task_stop_result(&accepted.original)
            .await?;
        runtime
            .commit_original_task_stop_result(&accepted.original)
            .await?;
        assert_eq!(count()?, 1);
        let progress: (String, String) = runtime.runtime_db().connection()?.query_row(
            "SELECT physical_state,result_state FROM task_stop_effects WHERE effect_seq=?1",
            [accepted.original.effect_seq],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(progress, ("pending".into(), "completed".into()));
        lease.cancel();
        lease.join().await?;
    }
    Ok(())
}

#[tokio::test]
async fn initial_stop_actor_does_not_signal_before_ack_or_publication_and_keeps_known_plan(
) -> Result<()> {
    for fault in [
        Some(TransitionFaultPoint::BeforeCommit),
        Some(TransitionFaultPoint::BeforeCacheUpdate),
        None,
    ] {
        let home = tempfile::tempdir()?;
        let runtime = RuntimeHandle::new(
            "default",
            home.path().into(),
            None::<crate::types::WorkspaceEntry>,
            String::new(),
            Arc::new(StubProvider::new("unused")),
            "default".into(),
            crate::context::ContextConfig::default(),
        )?;
        let at = runtime.now();
        let task = TaskRecord {
            id: "task:owned-stop-original".into(),
            agent_id: "default".into(),
            kind: TaskKind::CommandTask,
            status: TaskStatus::Running,
            created_at: at,
            updated_at: at,
            parent_message_id: None,
            work_item_id: None,
            summary: None,
            detail: Some(serde_json::json!({"cancel_requested":false})),
            recovery: None,
        };
        runtime
            .persist_task_transition(&task, "owned_stop_seed")
            .await?;
        let (cancel, mut cancel_rx) = oneshot::channel();
        let (force, mut force_rx) = oneshot::channel();
        let cancel = SharedControlSignal::new(cancel);
        let force = SharedControlSignal::new(force);
        let lease =
            runtime
                .inner
                .control_cancellations
                .command(&task, cancel.clone(), force.clone());
        let (input_tx, _) = mpsc::channel(1);
        runtime.inner.task_handles.lock().await.insert(
            task.id.clone(),
            ManagedTaskHandle::Command(CommandTaskHandle {
                cancel_tx: Some(cancel),
                force_stop_tx: Some(force),
                input_tx,
                control_lease: Some(lease),
            }),
        );
        if let Some(fault) = fault {
            runtime.inject_next_transition_fault(fault);
        }
        let result = runtime
            .prepare_task_stop_commit(&task.id, "owned-stop-original".into())
            .await;
        assert!(matches!(
            cancel_rx.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        assert!(matches!(
            force_rx.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        if fault == Some(TransitionFaultPoint::BeforeCommit) {
            assert!(result.is_err());
            assert_eq!(
                runtime
                    .runtime_db()
                    .tasks()
                    .latest(&task.id)?
                    .unwrap()
                    .status,
                TaskStatus::Running
            );
            let count: u64 = runtime.runtime_db().connection()?.query_row(
                "SELECT COUNT(*) FROM task_stop_effects WHERE command_nonce='owned-stop-original'",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(count, 0);
            assert!(runtime.inner.mutation_owner.capture().is_ok());
            continue;
        }
        if fault == Some(TransitionFaultPoint::BeforeCacheUpdate) {
            assert!(result.is_err());
            assert!(runtime.inner.mutation_owner.capture().is_err());
            runtime.reconcile_posture_observation().await?;
        } else {
            let accepted = result?;
            assert_eq!(accepted.original.ack_task.status, TaskStatus::Cancelling);
            assert!(!accepted.local.finished.load(Ordering::Acquire));
        }
        let root = runtime
            .inner
            .mutation_owner
            .capture()?
            .context("initial Stop not published")?;
        let captured = root.tasks.as_ref().unwrap().capture_pending_stops()?;
        let record = captured
            .pending_stops()?
            .find(|r| r.prepared.command_nonce() == "owned-stop-original")
            .context("original Stop responsibility not published")?;
        let permitted = runtime
            .inner
            .task_stop_effects
            .confirm_published(&runtime.inner.mutation_owner, record)?;
        permitted.signal_original();
        assert!(cancel_rx.try_recv().is_ok());
        permitted.signal_original();
        assert!(matches!(
            force_rx.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
    }
    Ok(())
}
