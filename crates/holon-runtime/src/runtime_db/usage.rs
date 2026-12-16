//! Attempt-level usage ledger facade over `usage_attempts`.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use chrono::NaiveDate;

pub use holon_storage::usage::{
    UsageAttemptOutcome, UsageAttemptRecord, UsageDayTotal, UsageTokenCounts,
};
use holon_storage::write_queue::{RuntimeDbWriteContext, RuntimeDbWriter};
use holon_storage::RUNTIME_DB_BUSY_TIMEOUT;

use super::{blocking, RuntimeDb};

const USAGE_BATCH_WINDOW: Duration = Duration::from_millis(250);
const USAGE_BATCH_MAX_RECORDS: usize = 64;
const USAGE_BATCH_FLUSH_CHUNK: usize = 256;
const MAX_BUFFERED_USAGE_ATTEMPTS: usize = 16_384;
const USAGE_BATCH_MAX_WRITE_ATTEMPTS: u8 = 3;
const USAGE_BATCH_RETRY_BACKOFF: Duration = Duration::from_millis(40);

pub(super) struct UsageAttemptBatcher {
    shared: Arc<UsageBatcherShared>,
}

struct UsageBatcherShared {
    writer: RuntimeDbWriter,
    enqueued_generation: AtomicU64,
    flushed_generation: AtomicU64,
    has_unreported_error: AtomicBool,
    state: Mutex<UsageBatcherState>,
    wake_worker: Condvar,
    wake_waiters: Condvar,
}

struct PendingUsageAttempt {
    generation: u64,
    attempts: u8,
    is_sync: bool,
    record: UsageAttemptRecord,
}

#[derive(Default)]
struct UsageBatcherState {
    pending: VecDeque<PendingUsageAttempt>,
    first_pending_at: Option<Instant>,
    enqueued_generation: u64,
    flushed_generation: u64,
    flush_requested_generation: u64,
    last_flush_error: Option<(u64, String)>,
    unreported_flush_error: Option<(u64, bool, String)>,
    closed: bool,
    worker: Option<JoinHandle<()>>,
}

impl UsageAttemptBatcher {
    pub(super) fn new(writer: RuntimeDbWriter) -> Self {
        Self {
            shared: Arc::new(UsageBatcherShared {
                writer,
                enqueued_generation: AtomicU64::new(0),
                flushed_generation: AtomicU64::new(0),
                has_unreported_error: AtomicBool::new(false),
                state: Mutex::new(UsageBatcherState::default()),
                wake_worker: Condvar::new(),
                wake_waiters: Condvar::new(),
            }),
        }
    }

    fn enqueue(&self, records: Vec<UsageAttemptRecord>, flush_now: bool) -> Result<u64> {
        if records.is_empty() {
            return Ok(self.shared.enqueued_generation.load(Ordering::Acquire));
        }
        self.shared.writer.ensure_protected()?;
        let mut state = self
            .shared
            .state
            .lock()
            .map_err(|_| anyhow!("runtime db usage batcher mutex poisoned"))?;
        if state.closed {
            bail!("runtime db usage batcher is closed");
        }
        if !state.pending.is_empty()
            && state.pending.len().saturating_add(records.len()) > MAX_BUFFERED_USAGE_ATTEMPTS
        {
            state.flush_requested_generation = state.enqueued_generation;
            self.shared.wake_worker.notify_one();
            let deadline = Instant::now() + RUNTIME_DB_BUSY_TIMEOUT;
            while !state.closed
                && !state.pending.is_empty()
                && state.pending.len().saturating_add(records.len()) > MAX_BUFFERED_USAGE_ATTEMPTS
            {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    bail!("runtime db usage attempt buffer is full");
                }
                let (next_state, _) = self
                    .shared
                    .wake_waiters
                    .wait_timeout(state, remaining)
                    .map_err(|_| anyhow!("runtime db usage batcher mutex poisoned"))?;
                state = next_state;
            }
            if state.closed {
                bail!("runtime db usage batcher is closed");
            }
        }
        if state.worker.is_none() {
            let shared = Arc::clone(&self.shared);
            let handle = thread::Builder::new()
                .name("holon-usage-batcher".to_string())
                .spawn(move || shared.run_worker())
                .context("spawning runtime db usage batcher thread")?;
            state.worker = Some(handle);
        }
        let was_empty = state.pending.is_empty();
        state.enqueued_generation += 1;
        let generation = state.enqueued_generation;
        self.shared
            .enqueued_generation
            .store(generation, Ordering::Release);
        for record in records {
            state.pending.push_back(PendingUsageAttempt {
                generation,
                attempts: 0,
                is_sync: flush_now,
                record,
            });
        }
        if state.first_pending_at.is_none() {
            state.first_pending_at = Some(Instant::now());
        }
        if flush_now {
            state.flush_requested_generation = generation;
        }
        if flush_now || was_empty || state.pending.len() >= USAGE_BATCH_MAX_RECORDS {
            self.shared.wake_worker.notify_one();
        }
        Ok(generation)
    }

    fn flush(&self) -> Result<()> {
        let target = self.shared.enqueued_generation.load(Ordering::Acquire);
        if !self.shared.has_unreported_error.load(Ordering::Acquire)
            && (target == 0 || self.shared.flushed_generation.load(Ordering::Acquire) >= target)
        {
            return Ok(());
        }
        let baseline = self.shared.flushed_generation.load(Ordering::Acquire);
        self.wait_for_generation(baseline, target, true)
    }

    fn wait_for_generation(
        &self,
        error_after_generation: u64,
        target: u64,
        consume_unreported_barrier_error: bool,
    ) -> Result<()> {
        if target == 0 && !self.shared.has_unreported_error.load(Ordering::Acquire) {
            return Ok(());
        }
        blocking::at_blocking_boundary(|| {
            let mut state = self
                .shared
                .state
                .lock()
                .map_err(|_| anyhow!("runtime db usage batcher mutex poisoned"))?;
            if state.flushed_generation < target {
                state.flush_requested_generation = state.flush_requested_generation.max(target);
                self.shared.wake_worker.notify_one();
                while state.flushed_generation < target {
                    if state.closed && state.worker.is_none() {
                        break;
                    }
                    state = self
                        .shared
                        .wake_waiters
                        .wait(state)
                        .map_err(|_| anyhow!("runtime db usage batcher mutex poisoned"))?;
                }
            }
            if consume_unreported_barrier_error {
                if let Some((_, _, message)) = state.unreported_flush_error.take() {
                    self.shared
                        .has_unreported_error
                        .store(false, Ordering::Release);
                    drop(state);
                    self.shared.writer.ensure_protected()?;
                    return Err(anyhow!(message));
                }
            }
            if let Some((failed_gen, message)) = &state.last_flush_error {
                if *failed_gen > error_after_generation && *failed_gen <= target {
                    let message = message.clone();
                    if state
                        .unreported_flush_error
                        .as_ref()
                        .is_some_and(|(gen, has_async, _)| *gen == *failed_gen && !*has_async)
                    {
                        state.unreported_flush_error = None;
                        self.shared
                            .has_unreported_error
                            .store(false, Ordering::Release);
                    }
                    drop(state);
                    self.shared.writer.ensure_protected()?;
                    return Err(anyhow!(message));
                }
            }
            if state.flushed_generation < target {
                drop(state);
                self.shared.writer.ensure_protected()?;
                bail!("runtime db usage batcher stopped before flushing pending records");
            }
            Ok(())
        })
    }
}

impl Drop for UsageAttemptBatcher {
    fn drop(&mut self) {
        let handle = {
            let Ok(mut state) = self.shared.state.lock() else {
                return;
            };
            state.closed = true;
            state.flush_requested_generation = state.enqueued_generation;
            self.shared.wake_worker.notify_all();
            state.worker.take()
        };
        if let Some(handle) = handle {
            let _ = handle.join();
        }
    }
}

impl UsageBatcherShared {
    fn run_worker(&self) {
        loop {
            let (popped, committed_generation) = {
                let Ok(mut state) = self.state.lock() else {
                    return;
                };
                loop {
                    if state.pending.is_empty() {
                        if state.closed {
                            self.wake_waiters.notify_all();
                            return;
                        }
                        let Ok(next_state) = self.wake_worker.wait(state) else {
                            return;
                        };
                        state = next_state;
                        continue;
                    }
                    let ready_by_flush = state.closed
                        || state.flush_requested_generation > state.flushed_generation
                        || state.pending.len() >= USAGE_BATCH_MAX_RECORDS;
                    if ready_by_flush {
                        break;
                    }
                    let elapsed = state
                        .first_pending_at
                        .map_or(USAGE_BATCH_WINDOW, |first| first.elapsed());
                    if elapsed >= USAGE_BATCH_WINDOW {
                        break;
                    }
                    let wait = USAGE_BATCH_WINDOW.saturating_sub(elapsed);
                    let Ok((next_state, _)) = self.wake_worker.wait_timeout(state, wait) else {
                        return;
                    };
                    state = next_state;
                }
                let take_count = state.pending.len().min(USAGE_BATCH_FLUSH_CHUNK);
                let mut popped = Vec::with_capacity(take_count);
                for _ in 0..take_count {
                    if let Some(item) = state.pending.pop_front() {
                        popped.push(item);
                    }
                }
                let committed_generation = match state.pending.front() {
                    Some(next) => next.generation.saturating_sub(1),
                    None => {
                        state.first_pending_at = None;
                        state.enqueued_generation
                    }
                };
                (popped, committed_generation)
            };

            let records: Vec<UsageAttemptRecord> =
                popped.iter().map(|item| item.record.clone()).collect();
            let write_result = self.write_batch(&records);
            match write_result {
                Ok(()) => {
                    let Ok(mut state) = self.state.lock() else {
                        return;
                    };
                    if committed_generation > state.flushed_generation {
                        state.flushed_generation = committed_generation;
                        self.flushed_generation
                            .store(committed_generation, Ordering::Release);
                    }
                    self.wake_waiters.notify_all();
                }
                Err(error) => {
                    let error_message = format!("{error:#}");
                    let max_attempts = popped
                        .iter()
                        .map(|item| item.attempts.saturating_add(1))
                        .max()
                        .unwrap_or(USAGE_BATCH_MAX_WRITE_ATTEMPTS);
                    let can_retry = max_attempts < USAGE_BATCH_MAX_WRITE_ATTEMPTS
                        && self.writer.ensure_protected().is_ok();
                    if can_retry {
                        tracing::warn!(
                            error = %error_message,
                            records = popped.len(),
                            attempt = max_attempts,
                            max_attempts = USAGE_BATCH_MAX_WRITE_ATTEMPTS,
                            "runtime db usage attempt batch write failed; retrying batch"
                        );
                        {
                            let Ok(mut state) = self.state.lock() else {
                                return;
                            };
                            for mut item in popped.into_iter().rev() {
                                item.attempts = item.attempts.saturating_add(1);
                                state.pending.push_front(item);
                            }
                            if state.first_pending_at.is_none() {
                                state.first_pending_at = Some(Instant::now() - USAGE_BATCH_WINDOW);
                            }
                        }
                        thread::sleep(USAGE_BATCH_RETRY_BACKOFF);
                        continue;
                    }

                    let has_async = popped.iter().any(|item| !item.is_sync);
                    tracing::warn!(
                        error = %error_message,
                        records = popped.len(),
                        attempts = max_attempts,
                        "runtime db usage attempt batch write failed permanently; dropping batch"
                    );
                    let Ok(mut state) = self.state.lock() else {
                        return;
                    };
                    let failed_gen = committed_generation.max(state.flushed_generation + 1);
                    state.last_flush_error = Some((failed_gen, error_message.clone()));
                    let prior_async = state
                        .unreported_flush_error
                        .as_ref()
                        .is_some_and(|(_, async_flag, _)| *async_flag);
                    state.unreported_flush_error =
                        Some((failed_gen, has_async || prior_async, error_message));
                    self.has_unreported_error.store(true, Ordering::Release);
                    if committed_generation > state.flushed_generation {
                        state.flushed_generation = committed_generation;
                        self.flushed_generation
                            .store(committed_generation, Ordering::Release);
                    }
                    self.wake_waiters.notify_all();
                }
            }
        }
    }

    fn write_batch(&self, records: &[UsageAttemptRecord]) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let mut context =
            RuntimeDbWriteContext::background("runtime_db.usage_attempts", "usage_attempts");
        if let Some(agent_id) = records.first().map(|record| record.agent_id.as_str()) {
            if records.iter().all(|record| record.agent_id == agent_id) {
                context = context.with_agent_id(agent_id);
            }
        }
        self.writer.append_wait_with_context(context, |tx| {
            holon_storage::usage::append_usage_attempts(tx, records)
        })
    }
}

impl RuntimeDb {
    /// Non-blocking micro-batched enqueue for live turn attempt telemetry.
    ///
    /// Enqueued rows coalesce across concurrent turns (`250ms` or `64` rows)
    /// and are drained automatically before usage reads, checkpoints, backups,
    /// retention passes, host shutdown, and `RuntimeDb` drop.
    pub fn enqueue_usage_attempts(&self, records: Vec<UsageAttemptRecord>) -> Result<()> {
        self.usage_batcher.enqueue(records, false).map(|_| ())
    }

    /// Flush any micro-batched `usage_attempts` rows to `state/runtime.sqlite`.
    /// O(1) atomic no-op when no buffered rows are pending.
    pub fn flush_usage_attempts(&self) -> Result<()> {
        self.usage_batcher.flush()
    }

    /// Append attempt rows to the usage ledger and wait for commit.
    ///
    /// The ledger is runtime state shared with the rest of `state/runtime.sqlite`,
    /// so it reuses the same writer, WAL, backup, and retention paths instead of
    /// the diagnostics store.
    pub fn append_usage_attempts(&self, records: &[UsageAttemptRecord]) -> Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let target = self.usage_batcher.enqueue(records.to_vec(), true)?;
        self.usage_batcher
            .wait_for_generation(target.saturating_sub(1), target, false)
    }

    pub fn usage_daily_totals(
        &self,
        agent_id: Option<&str>,
        from_day: NaiveDate,
        to_day: NaiveDate,
    ) -> Result<Vec<UsageDayTotal>> {
        self.flush_usage_attempts()?;
        self.with_read(|connection| {
            holon_storage::usage::usage_daily_totals(connection, agent_id, from_day, to_day)
        })
    }

    pub fn usage_attempt_count(&self, agent_id: Option<&str>) -> Result<u64> {
        self.flush_usage_attempts()?;
        self.with_read(|connection| holon_storage::usage::usage_attempt_count(connection, agent_id))
    }
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
#[path = "usage/writer_queue_tests.rs"]
mod writer_queue_tests;

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, Utc};
    use holon_storage::usage::UsageTokenCounts;

    fn runtime_db() -> anyhow::Result<(tempfile::TempDir, RuntimeDb)> {
        let directory = tempfile::tempdir()?;
        let db = RuntimeDb::open_and_migrate(
            directory.path().join("state/runtime.sqlite"),
            directory.path().join("state/runtime.lock"),
        )?;
        Ok((directory, db))
    }

    fn attempt(
        area: &mut Vec<UsageAttemptRecord>,
        id: &str,
        model_ref: &str,
        endpoint: &str,
        outcome: UsageAttemptOutcome,
        token_usage: Option<u64>,
        started_at: chrono::DateTime<Utc>,
    ) {
        area.push(UsageAttemptRecord {
            attempt_id: id.into(),
            agent_id: "agent-a".into(),
            turn_id: Some("turn-a".into()),
            work_item_id: Some("work-a".into()),
            task_id: None,
            round_index: Some(0),
            attempt_index: 1,
            started_at,
            provider: "opencode-go".into(),
            endpoint: endpoint.into(),
            model_id: "kimi-k2".into(),
            model_ref: model_ref.into(),
            transport: (outcome == UsageAttemptOutcome::Success).then(|| "openai_chat".to_string()),
            service_tier: None,
            outcome,
            failure_category: (outcome != UsageAttemptOutcome::Success)
                .then(|| "server_error".to_string()),
            token_usage: token_usage.map(|tokens| UsageTokenCounts {
                uncached_input_tokens: tokens,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                output_tokens: 1,
                reasoning_tokens: None,
            }),
            trace_id: None,
            span_id: None,
        });
    }

    #[test]
    fn ledger_records_each_attempt_once_and_keeps_missing_usage_visible() -> anyhow::Result<()> {
        let (directory, db) = runtime_db()?;
        let now = Utc::now();
        let mut records = Vec::new();
        attempt(
            &mut records,
            "attempt-success",
            "opencode-go@default/kimi-k2",
            "default",
            UsageAttemptOutcome::Success,
            Some(100),
            now,
        );
        attempt(
            &mut records,
            "attempt-fallback-missing",
            "opencode-go@default/kimi-k2",
            "default",
            UsageAttemptOutcome::FailedRetryable,
            None,
            now,
        );
        attempt(
            &mut records,
            "attempt-transport-failure",
            "opencode-go@messages/kimi-k2",
            "messages",
            UsageAttemptOutcome::FailedTerminal,
            None,
            now,
        );
        db.append_usage_attempts(&records)?;

        // One row per attempt, never a second row per round or turn.
        assert_eq!(db.usage_attempt_count(None)?, 3);
        assert_eq!(db.usage_attempt_count(Some("agent-a"))?, 3);
        assert_eq!(db.usage_attempt_count(Some("agent-b"))?, 0);

        let day = now.date_naive();
        let totals = db.usage_daily_totals(None, day, day)?;
        assert_eq!(totals.len(), 1);
        assert_eq!(totals[0].attempts, 3);
        assert_eq!(totals[0].reported_attempts, 1);
        assert_eq!(totals[0].missing_attempts, 2);
        assert_eq!(totals[0].uncached_input_tokens, 100);

        // Billing identity keeps folded provider ids apart.
        let connection = db.connection()?;
        let endpoints: Vec<String> = connection
            .prepare("SELECT endpoint FROM usage_attempts ORDER BY attempt_id")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(
            endpoints,
            vec![
                "default".to_string(),
                "default".to_string(),
                "messages".to_string()
            ]
        );

        // The ledger lives in `state/runtime.sqlite`, so the supported backup
        // path (copying the runtime database) already carries it.
        db.run_wal_checkpoint_pass()?;
        let copied = directory.path().join("state/runtime.sqlite");
        let restored_dir = tempfile::tempdir()?;
        std::fs::create_dir_all(restored_dir.path().join("state"))?;
        std::fs::copy(copied, restored_dir.path().join("state/runtime.sqlite"))?;
        drop(db);
        let restored = RuntimeDb::open_and_migrate(
            restored_dir.path().join("state/runtime.sqlite"),
            restored_dir.path().join("state/runtime.lock"),
        )?;
        assert_eq!(restored.usage_attempt_count(None)?, 3);
        Ok(())
    }
}
