use super::*;
use crate::daemon::RuntimeStartupProgressTracker;
use crate::startup::StartupObservation;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Wait for `released` to flip, parking on `notify` between checks.
async fn park_until_released(released: &AtomicBool, notify: &tokio::sync::Notify) {
    while !released.load(Ordering::SeqCst) {
        notify.notified().await;
    }
}

/// Phase hook that counts concurrently in-flight per-agent bootstrap waits.
///
/// It parks every obligated candidate inside `runtime.bootstrap.tasks` until
/// released, so the test can observe how many agents recovery admits at once
/// under the bounded-concurrency contract.
fn bounded_concurrency_hook(
    inflight: Arc<AtomicUsize>,
    peak: Arc<AtomicUsize>,
    released: Arc<AtomicBool>,
    release: Arc<tokio::sync::Notify>,
) -> Arc<crate::startup::StartupTestHook> {
    Arc::new(move |observation, phase| {
        let inflight = inflight.clone();
        let peak = peak.clone();
        let released = released.clone();
        let release = release.clone();
        Box::pin(async move {
            if phase == "runtime.bootstrap.tasks" && observation.agent_id.is_some() {
                let current = inflight.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(current, Ordering::SeqCst);
                // Latch: a candidate admitted after release must not park.
                park_until_released(&released, &release).await;
                inflight.fetch_sub(1, Ordering::SeqCst);
            }
            Ok(())
        })
    })
}

/// Phase hook that parks one agent's bootstrap wait indefinitely, so the
/// per-agent startup budget expires while the runtime keeps booting.
fn stuck_bootstrap_hook(
    agent_id: &str,
    released: Arc<AtomicBool>,
    release: Arc<tokio::sync::Notify>,
) -> Arc<crate::startup::StartupTestHook> {
    let agent_id = agent_id.to_owned();
    Arc::new(move |observation, phase| {
        let released = released.clone();
        let release = release.clone();
        let agent_id = agent_id.clone();
        Box::pin(async move {
            if phase == "runtime.bootstrap.tasks"
                && observation.agent_id.as_deref() == Some(agent_id.as_str())
            {
                park_until_released(&released, &release).await;
            }
            Ok(())
        })
    })
}

#[tokio::test]
async fn listen_first_recovery_publishes_candidates_and_terminal_counts() {
    let (_home, host) = canonical_test_host();
    for id in ["a-obligated", "b-obligated"] {
        seed_observed_startup_owner(&host, id).await;
    }
    let host = restart_fixture_host(host).await;
    // The serve path installs the tracker before recovery; publish to it here.
    let tracker =
        RuntimeStartupProgressTracker::starting_at(crate::daemon::RuntimeStartupPhase::Reconciling);
    host.install_startup_progress_tracker(tracker.clone());
    let observation = StartupObservation::with_id("startup_listen_first_progress".into());
    host.recover_startup_observed(&observation).await.unwrap();

    let snapshot = tracker.snapshot();
    // Two obligated agents (plus the default agent when it carries
    // obligations) are discovered, and every candidate resolves.
    assert!(
        snapshot.progress.candidates >= 2,
        "recovery must publish candidate count: {snapshot:?}"
    );
    assert_eq!(
        snapshot.progress.pending, 0,
        "every candidate resolves into a terminal counter: {snapshot:?}"
    );
    assert_eq!(
        snapshot.progress.completed, snapshot.progress.candidates,
        "healthy obligated agents complete: {snapshot:?}"
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn listen_first_recovery_quarantines_bootstrap_that_exceeds_per_agent_budget() {
    let (_home, host) = canonical_test_host();
    let stuck = "a-stuck";
    seed_observed_startup_owner(&host, stuck).await;
    let incarnation = host.active_agent_identity(stuck).unwrap().incarnation;
    let host = restart_fixture_host(host).await;
    *host
        .inner
        .startup_recovery_agent_timeout_override
        .lock()
        .unwrap() = Some(std::time::Duration::from_millis(250));
    let tracker =
        RuntimeStartupProgressTracker::starting_at(crate::daemon::RuntimeStartupPhase::Reconciling);
    host.install_startup_progress_tracker(tracker.clone());
    let release = Arc::new(tokio::sync::Notify::new());
    let released = Arc::new(AtomicBool::new(false));
    let observation =
        StartupObservation::with_id("startup_listen_first_timeout".into()).with_test_hook(
            stuck_bootstrap_hook(stuck, released.clone(), release.clone()),
        );
    host.begin_quarantine_report(&observation).await;
    let result = host.recover_startup_observed(&observation).await;
    // A per-agent budget overrun is a local isolation, never a startup abort.
    result.expect("template overrun must quarantine locally instead of aborting startup");
    assert!(host.agent_is_quarantined(stuck, incarnation).await);
    assert_eq!(
        tracker.snapshot().progress.quarantined,
        1,
        "timeout must be counted as quarantined: {:?}",
        tracker.snapshot()
    );
    let report = serde_json::to_value(crate::daemon::read_quarantine_report(
        host.config().as_ref(),
    ))
    .unwrap();
    assert_eq!(
        report["summary"]["current"]["entries"][0]["reason"], "startup_recovery_timeout",
        "{report}"
    );
    // Release the parked runtime so shutdown does not wait on it.
    released.store(true, Ordering::SeqCst);
    release.notify_waiters();
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn listen_first_recovery_bounds_concurrent_bootstrap_waits() {
    let (_home, host) = canonical_test_host();
    for idx in 0..6 {
        seed_observed_startup_owner(&host, &format!("agent-concurrency-{idx}")).await;
    }
    let host = restart_fixture_host(host).await;
    let inflight = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let released = Arc::new(AtomicBool::new(false));
    let release = Arc::new(tokio::sync::Notify::new());
    let observation = StartupObservation::with_id("startup_listen_first_concurrency".into())
        .with_test_hook(bounded_concurrency_hook(
            inflight.clone(),
            peak.clone(),
            released.clone(),
            release.clone(),
        ));

    // Let recovery admit its bounded set, then release the parked waits.
    let host_for_recovery = host.clone();
    let observation_for_recovery = observation.clone();
    let recovery = tokio::spawn(async move {
        host_for_recovery
            .recover_startup_observed(&observation_for_recovery)
            .await
    });
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while peak.load(Ordering::SeqCst) < STARTUP_RECOVERY_CONCURRENCY
        && tokio::time::Instant::now() < deadline
    {
        // Recovery must not over-admit: parked >= concurrency would mean the
        // semaphore bound is broken, and that is a test failure, not a wait.
        assert!(
            inflight.load(Ordering::SeqCst) <= STARTUP_RECOVERY_CONCURRENCY,
            "recovery admitted more than {STARTUP_RECOVERY_CONCURRENCY} concurrent bootstraps"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(
        peak.load(Ordering::SeqCst),
        STARTUP_RECOVERY_CONCURRENCY,
        "recovery must fill but not exceed the bounded parallelism"
    );
    released.store(true, Ordering::SeqCst);
    release.notify_waiters();
    let result = recovery.await.expect("recovery task must not panic");
    result.expect("healthy obligated agents recover");
    assert!(
        peak.load(Ordering::SeqCst) <= STARTUP_RECOVERY_CONCURRENCY,
        "bounded concurrency must hold across the whole recovery"
    );
    host.shutdown().await.unwrap();
}

#[tokio::test]
async fn listen_first_bootstrap_sweep_leaves_dormant_agents_cold() {
    let (_home, host) = canonical_test_host();
    // Dormant historical agents: named agents that hold no startup
    // obligation. They must not be swept into a bootstrap kick.
    for idx in 0..8 {
        let agent_id = format!("dormant-{idx}");
        host.create_named_agent(&agent_id, None).await.unwrap();
        host.unload_runtime(&agent_id).await;
        assert!(
            !host
                .startup_recovery_obligation_agent_ids()
                .unwrap()
                .contains(&agent_id),
            "{agent_id} must hold no startup obligation"
        );
    }
    let config = host.config().as_ref().clone();
    host.shutdown().await.unwrap();
    drop(host);
    // Restart on the same home: the sweep must only kick obligated agents.
    let host = RuntimeHost::new_with_provider(config, Arc::new(StubProvider::new("done"))).unwrap();
    let swept = host.sweep_pending_agent_bootstraps().unwrap();
    for idx in 0..8 {
        let agent_id = format!("dormant-{idx}");
        assert!(
            host.try_get_loaded_runtime(&agent_id).await.is_none(),
            "{agent_id} must stay cold after the sweep (swept={swept})"
        );
    }
    host.shutdown().await.unwrap();
}
