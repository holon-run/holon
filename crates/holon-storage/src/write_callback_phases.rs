//! Per-attempt timings for selected synchronous SQLite write callbacks.

use std::{
    cell::Cell,
    fmt,
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
#[repr(usize)]
pub enum WriteCallbackPhase {
    QueuePreflight,
    QueueBusiness,
    QueueFinalize,
    QueueFinalizePending,
    QueueFinalizeMemoryBudget,
    QueueFinalizeWork,
    QueueFinalizeDispatchMemory,
    QueueFinalizeTask,
    QueueFinalizeScheduling,
    QueueFinalizeCurrent,
    QueueFinalizeNative,
    QueueReceiptPersist,
    ToolPreflight,
    ToolBusiness,
    ToolFinalize,
    RecoveryPreflight,
    RecoveryReceiptLookup,
    RecoveryPrepare,
}

const PHASE_NAMES: [&str; WriteCallbackPhase::RecoveryPrepare as usize + 1] = [
    "queue_preflight",
    "queue_business",
    "queue_finalize",
    "queue_finalize_pending",
    "queue_finalize_memory_budget",
    "queue_finalize_work",
    "queue_finalize_dispatch_memory",
    "queue_finalize_task",
    "queue_finalize_scheduling",
    "queue_finalize_current",
    "queue_finalize_native",
    "queue_receipt_persist",
    "tool_preflight",
    "tool_business",
    "tool_finalize",
    "recovery_preflight",
    "recovery_receipt_lookup",
    "recovery_prepare",
];

/// Supply the same recorder to the synchronous writer and callback. Do not
/// share it between logical writes. Timings may nest and are not additive.
#[derive(Default)]
pub struct WriteCallbackPhases {
    phases: [Cell<Option<Duration>>; PHASE_NAMES.len()],
    write_upgrade: Cell<Option<Instant>>,
}

impl WriteCallbackPhase {
    #[must_use]
    pub fn start(
        self,
        phases: Option<&WriteCallbackPhases>,
    ) -> Option<WriteCallbackPhaseTimer<'_>> {
        phases.map(|phases| WriteCallbackPhaseTimer {
            slot: &phases.phases[self as usize],
            started: Instant::now(),
        })
    }
}

pub struct WriteCallbackPhaseTimer<'a> {
    slot: &'a Cell<Option<Duration>>,
    started: Instant,
}

impl Drop for WriteCallbackPhaseTimer<'_> {
    fn drop(&mut self) {
        let previous = self.slot.get().unwrap_or_default();
        self.slot
            .set(Some(previous.saturating_add(self.started.elapsed())));
    }
}

impl WriteCallbackPhases {
    /// Record where the callback's read-only prefix ends and its first write
    /// statement begins. DEFERRED attempts report the write-lock hold from
    /// this mark instead of from `BEGIN`.
    pub fn mark_write_upgrade(&self) {
        if self.write_upgrade.get().is_none() {
            self.write_upgrade.set(Some(Instant::now()));
        }
    }

    /// Write-lock hold measured from the first-write mark, when present.
    pub(crate) fn held_since_write_upgrade(&self, now: Instant) -> Option<Duration> {
        self.write_upgrade
            .get()
            .map(|started| now.duration_since(started))
    }

    pub(crate) fn reset(&self) {
        self.write_upgrade.set(None);
        for slot in &self.phases {
            slot.set(None);
        }
    }

    pub(crate) fn log_value(&self) -> Option<impl tracing::Value + '_> {
        self.phases
            .iter()
            .any(|slot| slot.get().is_some())
            .then(|| tracing::field::display(self))
    }
}

impl fmt::Display for WriteCallbackPhases {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut separator = "";
        for (name, slot) in PHASE_NAMES.iter().zip(&self.phases) {
            if let Some(elapsed) = slot.get() {
                write!(f, "{separator}{name}:{}", elapsed.as_micros())?;
                separator = ",";
            }
        }
        Ok(())
    }
}
