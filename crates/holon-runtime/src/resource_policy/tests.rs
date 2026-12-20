use super::*;
use crate::test_env::lock_env;

#[test]
fn default_worker_threads_is_bounded() {
    let threads = default_worker_threads();
    assert!(threads >= 1);
    assert!(threads <= DEFAULT_TOKIO_WORKER_THREADS_CAP);
}

#[test]
fn worker_threads_env_override_is_parsed() {
    let _guard = lock_env();
    std::env::set_var(TOKIO_WORKER_THREADS_ENV, "3");
    let (threads, source) = resolve_worker_threads();
    std::env::remove_var(TOKIO_WORKER_THREADS_ENV);
    assert_eq!(threads, 3);
    assert_eq!(source, WorkerThreadsSource::EnvOverride);
}

#[test]
fn invalid_worker_threads_env_falls_back_to_default() {
    let _guard = lock_env();
    std::env::set_var(TOKIO_WORKER_THREADS_ENV, "not-a-number");
    let (threads, source) = resolve_worker_threads();
    std::env::remove_var(TOKIO_WORKER_THREADS_ENV);
    assert_eq!(threads, default_worker_threads());
    assert_eq!(source, WorkerThreadsSource::InvalidEnvIgnored);
}

#[test]
fn zero_worker_threads_env_is_rejected() {
    let _guard = lock_env();
    std::env::set_var(TOKIO_WORKER_THREADS_ENV, "0");
    let (threads, source) = resolve_worker_threads();
    std::env::remove_var(TOKIO_WORKER_THREADS_ENV);
    assert_eq!(threads, default_worker_threads());
    assert_eq!(source, WorkerThreadsSource::InvalidEnvIgnored);
}

#[test]
fn startup_summary_mentions_allocator_and_worker_policy() {
    let report = ResourcePolicyReport {
        allocator: "jemalloc",
        tokio_worker_threads: DEFAULT_TOKIO_WORKER_THREADS_CAP,
        worker_threads_source: WorkerThreadsSource::DefaultCap,
        glibc_arena_cap: Some(GlibcArenaCapReport {
            max: GLIBC_ARENA_MAX,
            applied: true,
        }),
    };
    let summary = report.startup_summary();
    assert!(summary.contains("allocator jemalloc"));
    assert!(summary.contains(&format!(
        "tokio workers {DEFAULT_TOKIO_WORKER_THREADS_CAP} (default cap"
    )));
    assert!(summary.contains("glibc arena cap"));
}

#[test]
fn apply_startup_policy_records_report_for_binary_allocator() {
    let _guard = lock_env();
    std::env::remove_var(TOKIO_WORKER_THREADS_ENV);
    let report = apply_startup_policy("allocator-under-test");
    assert_eq!(report.tokio_worker_threads, default_worker_threads());
    assert_eq!(
        startup_report().map(|recorded| recorded.allocator),
        Some("allocator-under-test")
    );
}
