use super::*;
#[tokio::test]
async fn cancelling_a_drainer_retains_original_monitor_until_next_join() {
    let registry = Arc::new(ControlCancellationRegistry::default());
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let lease = registry.retain_join(ControlJoinLease::new(
        "task-one".into(),
        serde_json::Value::Null,
        CancellationSignal::Async(StdMutex::new(None)),
    ));
    let task_entered = entered.clone();
    let task_release = release.clone();
    lease.attach(tokio::spawn(async move {
        task_entered.notify_one();
        task_release.notified().await;
    }));
    entered.notified().await;
    let draining = tokio::spawn({
        let registry = registry.clone();
        async move { registry.drain().await }
    });
    tokio::task::yield_now().await;
    draining.abort();
    let _ = draining.await;
    assert!(!lease.is_finished());
    assert!(registry
        .joins
        .lock()
        .unwrap()
        .contains_key(lease.lease_id()));
    release.notify_one();
    registry.drain().await.unwrap();
    assert!(lease.is_finished());
}
#[tokio::test]
async fn old_task_lease_does_not_cancel_same_id_successor() {
    let registry = ControlCancellationRegistry::default();
    let old = registry.retain_join(ControlJoinLease::new(
        "same-task".into(),
        serde_json::Value::Null,
        CancellationSignal::Async(StdMutex::new(None)),
    ));
    old.attach(tokio::spawn(std::future::pending()));
    let new = registry.retain_join(ControlJoinLease::new(
        "same-task".into(),
        serde_json::Value::Null,
        CancellationSignal::Async(StdMutex::new(None)),
    ));
    new.attach(tokio::spawn(std::future::pending()));
    assert_ne!(old.lease_id(), new.lease_id());
    old.cancel();
    old.join().await.unwrap();
    assert!(old.is_finished());
    assert!(!new.is_finished());
    new.cancel();
    registry.drain().await.unwrap();
}
#[tokio::test]
async fn command_cancel_sends_original_signals_and_retains_monitor_join() {
    let registry = ControlCancellationRegistry::default();
    let (cancel, cancelled) = oneshot::channel();
    let (force, forced) = oneshot::channel();
    let lease = registry.retain_join(ControlJoinLease::new(
        "command-one".into(),
        serde_json::Value::Null,
        CancellationSignal::Command {
            cancel: SharedControlSignal::new(cancel),
            force: SharedControlSignal::new(force),
        },
    ));
    lease.attach(tokio::spawn(async move {
        cancelled.await.unwrap();
        forced.await.unwrap();
    }));
    lease.cancel();
    lease.cancel();
    registry.drain().await.unwrap();
    assert!(lease.is_finished());
}
#[tokio::test]
async fn cancelled_run_is_not_joined_until_actual_processing_future_drops() {
    let registry = ControlCancellationRegistry::default();
    let token = CancellationToken::new();
    let run = registry
        .run(
            "run-one".into(),
            token.clone(),
            Arc::new(StdMutex::new(String::new())),
            Some("attempt-one".into()),
            "message-one".into(),
        )
        .unwrap();
    let completion = registry.run_completion("run-one").unwrap();
    run.cancel();
    assert!(token.is_cancelled());
    assert!(!run.is_complete());
    drop(completion);
    run.join().await;
    assert!(run.is_complete());
}
#[tokio::test]
async fn registering_more_work_reaps_finished_monitors_without_pinning_payloads() {
    let registry = ControlCancellationRegistry::default();
    let old = registry.retain_join(ControlJoinLease::new(
        "finished-task".into(),
        serde_json::Value::Null,
        CancellationSignal::Async(StdMutex::new(None)),
    ));
    let weak = Arc::downgrade(&old);
    old.attach(tokio::spawn(async {}));
    while !old.is_finished() {
        tokio::task::yield_now().await;
    }
    drop(old);
    let next = registry.retain_join(ControlJoinLease::new(
        "next-task".into(),
        serde_json::Value::Null,
        CancellationSignal::Async(StdMutex::new(None)),
    ));
    next.attach(tokio::spawn(std::future::pending()));
    assert!(weak.upgrade().is_none());
    next.cancel();
    registry.drain().await.unwrap();
}

#[tokio::test]
async fn background_monitor_failure_is_retained_for_the_drainer() {
    let registry = ControlCancellationRegistry::default();
    let failed = registry.retain_join(ControlJoinLease::new(
        "failed-task".into(),
        serde_json::Value::Null,
        CancellationSignal::Async(StdMutex::new(None)),
    ));
    failed.attach(tokio::spawn(async { panic!("original monitor failed") }));
    while !failed.is_finished() {
        tokio::task::yield_now().await;
    }
    let next = registry.retain_join(ControlJoinLease::new(
        "next-task".into(),
        serde_json::Value::Null,
        CancellationSignal::Async(StdMutex::new(None)),
    ));
    next.attach(tokio::spawn(async {}));
    assert!(registry
        .joins
        .lock()
        .unwrap()
        .contains_key(failed.lease_id()));
    for _ in 0..2 {
        assert!(registry
            .drain()
            .await
            .unwrap_err()
            .to_string()
            .contains("original monitor failed"));
        assert!(registry
            .joins
            .lock()
            .unwrap()
            .contains_key(failed.lease_id()));
    }
}
#[tokio::test]
async fn failed_generic_completion_remains_visible_on_every_drain() {
    let registry = ControlCancellationRegistry::default();
    registry.track_completion(tokio::spawn(async { Err(anyhow!("cleanup not joined")) }));
    for _ in 0..2 {
        assert!(registry
            .drain()
            .await
            .unwrap_err()
            .to_string()
            .contains("cleanup not joined"));
    }
}
#[tokio::test]
async fn only_the_same_original_plan_success_resolves_its_failed_worker() {
    let registry = ControlCancellationRegistry::default();
    let original = Arc::new(AtomicBool::new(false));
    let unrelated = Arc::new(AtomicBool::new(true));
    registry.track_control_completion(
        tokio::spawn(async { Err(anyhow!("original cleanup failed")) }),
        original.clone(),
    );
    assert!(registry.drain().await.is_err());
    registry.track_control_completion(tokio::spawn(async { Ok(()) }), unrelated);
    assert!(registry.drain().await.is_err());
    // The exact retained plan sets this only after all original obligations
    // have completed or have an explicit durable handoff disposition.
    original.store(true, Ordering::Release);
    registry.drain().await.unwrap();
}
#[tokio::test]
async fn retiring_before_attach_cancels_the_late_original_monitor() {
    let registry = ControlCancellationRegistry::default();
    registry.cancel_local_producers();
    let lease = registry.retain_join(ControlJoinLease::new(
        "late".into(),
        serde_json::Value::Null,
        CancellationSignal::Async(StdMutex::new(None)),
    ));
    lease.attach(tokio::spawn(std::future::pending()));
    tokio::time::timeout(std::time::Duration::from_secs(1), registry.drain_retiring())
        .await
        .unwrap()
        .unwrap();
    assert!(lease.is_finished());
}
#[tokio::test]
async fn physical_retirement_preserves_the_existing_run_abort_reason() {
    let registry = ControlCancellationRegistry::default();
    let token = CancellationToken::new();
    let reason = Arc::new(StdMutex::new("runtime_unloaded".into()));
    let lease = registry
        .run(
            "run".into(),
            token.clone(),
            reason.clone(),
            None,
            "source".into(),
        )
        .unwrap();
    registry.cancel_local_producers();
    assert!(token.is_cancelled());
    assert_eq!(*reason.lock().unwrap(), "runtime_unloaded");
    lease.finish();
    registry.drain_retiring().await.unwrap();
}
