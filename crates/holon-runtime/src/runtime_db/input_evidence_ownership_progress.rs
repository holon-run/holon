//! A v130 phase observer. The worker snapshots diagnostic counters without
//! accessing SQLite; the migration caller still owns the transaction.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;

// Leave headroom for scheduling and log delivery before the 30s limit.
const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(25);
const TARGET: &str = "holon::runtime_db::v130";

#[derive(Clone, Copy)]
pub(super) enum Phase {
    Tombstone,
    Scope,
    RecoveryOutcome,
}

#[cfg(all(test, holon_lib_test_shard = "b"))]
#[path = "input_evidence_ownership_progress_tests.rs"]
mod tests;

#[cfg(all(test, holon_lib_test_shard = "b"))]
pub(super) use tests::{capture_phase_finishes, run_tracing_test_in_child};

impl Phase {
    fn name(self) -> &'static str {
        match self {
            Self::Tombstone => "tombstone_backfill",
            Self::Scope => "scope_backfill",
            Self::RecoveryOutcome => "recovery_outcome_backfill",
        }
    }

    pub(super) fn run(self, backfill: impl FnOnce(&Progress) -> Result<()>) -> Result<()> {
        if !tracing::enabled!(target: TARGET, tracing::Level::INFO) {
            return backfill(&Progress::default());
        }
        let started = Instant::now();
        self.run_with_clock(
            || started.elapsed(),
            |stop, delay| matches!(stop.recv_timeout(delay), Err(RecvTimeoutError::Timeout)),
            backfill,
        )
    }

    fn run_with_clock(
        self,
        elapsed: impl Fn() -> Duration + Sync,
        wait: impl Fn(&Receiver<()>, Duration) -> bool + Send,
        backfill: impl FnOnce(&Progress) -> Result<()>,
    ) -> Result<()> {
        let progress = Progress::default();
        progress.log(
            self,
            "started",
            Duration::ZERO,
            "v130 backfill phase started",
        );
        let dispatch = tracing::dispatcher::get_default(Clone::clone);
        let result = thread::scope(|scope| {
            let (stop, stopped) = mpsc::channel();
            let progress = &progress;
            let elapsed = &elapsed;
            let worker = thread::Builder::new()
                .name("v130-heartbeat".to_owned())
                .spawn_scoped(scope, move || {
                    tracing::dispatcher::with_default(&dispatch, || {
                        let mut next = HEARTBEAT_INTERVAL;
                        while wait(&stopped, next.saturating_sub(elapsed())) {
                            let now = elapsed();
                            if now >= next {
                                progress.log(self, "heartbeat", now, "v130 backfill heartbeat");
                                // Don't emit a burst of synthetic catch-up heartbeats.
                                next = now + HEARTBEAT_INTERVAL;
                            }
                        }
                    });
                });
            let worker = worker
                .map_err(|error| {
                    tracing::warn!(target: TARGET, migration_version = 130, phase = self.name(),
                        %error, "could not start v130 backfill heartbeat");
                })
                .ok();
            let result = backfill(progress);
            // Disconnect even on unwind and don't publish phase end ahead of an
            // in-flight heartbeat. Observer failures do not fail the migration.
            drop(stop);
            if let Some(worker) = worker {
                if worker.join().is_err() {
                    tracing::warn!(target: TARGET, migration_version = 130, phase = self.name(),
                        "v130 backfill heartbeat worker panicked");
                }
            }
            result
        });
        if result.is_ok() {
            progress.log(self, "finished", elapsed(), "v130 backfill phase finished");
        } else {
            progress.log(self, "failed", elapsed(), "v130 backfill phase failed");
        }
        result
    }
}

#[derive(Default)]
pub(super) struct Progress {
    processed_scopes: AtomicUsize,
    processed_rows: AtomicUsize,
    validated_rows: AtomicUsize,
}

impl Progress {
    pub(super) fn scope_processed(&self) {
        self.processed_scopes.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn row_processed(&self) {
        self.processed_rows.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn row_validated(&self) {
        self.validated_rows.fetch_add(1, Ordering::Relaxed);
    }

    fn log(&self, phase: Phase, event: &'static str, elapsed: Duration, message: &'static str) {
        tracing::info!(
            target: TARGET,
            migration_version = 130,
            phase = phase.name(),
            event,
            processed_scopes = self.processed_scopes.load(Ordering::Relaxed),
            processed_rows = self.processed_rows.load(Ordering::Relaxed),
            validated_rows = self.validated_rows.load(Ordering::Relaxed),
            elapsed_ms = elapsed.as_millis() as u64,
            committed = false,
            "{message}"
        );
    }
}
