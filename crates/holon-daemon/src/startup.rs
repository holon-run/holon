//! Startup timing only: these observations never gate or schedule recovery.
use std::{
    future::Future,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::Instant,
};

#[cfg(any(test, feature = "test-support"))]
use std::pin::Pin;

use anyhow::Result;

#[cfg(any(test, feature = "test-support"))]
pub type StartupTestHook = dyn Fn(StartupObservation, &'static str) -> Pin<Box<dyn Future<Output = Result<()>> + Send>>
    + Send
    + Sync;

#[cfg(any(test, feature = "test-support"))]
pub type StartupPhaseListener = dyn Fn(&'static str, &'static str) + Send + Sync;

#[cfg(any(test, feature = "test-support"))]
#[derive(Clone, Default)]
pub struct ManualStartupClock {
    now_us: Arc<AtomicU64>,
}

#[cfg(any(test, feature = "test-support"))]
impl ManualStartupClock {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn now_us(&self) -> u64 {
        self.now_us.load(Ordering::SeqCst)
    }

    pub fn advance_us(&self, delta_us: u64) {
        self.now_us.fetch_add(delta_us, Ordering::SeqCst);
    }

    pub fn advance_ms(&self, delta_ms: u64) {
        self.advance_us(delta_ms.saturating_mul(1_000));
    }
}

#[derive(Clone, Copy)]
pub struct StartupInstant {
    real: Instant,
    #[cfg(any(test, feature = "test-support"))]
    virtual_us: Option<u64>,
}

#[derive(Clone)]
pub struct StartupObservation {
    pub startup_id: String,
    started_at: chrono::DateTime<chrono::Utc>,
    pub agent_id: Option<String>,
    pub generation: Option<u64>,
    #[cfg(any(test, feature = "test-support"))]
    test_hook: Option<Arc<StartupTestHook>>,
    #[cfg(any(test, feature = "test-support"))]
    clock: Option<ManualStartupClock>,
    #[cfg(any(test, feature = "test-support"))]
    phase_listener: Option<Arc<StartupPhaseListener>>,
}

impl std::fmt::Debug for StartupObservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StartupObservation")
            .field("startup_id", &self.startup_id)
            .field("agent_id", &self.agent_id)
            .field("generation", &self.generation)
            .finish()
    }
}

impl Default for StartupObservation {
    fn default() -> Self {
        Self::new()
    }
}

impl StartupObservation {
    pub fn new() -> Self {
        Self::with_id(holon_domain::ids::runtime_id("startup"))
    }

    pub fn with_id(startup_id: String) -> Self {
        Self {
            startup_id,
            started_at: chrono::Utc::now(),
            agent_id: None,
            generation: None,
            #[cfg(any(test, feature = "test-support"))]
            test_hook: None,
            #[cfg(any(test, feature = "test-support"))]
            clock: None,
            #[cfg(any(test, feature = "test-support"))]
            phase_listener: None,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_test_hook(mut self, hook: Arc<StartupTestHook>) -> Self {
        self.test_hook = Some(hook);
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_clock(mut self, clock: ManualStartupClock) -> Self {
        self.clock = Some(clock);
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_phase_listener(mut self, listener: Arc<StartupPhaseListener>) -> Self {
        self.phase_listener = Some(listener);
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn notify_test_event(&self, phase: &'static str, state: &'static str) {
        if let Some(listener) = &self.phase_listener {
            listener(phase, state);
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn test_hook(&self) -> Option<&StartupTestHook> {
        self.test_hook.as_deref()
    }

    pub fn now(&self) -> StartupInstant {
        StartupInstant {
            real: Instant::now(),
            #[cfg(any(test, feature = "test-support"))]
            virtual_us: self.clock.as_ref().map(ManualStartupClock::now_us),
        }
    }

    pub fn elapsed_us(&self, since: StartupInstant) -> u64 {
        #[cfg(any(test, feature = "test-support"))]
        if let (Some(clock), Some(start_us)) = (&self.clock, since.virtual_us) {
            return clock.now_us().saturating_sub(start_us);
        }
        since.real.elapsed().as_micros() as u64
    }

    pub fn elapsed_ms(&self, since: StartupInstant) -> u64 {
        self.elapsed_us(since) / 1000
    }

    pub fn started_at(&self) -> chrono::DateTime<chrono::Utc> {
        self.started_at
    }

    pub fn for_agent(&self, agent_id: &str, generation: Option<u64>) -> Self {
        Self {
            startup_id: self.startup_id.clone(),
            started_at: self.started_at,
            agent_id: Some(agent_id.to_string()),
            generation,
            #[cfg(any(test, feature = "test-support"))]
            test_hook: self.test_hook.clone(),
            #[cfg(any(test, feature = "test-support"))]
            clock: self.clock.clone(),
            #[cfg(any(test, feature = "test-support"))]
            phase_listener: self.phase_listener.clone(),
        }
    }

    pub fn phase(&self, phase: &'static str) -> StartupPhase {
        let observation = StartupPhase {
            observation: self.clone(),
            phase,
            started: self.now(),
            finished: false,
            counters: None,
            children: None,
            parent: None,
        };
        observation.emit_with_elapsed("started", "pending", 0);
        observation
    }

    /// A parent phase that aggregates named child phases and reports the
    /// residual (unattributed) time when it finishes.
    pub fn scope(&self, phase: &'static str) -> StartupPhase {
        let observation = StartupPhase {
            observation: self.clone(),
            phase,
            started: self.now(),
            finished: false,
            counters: Some(StartupPhaseCounters::default()),
            children: Some(Arc::new(PhaseAggregate::default())),
            parent: None,
        };
        observation.emit_with_elapsed("started", "pending", 0);
        observation
    }

    pub fn observe_sync<T>(&self, phase: &'static str, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let observation = self.phase(phase);
        let result = f();
        observation.finish(&result);
        result
    }

    pub async fn observe<T>(
        &self,
        phase: &'static str,
        future: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let observation = self.phase(phase);
        #[cfg(any(test, feature = "test-support"))]
        if let Some(hook) = self.test_hook() {
            if let Err(error) = hook(self.clone(), phase).await {
                let result = Err(error);
                observation.finish(&result);
                return result;
            }
        }
        let result = future.await;
        observation.finish(&result);
        result
    }
}

/// Bounded, observation-only counters for a startup phase. They never gate or
/// schedule recovery; they only make a phase's cost attributable.
#[derive(Default)]
pub struct StartupPhaseCounters {
    rows_scanned: AtomicU64,
    rows_decoded: AtomicU64,
    bytes_decoded: AtomicU64,
    transactions: AtomicU64,
    write_tx_count: AtomicU64,
    max_write_tx_ms: AtomicU64,
    candidates: AtomicU64,
    batches: AtomicU64,
    skipped: AtomicU64,
    settled: AtomicU64,
    failed: AtomicU64,
    checkpoints: AtomicU64,
    queue_entries_changed: AtomicU64,
    timed_items: AtomicU64,
    max_item_ms: AtomicU64,
}

impl StartupPhaseCounters {
    pub fn snapshot(&self) -> StartupPhaseCounterSnapshot {
        StartupPhaseCounterSnapshot {
            rows_scanned: self.rows_scanned.load(Ordering::Relaxed),
            rows_decoded: self.rows_decoded.load(Ordering::Relaxed),
            bytes_decoded: self.bytes_decoded.load(Ordering::Relaxed),
            transactions: self.transactions.load(Ordering::Relaxed),
            write_tx_count: self.write_tx_count.load(Ordering::Relaxed),
            max_write_tx_ms: self.max_write_tx_ms.load(Ordering::Relaxed),
            candidates: self.candidates.load(Ordering::Relaxed),
            batches: self.batches.load(Ordering::Relaxed),
            skipped: self.skipped.load(Ordering::Relaxed),
            settled: self.settled.load(Ordering::Relaxed),
            failed: self.failed.load(Ordering::Relaxed),
            checkpoints: self.checkpoints.load(Ordering::Relaxed),
            queue_entries_changed: self.queue_entries_changed.load(Ordering::Relaxed),
            max_item_ms: (self.timed_items.load(Ordering::Relaxed) > 0)
                .then(|| self.max_item_ms.load(Ordering::Relaxed)),
        }
    }

    pub fn add_rows_scanned(&self, rows: u64) {
        self.rows_scanned.fetch_add(rows, Ordering::Relaxed);
    }

    pub fn add_rows_decoded(&self, rows: u64) {
        self.rows_decoded.fetch_add(rows, Ordering::Relaxed);
    }

    pub fn add_bytes_decoded(&self, bytes: u64) {
        self.bytes_decoded.fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn add_transactions(&self, count: u64) {
        self.transactions.fetch_add(count, Ordering::Relaxed);
    }

    pub fn add_candidates(&self, count: u64) {
        self.candidates.fetch_add(count, Ordering::Relaxed);
    }

    pub fn add_batches(&self, count: u64) {
        self.batches.fetch_add(count, Ordering::Relaxed);
    }

    pub fn add_skipped(&self, count: u64) {
        self.skipped.fetch_add(count, Ordering::Relaxed);
    }

    pub fn add_settled(&self, count: u64) {
        self.settled.fetch_add(count, Ordering::Relaxed);
    }

    pub fn add_failed(&self, count: u64) {
        self.failed.fetch_add(count, Ordering::Relaxed);
    }

    pub fn add_checkpoints(&self, count: u64) {
        self.checkpoints.fetch_add(count, Ordering::Relaxed);
    }

    pub fn add_queue_entries_changed(&self, count: u64) {
        self.queue_entries_changed
            .fetch_add(count, Ordering::Relaxed);
    }

    /// Record one timed item and fold its duration into the slowest single-item
    /// duration. Presence distinguishes executed-in-0ms from unexecuted.
    pub fn record_item_duration_ms(&self, elapsed_ms: u64) {
        self.timed_items.fetch_add(1, Ordering::Relaxed);
        self.max_item_ms.fetch_max(elapsed_ms, Ordering::Relaxed);
    }

    /// Count one write transaction and fold its held duration into the max.
    pub fn record_write_transaction(&self, held_ms: u64) {
        self.transactions.fetch_add(1, Ordering::Relaxed);
        self.write_tx_count.fetch_add(1, Ordering::Relaxed);
        self.max_write_tx_ms.fetch_max(held_ms, Ordering::Relaxed);
    }

    fn merge_from(&self, other: &Self) {
        macro_rules! merge_add {
            ($($field:ident),+ $(,)?) => {
                $(
                    self.$field
                        .fetch_add(other.$field.load(Ordering::Relaxed), Ordering::Relaxed);
                )+
            };
        }
        merge_add!(
            rows_scanned,
            rows_decoded,
            bytes_decoded,
            transactions,
            write_tx_count,
            candidates,
            batches,
            skipped,
            settled,
            failed,
            checkpoints,
            queue_entries_changed,
        );
        self.max_write_tx_ms.fetch_max(
            other.max_write_tx_ms.load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
        let other_items = other.timed_items.load(Ordering::Relaxed);
        if other_items > 0 {
            self.timed_items.fetch_add(other_items, Ordering::Relaxed);
            self.max_item_ms
                .fetch_max(other.max_item_ms.load(Ordering::Relaxed), Ordering::Relaxed);
        }
    }
}

/// Read-only copy of a phase's bounded counters for tests and future sinks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StartupPhaseCounterSnapshot {
    pub rows_scanned: u64,
    pub rows_decoded: u64,
    pub bytes_decoded: u64,
    pub transactions: u64,
    pub write_tx_count: u64,
    pub max_write_tx_ms: u64,
    pub candidates: u64,
    pub batches: u64,
    pub skipped: u64,
    pub settled: u64,
    pub failed: u64,
    pub checkpoints: u64,
    pub queue_entries_changed: u64,
    pub max_item_ms: Option<u64>,
}

/// Elapsed attribution and bounded counters for a finished phase.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StartupPhaseSummary {
    pub elapsed_ms: u64,
    /// Sum of named child elapsed times for a scope phase; zero otherwise.
    pub attributed_ms: u64,
    pub counters: StartupPhaseCounterSnapshot,
}

#[derive(Default)]
struct PhaseAggregate {
    elapsed_us: AtomicU64,
    counters: StartupPhaseCounters,
}

fn emit_phase(
    observation: &StartupObservation,
    phase: &'static str,
    elapsed_ms: u64,
    state: &'static str,
    outcome: &str,
) {
    tracing::info!(
        target: "holon::startup",
        startup_id = %observation.startup_id,
        agent_id = observation.agent_id.as_deref(),
        generation = observation.generation,
        phase,
        state,
        outcome,
        elapsed_ms,
        error_class = if outcome == "error" { phase } else { "" },
        "startup phase"
    );
    #[cfg(any(test, feature = "test-support"))]
    if let Some(listener) = &observation.phase_listener {
        listener(phase, state);
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_counters(
    observation: &StartupObservation,
    phase: &'static str,
    elapsed_ms: u64,
    attributed_ms: u64,
    unattributed_ms: Option<u64>,
    counters: &StartupPhaseCounters,
) {
    emit_counter_snapshot(
        observation,
        phase,
        elapsed_ms,
        attributed_ms,
        unattributed_ms,
        counters.snapshot(),
    );
}

#[allow(clippy::too_many_arguments)]
fn emit_counter_snapshot(
    observation: &StartupObservation,
    phase: &'static str,
    elapsed_ms: u64,
    attributed_ms: u64,
    unattributed_ms: Option<u64>,
    snapshot: StartupPhaseCounterSnapshot,
) {
    tracing::info!(
        target: "holon::startup",
        startup_id = %observation.startup_id,
        agent_id = observation.agent_id.as_deref(),
        generation = observation.generation,
        phase,
        state = "counters",
        elapsed_ms,
        attributed_ms,
        unattributed_ms,
        rows_scanned = snapshot.rows_scanned,
        rows_decoded = snapshot.rows_decoded,
        bytes_decoded = snapshot.bytes_decoded,
        transactions = snapshot.transactions,
        write_tx_count = snapshot.write_tx_count,
        max_write_tx_ms = snapshot.max_write_tx_ms,
        candidates = snapshot.candidates,
        batches = snapshot.batches,
        skipped = snapshot.skipped,
        settled = snapshot.settled,
        failed = snapshot.failed,
        checkpoints = snapshot.checkpoints,
        queue_entries_changed = snapshot.queue_entries_changed,
        max_item_ms = snapshot.max_item_ms,
        "startup phase counters"
    );
}

/// Accumulates bounded per-item timing and counters across an interleaved loop
/// so callers emit at most one phase summary per fixed stage name (never per
/// agent or per item).
pub struct AggregatedStartupStage {
    phase: &'static str,
    attempts: u64,
    elapsed_us: u64,
    counters: StartupPhaseCounters,
    failed: bool,
}

impl AggregatedStartupStage {
    pub fn new(phase: &'static str) -> Self {
        Self {
            phase,
            attempts: 0,
            elapsed_us: 0,
            counters: StartupPhaseCounters::default(),
            failed: false,
        }
    }

    pub fn attempts(&self) -> u64 {
        self.attempts
    }

    pub fn counters(&self) -> &StartupPhaseCounters {
        &self.counters
    }

    pub fn record_attempt(&mut self, elapsed_us: u64, succeeded: bool) {
        self.attempts += 1;
        self.elapsed_us = self.elapsed_us.saturating_add(elapsed_us);
        self.counters.record_item_duration_ms(elapsed_us / 1000);
        if !succeeded {
            self.failed = true;
            self.counters.add_failed(1);
        }
    }

    /// Emit one aggregated child record into `parent` if at least one item ran.
    /// Leaving zero-attempt stages unemitted distinguishes unexecuted from
    /// executed-with-0ms.
    pub fn flush_into(self, parent: &StartupPhase) {
        if self.attempts == 0 {
            return;
        }
        let outcome = if self.failed { "error" } else { "ok" };
        parent.record_aggregated_child(
            self.phase,
            self.elapsed_us,
            outcome,
            self.attempts,
            &self.counters,
        );
    }
}

/// A named child of a scope phase. Elapsed time and counters are folded into the
/// parent scope on finish, or on drop if an early return skips the explicit end.
pub struct StartupChildPhase {
    observation: StartupObservation,
    phase: &'static str,
    started: StartupInstant,
    finished: bool,
    counters: StartupPhaseCounters,
    parent: Arc<PhaseAggregate>,
}

impl StartupChildPhase {
    pub fn counters(&self) -> &StartupPhaseCounters {
        &self.counters
    }

    pub fn elapsed_ms(&self) -> u64 {
        self.observation.elapsed_ms(self.started)
    }

    pub fn finish<T>(mut self, result: &Result<T>) {
        let elapsed_us = self.observation.elapsed_us(self.started);
        self.emit_with_elapsed(
            "finished",
            if result.is_ok() { "ok" } else { "error" },
            elapsed_us / 1000,
        );
        self.finished = true;
        self.fold_into_parent(elapsed_us);
    }

    fn emit_with_elapsed(&self, state: &'static str, outcome: &str, elapsed_ms: u64) {
        emit_phase(&self.observation, self.phase, elapsed_ms, state, outcome);
    }

    fn fold_into_parent(&self, elapsed_us: u64) {
        self.parent
            .elapsed_us
            .fetch_add(elapsed_us, Ordering::Relaxed);
        self.parent.counters.merge_from(&self.counters);
    }
}

impl Drop for StartupChildPhase {
    fn drop(&mut self) {
        if !self.finished {
            let elapsed_us = self.observation.elapsed_us(self.started);
            self.emit_with_elapsed("finished", "incomplete", elapsed_us / 1000);
            self.fold_into_parent(elapsed_us);
        }
    }
}

pub struct StartupPhase {
    observation: StartupObservation,
    phase: &'static str,
    started: StartupInstant,
    finished: bool,
    counters: Option<StartupPhaseCounters>,
    children: Option<Arc<PhaseAggregate>>,
    parent: Option<Arc<PhaseAggregate>>,
}

impl StartupPhase {
    pub fn observation(&self) -> &StartupObservation {
        &self.observation
    }

    pub fn counters(&self) -> Option<&StartupPhaseCounters> {
        self.counters.as_ref()
    }

    pub fn finish<T>(mut self, result: &Result<T>) {
        let elapsed_us = self.observation.elapsed_us(self.started);
        self.emit_with_elapsed(
            "finished",
            if result.is_ok() { "ok" } else { "error" },
            elapsed_us / 1000,
        );
        self.finished = true;
        self.fold_with_elapsed(elapsed_us);
    }

    /// Finish the phase and return its elapsed, attributed, and counter
    /// summary. Callers that only report use [`StartupPhase::finish`].
    pub fn finish_with_summary<T>(mut self, result: &Result<T>) -> StartupPhaseSummary {
        let elapsed_us = self.observation.elapsed_us(self.started);
        let elapsed_ms = elapsed_us / 1000;
        let summary = self.summary(elapsed_ms);
        self.emit_with_elapsed(
            "finished",
            if result.is_ok() { "ok" } else { "error" },
            elapsed_ms,
        );
        self.finished = true;
        self.fold_with_elapsed(elapsed_us);
        summary
    }

    fn summary(&self, elapsed_ms: u64) -> StartupPhaseSummary {
        let (attributed_ms, counters) = match &self.children {
            Some(children) => {
                let total = StartupPhaseCounters::default();
                total.merge_from(&children.counters);
                if let Some(own) = &self.counters {
                    total.merge_from(own);
                }
                (
                    children.elapsed_us.load(Ordering::Relaxed) / 1000,
                    total.snapshot(),
                )
            }
            None => (
                0,
                self.counters
                    .as_ref()
                    .map(StartupPhaseCounters::snapshot)
                    .unwrap_or_default(),
            ),
        };
        StartupPhaseSummary {
            elapsed_ms,
            attributed_ms,
            counters,
        }
    }

    /// Create a named child phase; the parent must have been created with
    /// [`StartupObservation::scope`] or [`StartupPhase::child_scope`].
    pub fn child(&self, phase: &'static str) -> StartupChildPhase {
        let parent = self
            .children
            .as_ref()
            .expect("startup child phase requires a scope phase")
            .clone();
        let child = StartupChildPhase {
            observation: self.observation.clone(),
            phase,
            started: self.observation.now(),
            finished: false,
            counters: StartupPhaseCounters::default(),
            parent,
        };
        child.emit_with_elapsed("started", "pending", 0);
        child
    }

    /// Create a named child scope that aggregates its own children and emits
    /// its own counter summary before folding once into the parent scope.
    pub fn child_scope(&self, phase: &'static str) -> StartupPhase {
        let parent = self
            .children
            .as_ref()
            .expect("startup child scope requires a scope phase")
            .clone();
        let child = StartupPhase {
            observation: self.observation.clone(),
            phase,
            started: self.observation.now(),
            finished: false,
            counters: Some(StartupPhaseCounters::default()),
            children: Some(Arc::new(PhaseAggregate::default())),
            parent: Some(parent),
        };
        child.emit_with_elapsed("started", "pending", 0);
        child
    }

    /// Create a named leaf child phase that emits its own counter summary
    /// before folding once into the parent scope.
    pub fn child_counted(&self, phase: &'static str) -> StartupPhase {
        let parent = self
            .children
            .as_ref()
            .expect("startup counted child phase requires a scope phase")
            .clone();
        let child = StartupPhase {
            observation: self.observation.clone(),
            phase,
            started: self.observation.now(),
            finished: false,
            counters: Some(StartupPhaseCounters::default()),
            children: None,
            parent: Some(parent),
        };
        child.emit_with_elapsed("started", "pending", 0);
        child
    }

    /// Record one loop-aggregated child stage into this scope without emitting
    /// per-item logs. `attempts` is exposed on the stage's own summary line
    /// without folding into the parent scope's unique `candidates` count.
    pub fn record_aggregated_child(
        &self,
        phase: &'static str,
        elapsed_us: u64,
        outcome: &'static str,
        attempts: u64,
        counters: &StartupPhaseCounters,
    ) {
        let parent = self
            .children
            .as_ref()
            .expect("startup aggregated child requires a scope phase");
        let elapsed_ms = elapsed_us / 1000;
        emit_phase(&self.observation, phase, elapsed_ms, "finished", outcome);
        let mut stage_snapshot = counters.snapshot();
        stage_snapshot.candidates = stage_snapshot.candidates.max(attempts);
        emit_counter_snapshot(
            &self.observation,
            phase,
            elapsed_ms,
            elapsed_ms,
            None,
            stage_snapshot,
        );
        parent.elapsed_us.fetch_add(elapsed_us, Ordering::Relaxed);
        parent.counters.merge_from(counters);
    }

    fn fold_with_elapsed(&self, elapsed_us: u64) {
        if let Some(parent) = &self.parent {
            parent.elapsed_us.fetch_add(elapsed_us, Ordering::Relaxed);
        }
        match (&self.children, &self.counters) {
            (Some(children), own) => {
                let attributed_ms = children.elapsed_us.load(Ordering::Relaxed) / 1000;
                let elapsed_ms = elapsed_us / 1000;
                let total = StartupPhaseCounters::default();
                total.merge_from(&children.counters);
                if let Some(own) = own {
                    total.merge_from(own);
                }
                emit_counters(
                    &self.observation,
                    self.phase,
                    elapsed_ms,
                    attributed_ms,
                    Some(elapsed_ms.saturating_sub(attributed_ms)),
                    &total,
                );
                if let Some(parent) = &self.parent {
                    parent.counters.merge_from(&total);
                }
            }
            (None, Some(counters)) => {
                let elapsed_ms = elapsed_us / 1000;
                emit_counters(
                    &self.observation,
                    self.phase,
                    elapsed_ms,
                    elapsed_ms,
                    None,
                    counters,
                );
                if let Some(parent) = &self.parent {
                    parent.counters.merge_from(counters);
                }
            }
            (None, None) => {}
        }
    }

    fn emit_with_elapsed(&self, state: &'static str, outcome: &str, elapsed_ms: u64) {
        emit_phase(&self.observation, self.phase, elapsed_ms, state, outcome);
    }
}

impl Drop for StartupPhase {
    fn drop(&mut self) {
        if !self.finished {
            let elapsed_us = self.observation.elapsed_us(self.started);
            self.emit_with_elapsed("finished", "incomplete", elapsed_us / 1000);
            self.fold_with_elapsed(elapsed_us);
        }
    }
}

#[cfg(test)]
mod tests;
