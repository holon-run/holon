use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Initial single-turn resource bounds calibrated per issue #6203.
///
/// These bounds protect the runtime against runaway or malformed local programs
/// and are NOT a public configuration contract or a multi-tenant security sandbox.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScriptLimits {
    /// Maximum UTF-8 byte length of a Program source (`128 KiB`).
    pub max_program_bytes: usize,
    /// Maximum serialized JSON byte length of a single input, request, or response (`256 KiB`).
    pub max_payload_bytes: usize,
    /// Maximum wire frame byte length over parent/worker stdio pipes (`max_payload_bytes + 16 KiB` envelope).
    pub max_frame_bytes: usize,
    /// Maximum JSON nesting depth (`64`).
    pub max_json_depth: usize,
    /// QuickJS VM heap ceiling (`16 MiB`). Does not cap total OS process RSS.
    pub js_heap_limit_bytes: usize,
    /// QuickJS VM stack ceiling (`512 KiB`).
    pub js_stack_limit_bytes: usize,
    /// Maximum QuickJS CPU wall time for a single load, validation, or step (`500 ms`).
    pub max_single_js_ms: u64,
    /// Maximum cumulative QuickJS CPU wall time across an entire turn (`2,000 ms`).
    /// Waiting on host driver responses does NOT consume this budget.
    pub max_turn_js_ms: u64,
    /// Maximum total `yield` requests (`self.think` + `self.tool` combined) per turn (`64`).
    pub max_yield_requests: u32,
    /// Extra host watchdog margin on top of `max_single_js_ms` before forcible `SIGKILL` (`500 ms`).
    pub watchdog_grace_ms: u64,
    /// Maximum time the host waits for a single external driver response (`30,000 ms`).
    pub max_driver_wait_ms: u64,
}

impl Default for ScriptLimits {
    fn default() -> Self {
        let max_payload_bytes = 256 * 1024;
        Self {
            max_program_bytes: 128 * 1024,
            max_payload_bytes,
            max_frame_bytes: max_payload_bytes + 16 * 1024,
            max_json_depth: 64,
            js_heap_limit_bytes: 16 * 1024 * 1024,
            js_stack_limit_bytes: 512 * 1024,
            max_single_js_ms: 500,
            max_turn_js_ms: 2_000,
            max_yield_requests: 64,
            watchdog_grace_ms: 500,
            max_driver_wait_ms: 30_000,
        }
    }
}

impl ScriptLimits {
    pub fn single_js_timeout(&self) -> Duration {
        Duration::from_millis(self.max_single_js_ms)
    }

    pub fn turn_js_timeout(&self) -> Duration {
        Duration::from_millis(self.max_turn_js_ms)
    }

    pub fn host_step_watchdog_timeout(&self) -> Duration {
        Duration::from_millis(self.max_single_js_ms.saturating_add(self.watchdog_grace_ms))
    }

    pub fn driver_wait_timeout(&self) -> Duration {
        Duration::from_millis(self.max_driver_wait_ms)
    }
}
