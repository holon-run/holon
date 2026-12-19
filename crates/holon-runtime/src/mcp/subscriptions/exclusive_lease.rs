//! Shared daemon-local exclusive acquisition coordinator (`#5619`).
//!
//! Enforces mutual exclusion by `(trusted_provider_id, environment,
//! principal_kind, principal_id)` (`ExclusiveHostKey`) across BOTH:
//! - Legacy Resolve/Collect exclusive sources (`source_host.rs`)
//! - Standard Push exclusive sources (`server_host.rs`)
//!
//! Invariants:
//! 1. At most one active collector mode (`LegacyCollect` OR `StandardPush`)
//!    may hold an `ExclusiveHostKey` at a time.
//! 2. On the `StandardPush` path, multiple bindings may share a lease ONLY
//!    when their `#5582` `ServerInstanceKey` is identical across all six
//!    security-boundary dimensions; otherwise the second collector is refused.
//! 3. Generations are strictly monotonic per `ExclusiveHostKey` across Collect,
//!    Push, credential rotation, revocation, restart, migration, and rollback.
//! 4. If a previous collector fails stop confirmation, the slot enters
//!    `StopUnconfirmed` and refuses to start any other collector until stop is
//!    confirmed.

use super::{server_host::ServerInstanceKey, source_host::ExclusiveHostKey};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};
use thiserror::Error;
use uuid::Uuid;

/// Explicit opt-in policy gating standard Push admission for known exclusive
/// sources. Defaults to denying all known exclusive sources (`#5619`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExclusivePushAdmissionPolicy {
    #[serde(default)]
    pub allow_telegram: bool,
    #[serde(default)]
    pub allow_feishu: bool,
}

impl ExclusivePushAdmissionPolicy {
    pub const fn deny_all() -> Self {
        Self {
            allow_telegram: false,
            allow_feishu: false,
        }
    }

    pub const fn allows_telegram(&self) -> bool {
        self.allow_telegram
    }

    pub const fn allows_feishu(&self) -> bool {
        self.allow_feishu
    }
}

/// Collector mode currently holding an `ExclusiveHostKey`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExclusiveCollectorMode {
    LegacyCollect,
    StandardPush,
}

impl ExclusiveCollectorMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LegacyCollect => "legacy_collect",
            Self::StandardPush => "standard_push",
        }
    }
}

/// Errors returned when acquiring an exclusive collector lease.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ExclusiveLeaseError {
    #[error("{0}")]
    Conflict(&'static str),
    #[error(
        "previous exclusive collector stop is unconfirmed; refusing to start another collector"
    )]
    StopUnconfirmed,
}

/// Secret-free diagnostic snapshot of one slot in [`ExclusiveCollectorCoordinator`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExclusiveCoordinatorSlotSnapshot {
    pub exclusive_host_key: ExclusiveHostKey,
    pub state: &'static str,
    pub mode: Option<ExclusiveCollectorMode>,
    pub generation: u64,
    pub active_holders: usize,
    pub instance_short_id: Option<String>,
}

enum SlotState {
    Vacant,
    LegacyCollect {
        generation: u64,
        lease_token: String,
    },
    StandardPush {
        generation: u64,
        lease_token: String,
        instance_key: ServerInstanceKey,
        holders: usize,
        /// Count of holders in this generation that exited without confirmed
        /// stop. Kept separate from `holders` so remaining holders still
        /// decrement cleanly while blocking any new acquisition and fencing
        /// commits; transitions to `StopUnconfirmed` once `holders` reaches 0.
        unconfirmed_exits: usize,
    },
    StopUnconfirmed {
        generation: u64,
        previous_mode: ExclusiveCollectorMode,
        instance_key: Option<ServerInstanceKey>,
    },
}

struct SlotEntry {
    next_generation: u64,
    state: SlotState,
    /// Per-host-key commit serialization lock. Lock ordering: ALWAYS acquire
    /// `commit_fence` BEFORE `slots` (never while holding `slots`). Held
    /// across inbox SQLite commits so `fence_active_lease` / release /
    /// `mark_stop_unconfirmed` are linearizable with commits.
    commit_fence: Arc<Mutex<()>>,
}

impl SlotEntry {
    fn new() -> Self {
        Self {
            next_generation: 1,
            state: SlotState::Vacant,
            commit_fence: Arc::new(Mutex::new(())),
        }
    }

    fn allocate_generation(&mut self) -> (u64, String) {
        let gen = self.next_generation;
        self.next_generation = self.next_generation.saturating_add(1);
        let token = Uuid::new_v4().simple().to_string();
        (gen, token)
    }
}

/// Daemon-local exclusive lease coordinator shared between `source_host`
/// (legacy Collect) and `server_host` (standard Push).
#[derive(Clone, Default)]
pub struct ExclusiveCollectorCoordinator {
    slots: Arc<Mutex<HashMap<ExclusiveHostKey, SlotEntry>>>,
    slot_changed: Arc<tokio::sync::Notify>,
}

impl ExclusiveCollectorCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    fn commit_fence_for(&self, host_key: &ExclusiveHostKey) -> Arc<Mutex<()>> {
        let mut slots = self.slots.lock().unwrap();
        slots
            .entry(host_key.clone())
            .or_insert_with(SlotEntry::new)
            .commit_fence
            .clone()
    }

    /// Acquire exclusive ownership for a legacy Resolve/Collect Source Host.
    pub fn acquire_legacy_collect(
        &self,
        host_key: &ExclusiveHostKey,
    ) -> Result<ExclusiveCollectLeaseGuard, ExclusiveLeaseError> {
        let mut slots = self.slots.lock().unwrap();
        let entry = slots.entry(host_key.clone()).or_insert_with(SlotEntry::new);
        match &entry.state {
            SlotState::Vacant => {
                let (generation, lease_token) = entry.allocate_generation();
                entry.state = SlotState::LegacyCollect {
                    generation,
                    lease_token: lease_token.clone(),
                };
                Ok(ExclusiveCollectLeaseGuard {
                    coordinator: self.clone(),
                    host_key: host_key.clone(),
                    generation,
                    lease_token,
                    settled: false,
                })
            }
            SlotState::LegacyCollect { .. } => Err(ExclusiveLeaseError::Conflict(
                "exclusive collector lease is already held by an active legacy collect host",
            )),
            SlotState::StandardPush {
                unconfirmed_exits, ..
            } if *unconfirmed_exits > 0 => Err(ExclusiveLeaseError::StopUnconfirmed),
            SlotState::StandardPush { .. } => Err(ExclusiveLeaseError::Conflict(
                "exclusive collector lease is already held by an active standard push instance",
            )),
            SlotState::StopUnconfirmed { .. } => Err(ExclusiveLeaseError::StopUnconfirmed),
        }
    }

    /// Read-only pre-check verifying whether `instance_key` is compatible with
    /// the current slot state for `host_key` without mutating leases.
    pub fn check_standard_push_compatibility(
        &self,
        host_key: &ExclusiveHostKey,
        instance_key: &ServerInstanceKey,
    ) -> Result<(), ExclusiveLeaseError> {
        let slots = self.slots.lock().unwrap();
        let Some(entry) = slots.get(host_key) else {
            return Ok(());
        };
        match &entry.state {
            SlotState::Vacant => Ok(()),
            SlotState::StandardPush {
                unconfirmed_exits, ..
            } if *unconfirmed_exits > 0 => Err(ExclusiveLeaseError::StopUnconfirmed),
            SlotState::StandardPush {
                instance_key: active_key,
                ..
            } => {
                if active_key == instance_key {
                    Ok(())
                } else {
                    Err(ExclusiveLeaseError::Conflict(
                        "exclusive push collector is already held under a different security boundary or alias",
                    ))
                }
            }
            SlotState::LegacyCollect { .. } => Err(ExclusiveLeaseError::Conflict(
                "exclusive collector lease is already held by an active legacy collect host",
            )),
            SlotState::StopUnconfirmed { .. } => Err(ExclusiveLeaseError::StopUnconfirmed),
        }
    }

    /// Acquire or share exclusive ownership for a standard Push instance.
    ///
    /// Sharing is permitted ONLY when the active holder is `StandardPush`, has
    /// zero unconfirmed exits, AND its `#5582` [`ServerInstanceKey`] is
    /// identical. Any other active mode, different security boundary, or
    /// unconfirmed prior stop fails closed.
    pub fn acquire_standard_push(
        &self,
        host_key: &ExclusiveHostKey,
        instance_key: &ServerInstanceKey,
    ) -> Result<ExclusivePushLeaseGuard, ExclusiveLeaseError> {
        let mut slots = self.slots.lock().unwrap();
        let entry = slots.entry(host_key.clone()).or_insert_with(SlotEntry::new);
        let commit_fence = entry.commit_fence.clone();
        match &mut entry.state {
            SlotState::Vacant => {
                let (generation, lease_token) = entry.allocate_generation();
                entry.state = SlotState::StandardPush {
                    generation,
                    lease_token: lease_token.clone(),
                    instance_key: instance_key.clone(),
                    holders: 1,
                    unconfirmed_exits: 0,
                };
                Ok(ExclusivePushLeaseGuard {
                    coordinator: self.clone(),
                    host_key: host_key.clone(),
                    instance_key: instance_key.clone(),
                    commit_fence,
                    generation,
                    lease_token,
                    settled: false,
                })
            }
            SlotState::StandardPush {
                unconfirmed_exits, ..
            } if *unconfirmed_exits > 0 => Err(ExclusiveLeaseError::StopUnconfirmed),
            SlotState::StandardPush {
                generation,
                lease_token,
                instance_key: active_key,
                holders,
                ..
            } => {
                if active_key != instance_key {
                    return Err(ExclusiveLeaseError::Conflict(
                        "exclusive push collector is already held under a different security boundary or alias",
                    ));
                }
                *holders = holders.saturating_add(1);
                Ok(ExclusivePushLeaseGuard {
                    coordinator: self.clone(),
                    host_key: host_key.clone(),
                    instance_key: instance_key.clone(),
                    commit_fence,
                    generation: *generation,
                    lease_token: lease_token.clone(),
                    settled: false,
                })
            }
            SlotState::LegacyCollect { .. } => Err(ExclusiveLeaseError::Conflict(
                "exclusive collector lease is already held by an active legacy collect host",
            )),
            SlotState::StopUnconfirmed { .. } => Err(ExclusiveLeaseError::StopUnconfirmed),
        }
    }

    fn is_lease_live_locked(
        slots: &HashMap<ExclusiveHostKey, SlotEntry>,
        host_key: &ExclusiveHostKey,
        generation: u64,
        lease_token: &str,
    ) -> bool {
        let Some(entry) = slots.get(host_key) else {
            return false;
        };
        match &entry.state {
            SlotState::LegacyCollect {
                generation: active_gen,
                lease_token: active_token,
            } => *active_gen == generation && active_token == lease_token,
            SlotState::StandardPush {
                generation: active_gen,
                lease_token: active_token,
                unconfirmed_exits,
                ..
            } => {
                *unconfirmed_exits == 0 && *active_gen == generation && active_token == lease_token
            }
            SlotState::Vacant | SlotState::StopUnconfirmed { .. } => false,
        }
    }

    /// Check whether `(host_key, generation, lease_token)` is still the live
    /// current collector generation. Used inside `StreamFence` to reject late
    /// callbacks from rotated, revoked, migrated, or rolled-back generations.
    pub fn is_lease_live(
        &self,
        host_key: &ExclusiveHostKey,
        generation: u64,
        lease_token: &str,
    ) -> bool {
        let slots = self.slots.lock().unwrap();
        Self::is_lease_live_locked(&slots, host_key, generation, lease_token)
    }

    /// Immediately fence the active generation's lease token so any late
    /// in-flight callbacks for `expected_generation` are rejected before commit,
    /// without releasing exclusive ownership until stop is confirmed.
    ///
    /// Acquires the host key's commit fence so any in-flight SQLite inbox
    /// commit holding that fence finishes before this call returns.
    pub fn fence_active_lease(&self, host_key: &ExclusiveHostKey, expected_generation: u64) {
        let fence = self.commit_fence_for(host_key);
        let _fence_guard = fence.lock().unwrap();
        let mut slots = self.slots.lock().unwrap();
        let Some(entry) = slots.get_mut(host_key) else {
            return;
        };
        match &mut entry.state {
            SlotState::LegacyCollect {
                generation,
                lease_token,
            }
            | SlotState::StandardPush {
                generation,
                lease_token,
                ..
            } if *generation == expected_generation => {
                *lease_token = Uuid::new_v4().simple().to_string();
            }
            _ => {}
        }
    }

    /// Mark an exclusive host key as `StopUnconfirmed` for `expected_generation`,
    /// refusing any new collector until stop is confirmed for that generation.
    ///
    /// Never clobbers a newer generation, never resurrects an already-released
    /// `Vacant` slot (preventing late/stale calls from creating permanent
    /// deadlocks), and never erases live `StandardPush` holder counts.
    ///
    /// Returns `true` if a matching slot transitioned to or updated
    /// `StopUnconfirmed`, or `false` if the call was a no-op.
    pub fn mark_stop_unconfirmed(
        &self,
        host_key: &ExclusiveHostKey,
        expected_generation: u64,
        _previous_mode: ExclusiveCollectorMode,
        instance_key: Option<ServerInstanceKey>,
    ) -> bool {
        let fence = self.commit_fence_for(host_key);
        let _fence_guard = fence.lock().unwrap();
        let mut slots = self.slots.lock().unwrap();
        let Some(entry) = slots.get_mut(host_key) else {
            return false;
        };
        match &mut entry.state {
            SlotState::LegacyCollect { generation, .. } if *generation == expected_generation => {
                entry.state = SlotState::StopUnconfirmed {
                    generation: expected_generation,
                    previous_mode: ExclusiveCollectorMode::LegacyCollect,
                    instance_key: None,
                };
                true
            }
            SlotState::StandardPush {
                generation,
                lease_token,
                instance_key: active_instance_key,
                holders,
                unconfirmed_exits,
            } if *generation == expected_generation => {
                *lease_token = Uuid::new_v4().simple().to_string();
                if *holders > 0 {
                    *unconfirmed_exits = unconfirmed_exits.saturating_add(1);
                } else {
                    entry.state = SlotState::StopUnconfirmed {
                        generation: expected_generation,
                        previous_mode: ExclusiveCollectorMode::StandardPush,
                        instance_key: instance_key.or_else(|| Some(active_instance_key.clone())),
                    };
                }
                true
            }
            SlotState::StopUnconfirmed {
                generation,
                instance_key: existing_key,
                ..
            } if *generation == expected_generation => {
                if existing_key.is_none() && instance_key.is_some() {
                    *existing_key = instance_key;
                }
                true
            }
            _ => false,
        }
    }

    /// Clear `StopUnconfirmed` back to `Vacant` ONLY when the slot is in
    /// `StopUnconfirmed` (all holders exited) AND its generation matches
    /// `expected_generation`. Acquires the per-host-key `commit_fence` before
    /// `slots` so late `mark_stop_unconfirmed` calls cannot race with or
    /// overwrite confirmation. Returns `true` if cleared.
    pub fn confirm_unconfirmed_stop(
        &self,
        host_key: &ExclusiveHostKey,
        expected_generation: u64,
    ) -> bool {
        let cleared = {
            let fence = self.commit_fence_for(host_key);
            let _fence_guard = fence.lock().unwrap();
            let mut slots = self.slots.lock().unwrap();
            if let Some(entry) = slots.get_mut(host_key) {
                if matches!(
                    entry.state,
                    SlotState::StopUnconfirmed { generation, .. } if generation == expected_generation
                ) {
                    entry.state = SlotState::Vacant;
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        if cleared {
            self.slot_changed.notify_waiters();
        }
        cleared
    }

    /// Wait until `host_key` at `expected_generation` has no surviving
    /// `StandardPush` holders and transitions to `StopUnconfirmed`, then
    /// atomically confirm and clear it back to `Vacant`. Exits cleanly if
    /// `shutdown` fires or the slot has already been cleared/superseded.
    pub async fn wait_until_confirmable_and_confirm(
        &self,
        host_key: &ExclusiveHostKey,
        expected_generation: u64,
        shutdown: &tokio_util::sync::CancellationToken,
    ) -> bool {
        loop {
            let notified = self.slot_changed.notified();
            let fence = self.commit_fence_for(host_key);
            let outcome = {
                let _fence_guard = fence.lock().unwrap();
                let mut slots = self.slots.lock().unwrap();
                match slots.get_mut(host_key) {
                    Some(entry) => match &entry.state {
                        SlotState::StopUnconfirmed { generation, .. }
                            if *generation == expected_generation =>
                        {
                            entry.state = SlotState::Vacant;
                            Some(true)
                        }
                        SlotState::StandardPush {
                            generation,
                            holders,
                            unconfirmed_exits,
                            ..
                        } if *generation == expected_generation
                            && *holders > 0
                            && *unconfirmed_exits > 0 =>
                        {
                            None
                        }
                        _ => Some(false),
                    },
                    None => Some(false),
                }
            };
            match outcome {
                Some(cleared) => {
                    if cleared {
                        self.slot_changed.notify_waiters();
                    }
                    return cleared;
                }
                None => {
                    tokio::select! {
                        _ = shutdown.cancelled() => return false,
                        _ = notified => {}
                    }
                }
            }
        }
    }

    /// Automatically confirm any `StopUnconfirmed` StandardPush slot bound to
    /// `instance_key` once all stopping supervisors for `instance_key` have
    /// exited. Serializes via each matching slot's `commit_fence` before
    /// mutating `slots`. Returns the number of slots cleared.
    pub fn confirm_unconfirmed_stop_for_instance(&self, instance_key: &ServerInstanceKey) -> usize {
        let candidates: Vec<(ExclusiveHostKey, u64, Arc<Mutex<()>>)> = {
            let slots = self.slots.lock().unwrap();
            slots
                .iter()
                .filter_map(|(host_key, entry)| match &entry.state {
                    SlotState::StopUnconfirmed {
                        generation,
                        previous_mode: ExclusiveCollectorMode::StandardPush,
                        instance_key: Some(k),
                    } if k == instance_key => {
                        Some((host_key.clone(), *generation, entry.commit_fence.clone()))
                    }
                    _ => None,
                })
                .collect()
        };
        let mut cleared = 0usize;
        for (host_key, expected_gen, fence) in candidates {
            let _fence_guard = fence.lock().unwrap();
            let mut slots = self.slots.lock().unwrap();
            if let Some(entry) = slots.get_mut(&host_key) {
                let still_matches = matches!(
                    &entry.state,
                    SlotState::StopUnconfirmed {
                        generation,
                        previous_mode: ExclusiveCollectorMode::StandardPush,
                        instance_key: Some(k),
                    } if *generation == expected_gen && k == instance_key
                );
                if still_matches {
                    entry.state = SlotState::Vacant;
                    cleared += 1;
                }
            }
        }
        cleared
    }

    /// Inspect an unconfirmed stop entry for `host_key` (generation, mode,
    /// optional instance key) when all holders have exited.
    pub fn unconfirmed_stop_info(
        &self,
        host_key: &ExclusiveHostKey,
    ) -> Option<(u64, ExclusiveCollectorMode, Option<ServerInstanceKey>)> {
        let slots = self.slots.lock().unwrap();
        match &slots.get(host_key)?.state {
            SlotState::StopUnconfirmed {
                generation,
                previous_mode,
                instance_key,
            } => Some((*generation, *previous_mode, instance_key.clone())),
            _ => None,
        }
    }

    /// Return true when `host_key` is currently in `StopUnconfirmed` or has
    /// active `StandardPush` holders with unconfirmed exits.
    pub fn is_stop_unconfirmed(&self, host_key: &ExclusiveHostKey) -> bool {
        let slots = self.slots.lock().unwrap();
        slots.get(host_key).is_some_and(|e| {
            matches!(
                e.state,
                SlotState::StopUnconfirmed { .. }
                    | SlotState::StandardPush {
                        unconfirmed_exits: 1..,
                        ..
                    }
            )
        })
    }

    /// Return the last allocated generation (0 if never acquired).
    pub fn last_generation(&self, host_key: &ExclusiveHostKey) -> u64 {
        let slots = self.slots.lock().unwrap();
        slots
            .get(host_key)
            .map_or(0, |e| e.next_generation.saturating_sub(1))
    }

    /// Returns `Some((generation, instance_key))` ONLY when `host_key` is in
    /// `StandardPush` with `holders > 0 && unconfirmed_exits > 0` (waiting for
    /// surviving holder tasks to drop before transitioning to `StopUnconfirmed`).
    pub fn draining_push_holders_info(
        &self,
        host_key: &ExclusiveHostKey,
    ) -> Option<(u64, ServerInstanceKey)> {
        let slots = self.slots.lock().unwrap();
        match slots.get(host_key).map(|e| &e.state) {
            Some(SlotState::StandardPush {
                generation,
                instance_key,
                holders,
                unconfirmed_exits,
                ..
            }) if *holders > 0 && *unconfirmed_exits > 0 => {
                Some((*generation, instance_key.clone()))
            }
            _ => None,
        }
    }

    /// Secret-free diagnostic snapshot of all tracked exclusive slots.
    pub fn snapshot(&self) -> Vec<ExclusiveCoordinatorSlotSnapshot> {
        let slots = self.slots.lock().unwrap();
        let mut out: Vec<ExclusiveCoordinatorSlotSnapshot> = slots
            .iter()
            .map(|(key, entry)| match &entry.state {
                SlotState::Vacant => ExclusiveCoordinatorSlotSnapshot {
                    exclusive_host_key: key.clone(),
                    state: "vacant",
                    mode: None,
                    generation: entry.next_generation.saturating_sub(1),
                    active_holders: 0,
                    instance_short_id: None,
                },
                SlotState::LegacyCollect { generation, .. } => ExclusiveCoordinatorSlotSnapshot {
                    exclusive_host_key: key.clone(),
                    state: "active",
                    mode: Some(ExclusiveCollectorMode::LegacyCollect),
                    generation: *generation,
                    active_holders: 1,
                    instance_short_id: None,
                },
                SlotState::StandardPush {
                    generation,
                    instance_key,
                    holders,
                    unconfirmed_exits,
                    ..
                } => ExclusiveCoordinatorSlotSnapshot {
                    exclusive_host_key: key.clone(),
                    state: if *unconfirmed_exits > 0 {
                        "stop_unconfirmed"
                    } else {
                        "active"
                    },
                    mode: Some(ExclusiveCollectorMode::StandardPush),
                    generation: *generation,
                    active_holders: *holders,
                    instance_short_id: Some(instance_key.short_id()),
                },
                SlotState::StopUnconfirmed {
                    generation,
                    previous_mode,
                    instance_key,
                } => ExclusiveCoordinatorSlotSnapshot {
                    exclusive_host_key: key.clone(),
                    state: "stop_unconfirmed",
                    mode: Some(*previous_mode),
                    generation: *generation,
                    active_holders: 0,
                    instance_short_id: instance_key.as_ref().map(ServerInstanceKey::short_id),
                },
            })
            .collect();
        out.sort_by(|a, b| a.exclusive_host_key.cmp(&b.exclusive_host_key));
        out
    }

    fn release_legacy_collect_inner(&self, host_key: &ExclusiveHostKey, generation: u64) {
        let fence = self.commit_fence_for(host_key);
        let _fence_guard = fence.lock().unwrap();
        let mut slots = self.slots.lock().unwrap();
        if let Some(entry) = slots.get_mut(host_key) {
            if matches!(
                entry.state,
                SlotState::LegacyCollect { generation: g, .. } if g == generation
            ) {
                entry.state = SlotState::Vacant;
            }
        }
    }

    fn release_standard_push_inner(
        &self,
        host_key: &ExclusiveHostKey,
        generation: u64,
        stop_confirmed: bool,
    ) -> bool {
        let (became_vacant, transitioned_to_terminal) = {
            let fence = self.commit_fence_for(host_key);
            let _fence_guard = fence.lock().unwrap();
            let mut slots = self.slots.lock().unwrap();
            let Some(entry) = slots.get_mut(host_key) else {
                return false;
            };
            match &mut entry.state {
                SlotState::StandardPush {
                    generation: g,
                    lease_token,
                    instance_key,
                    holders,
                    unconfirmed_exits,
                } if *g == generation => {
                    if !stop_confirmed {
                        *lease_token = Uuid::new_v4().simple().to_string();
                        *unconfirmed_exits = unconfirmed_exits.saturating_add(1);
                    }
                    *holders = holders.saturating_sub(1);
                    if *holders > 0 {
                        (false, false)
                    } else if *unconfirmed_exits == 0 && stop_confirmed {
                        entry.state = SlotState::Vacant;
                        (true, true)
                    } else {
                        let saved_key = instance_key.clone();
                        entry.state = SlotState::StopUnconfirmed {
                            generation,
                            previous_mode: ExclusiveCollectorMode::StandardPush,
                            instance_key: Some(saved_key),
                        };
                        (false, true)
                    }
                }
                _ => (false, false),
            }
        };
        if transitioned_to_terminal {
            self.slot_changed.notify_waiters();
        }
        became_vacant
    }
}

/// Lease guard held by an active legacy Resolve/Collect `ActiveSourceHost`.
pub struct ExclusiveCollectLeaseGuard {
    coordinator: ExclusiveCollectorCoordinator,
    host_key: ExclusiveHostKey,
    generation: u64,
    lease_token: String,
    settled: bool,
}

impl ExclusiveCollectLeaseGuard {
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn lease_token(&self) -> &str {
        &self.lease_token
    }

    /// Release exclusive ownership after confirming the legacy connection stopped.
    pub fn release_confirmed(mut self) {
        self.settled = true;
        self.coordinator
            .release_legacy_collect_inner(&self.host_key, self.generation);
    }

    /// Transition the shared slot into `StopUnconfirmed` when stop confirmation failed.
    pub fn mark_stop_unconfirmed(mut self) {
        self.settled = true;
        self.coordinator.mark_stop_unconfirmed(
            &self.host_key,
            self.generation,
            ExclusiveCollectorMode::LegacyCollect,
            None,
        );
    }
}

impl Drop for ExclusiveCollectLeaseGuard {
    fn drop(&mut self) {
        if !self.settled {
            // Fail closed: an unsettled drop (e.g. task cancellation or unwind
            // before stop confirmation completes) MUST NOT release the slot as
            // Vacant; mark StopUnconfirmed so no second collector can start.
            self.coordinator.mark_stop_unconfirmed(
                &self.host_key,
                self.generation,
                ExclusiveCollectorMode::LegacyCollect,
                None,
            );
        }
    }
}

/// Lease guard held by one active standard Push subscription worker on a
/// verified exclusive source.
pub struct ExclusivePushLeaseGuard {
    coordinator: ExclusiveCollectorCoordinator,
    host_key: ExclusiveHostKey,
    instance_key: ServerInstanceKey,
    commit_fence: Arc<Mutex<()>>,
    generation: u64,
    lease_token: String,
    settled: bool,
}

impl ExclusivePushLeaseGuard {
    pub fn exclusive_host_key(&self) -> &ExclusiveHostKey {
        &self.host_key
    }

    pub fn instance_key(&self) -> &ServerInstanceKey {
        &self.instance_key
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn lease_token(&self) -> &str {
        &self.lease_token
    }

    pub fn fence(&self) -> ExclusiveLeaseFence {
        ExclusiveLeaseFence {
            coordinator: self.coordinator.clone(),
            host_key: self.host_key.clone(),
            commit_fence: self.commit_fence.clone(),
            generation: self.generation,
            lease_token: self.lease_token.clone(),
        }
    }

    /// Fence this generation immediately so late callbacks cannot commit while
    /// the stream/instance is tearing down.
    pub fn fence_now(&self) {
        self.coordinator
            .fence_active_lease(&self.host_key, self.generation);
    }

    /// Release this binding's hold on the exclusive Push lease. Returns `true`
    /// when the last holder exited and the slot became `Vacant`.
    pub fn release_confirmed(mut self) -> bool {
        self.settled = true;
        self.coordinator
            .release_standard_push_inner(&self.host_key, self.generation, true)
    }

    /// Transition the slot to `StopUnconfirmed` (or increment unconfirmed exits
    /// while peers remain) when instance teardown could not be confirmed.
    pub fn mark_stop_unconfirmed(mut self) {
        self.settled = true;
        self.coordinator
            .release_standard_push_inner(&self.host_key, self.generation, false);
    }
}

impl Drop for ExclusivePushLeaseGuard {
    fn drop(&mut self) {
        if !self.settled {
            // Fail closed: an unsettled drop MUST NOT claim stop_confirmed=true.
            self.coordinator
                .release_standard_push_inner(&self.host_key, self.generation, false);
        }
    }
}

/// Guard holding the per-host-key commit fence across a SQLite inbox commit so
/// `fence_active_lease` / release / `mark_stop_unconfirmed` cannot interleave
/// between liveness verification and SQLite transaction commit.
pub struct ExclusiveLeaseCommitGuard<'a> {
    _guard: MutexGuard<'a, ()>,
}

/// Cloneable fence passed into `StreamFence` to reject late commits from
/// superseded, rotated, revoked, or stopped exclusive Push generations.
#[derive(Clone)]
pub struct ExclusiveLeaseFence {
    coordinator: ExclusiveCollectorCoordinator,
    host_key: ExclusiveHostKey,
    commit_fence: Arc<Mutex<()>>,
    generation: u64,
    lease_token: String,
}

impl ExclusiveLeaseFence {
    pub fn is_live(&self) -> bool {
        self.coordinator
            .is_lease_live(&self.host_key, self.generation, &self.lease_token)
    }

    /// Acquire the per-host-key commit fence and verify liveness atomically.
    /// Hold the returned guard across the inbox SQLite commit transaction.
    pub fn lock_live(&self) -> Option<ExclusiveLeaseCommitGuard<'_>> {
        let guard = self.commit_fence.lock().unwrap();
        let slots = self.coordinator.slots.lock().unwrap();
        let live = ExclusiveCollectorCoordinator::is_lease_live_locked(
            &slots,
            &self.host_key,
            self.generation,
            &self.lease_token,
        );
        drop(slots);
        live.then_some(ExclusiveLeaseCommitGuard { _guard: guard })
    }

    pub fn exclusive_host_key(&self) -> &ExclusiveHostKey {
        &self.host_key
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests;
