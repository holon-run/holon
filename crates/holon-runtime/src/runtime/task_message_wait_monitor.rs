//! Convergence policy for the durable Agent Message wait monitor loops.
//!
//! Both the reply read and the result commit of a persisted wait task can fail.
//! Retrying is only meaningful while the failure can still change: an owner
//! that was replaced or a withdrawn Task record can never succeed, and the
//! previous unconditional one-second retry kept orphan monitors alive and
//! flooded the journal (#4601).

use std::time::Duration;

use tokio::time::Instant;

use crate::runtime_db::task_snapshot::TaskSnapshotError;
use crate::runtime_error::RuntimeError;

use super::mutation_owner::MutationOwnerError;

/// Pacing of the bounded retry used by the wait monitor loops. The first
/// attempt is immediate, then the delay doubles up to the cap until the budget
/// is spent. Both loops retain one recovery responsibility for a durable task,
/// so pacing only changes latency and journal volume, not durability.
///
/// The budget measures retry time, not monitor lifetime: it starts on the first
/// failure, so a wait that stayed healthy for hours still gets the full window.
const RETRY_MIN_DELAY: Duration = Duration::from_millis(500);
const RETRY_MAX_DELAY: Duration = Duration::from_secs(30);
const RETRY_BUDGET: Duration = Duration::from_secs(15 * 60);

/// Why a monitor pass must not simply retry forever.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MessageWaitMonitorFailure {
    /// Another mutation owner superseded this instance's slot. Only the
    /// successor owner can resolve the durable wait, so this monitor stops and
    /// leaves the persisted task for owner reconciliation.
    OwnerReplaced,
    /// The Task record is gone; there is no durable target left to finish.
    TaskWithdrawn,
    /// The persisted Task no longer describes this wait (foreign record,
    /// changed canonical body, or retired scope).
    CanonicalChanged,
    /// The failure may still resolve; retry within the bounded budget.
    Retryable,
}

impl MessageWaitMonitorFailure {
    /// Classify a read or commit failure. Unrecognized failures stay retryable
    /// because the retry budget bounds them; only failures that provably cannot
    /// succeed here stop the monitor early.
    pub(super) fn classify(error: &anyhow::Error) -> Self {
        if error.chain().any(|cause| {
            matches!(
                cause.downcast_ref::<MutationOwnerError>(),
                Some(MutationOwnerError::Replaced)
            )
        }) {
            return Self::OwnerReplaced;
        }
        let runtime_code = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<RuntimeError>())
            .map(|error| error.descriptor().code.as_str());
        if runtime_code == Some("task_not_found") {
            return Self::TaskWithdrawn;
        }
        if error.chain().any(|cause| {
            matches!(
                cause.downcast_ref::<TaskSnapshotError>(),
                Some(
                    TaskSnapshotError::CanonicalChanged(_)
                        | TaskSnapshotError::ForeignRecord(_)
                        | TaskSnapshotError::RetiredScope
                )
            )
        }) {
            return Self::CanonicalChanged;
        }
        Self::Retryable
    }
}

/// Bounded exponential retry used by both monitor loops.
#[derive(Debug)]
pub(super) struct MessageWaitMonitorRetry {
    next_delay: Duration,
    deadline: Option<Instant>,
}

impl MessageWaitMonitorRetry {
    /// The deadline stays open until the first failure, because the budget
    /// bounds retry time and a monitor can wait for a reply for hours.
    pub(super) fn new() -> Self {
        Self {
            next_delay: RETRY_MIN_DELAY,
            deadline: None,
        }
    }

    /// Delay before the next attempt, or `None` once the budget is spent.
    pub(super) fn next_delay(&mut self, now: Instant) -> Option<Duration> {
        let deadline = *self.deadline.get_or_insert(now + RETRY_BUDGET);
        if now >= deadline {
            return None;
        }
        let delay = self.next_delay.min(deadline - now);
        self.next_delay = (self.next_delay * 2).min(RETRY_MAX_DELAY);
        Some(delay)
    }
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
#[path = "task_message_wait_monitor/tests.rs"]
mod tests;
