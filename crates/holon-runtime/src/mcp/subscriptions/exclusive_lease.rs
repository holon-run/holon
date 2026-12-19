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
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use thiserror::Error;
use uuid::Uuid;

/// Explicit opt-in policy gating standard Push admission for known exclusive
/// sources. Defaults to denying all known exclusive sources (`#5619`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExclusivePushAdmissionPolicy {
    pub allow_telegram: bool,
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
    },
    StopUnconfirmed {
        generation: u64,
        previous_mode: ExclusiveCollectorMode,
    },
}

struct SlotEntry {
    next_generation: u64,
    state: SlotState,
}

impl SlotEntry {
    fn new() -> Self {
        Self {
            next_generation: 1,
            state: SlotState::Vacant,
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
}

impl ExclusiveCollectorCoordinator {
    pub fn new() -> Self {
        Self::default()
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
    /// Sharing is permitted ONLY when the active holder is `StandardPush` AND
    /// its `#5582` [`ServerInstanceKey`] is identical. Any other active mode,
    /// different security boundary, or unconfirmed prior stop fails closed.
    pub fn acquire_standard_push(
        &self,
        host_key: &ExclusiveHostKey,
        instance_key: &ServerInstanceKey,
    ) -> Result<ExclusivePushLeaseGuard, ExclusiveLeaseError> {
        let mut slots = self.slots.lock().unwrap();
        let entry = slots.entry(host_key.clone()).or_insert_with(SlotEntry::new);
        match &mut entry.state {
            SlotState::Vacant => {
                let (generation, lease_token) = entry.allocate_generation();
                entry.state = SlotState::StandardPush {
                    generation,
                    lease_token: lease_token.clone(),
                    instance_key: instance_key.clone(),
                    holders: 1,
                };
                Ok(ExclusivePushLeaseGuard {
                    coordinator: self.clone(),
                    host_key: host_key.clone(),
                    generation,
                    lease_token,
                    settled: false,
                })
            }
            SlotState::StandardPush {
                generation,
                lease_token,
                instance_key: active_key,
                holders,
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
        let Some(entry) = slots.get(host_key) else {
            return false;
        };
        match &entry.state {
            SlotState::LegacyCollect {
                generation: active_gen,
                lease_token: active_token,
            }
            | SlotState::StandardPush {
                generation: active_gen,
                lease_token: active_token,
                ..
            } => *active_gen == generation && active_token == lease_token,
            SlotState::Vacant | SlotState::StopUnconfirmed { .. } => false,
        }
    }

    /// Immediately fence the active generation's lease token so any late
    /// in-flight callbacks for `expected_generation` are rejected before commit,
    /// without releasing exclusive ownership until stop is confirmed.
    pub fn fence_active_lease(&self, host_key: &ExclusiveHostKey, expected_generation: u64) {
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

    /// Mark an exclusive host key as `StopUnconfirmed`, refusing any new
    /// collector until [`Self::confirm_unconfirmed_stop`] is called.
    pub fn mark_stop_unconfirmed(
        &self,
        host_key: &ExclusiveHostKey,
        generation: u64,
        previous_mode: ExclusiveCollectorMode,
    ) {
        let mut slots = self.slots.lock().unwrap();
        let entry = slots.entry(host_key.clone()).or_insert_with(SlotEntry::new);
        if entry.next_generation <= generation {
            entry.next_generation = generation.saturating_add(1);
        }
        entry.state = SlotState::StopUnconfirmed {
            generation,
            previous_mode,
        };
    }

    /// Clear `StopUnconfirmed` back to `Vacant` after an asynchronous stop
    /// task finally confirms the prior collector exited.
    pub fn confirm_unconfirmed_stop(&self, host_key: &ExclusiveHostKey) {
        let mut slots = self.slots.lock().unwrap();
        if let Some(entry) = slots.get_mut(host_key) {
            if matches!(entry.state, SlotState::StopUnconfirmed { .. }) {
                entry.state = SlotState::Vacant;
            }
        }
    }

    /// Return true when `host_key` is currently in `StopUnconfirmed`.
    pub fn is_stop_unconfirmed(&self, host_key: &ExclusiveHostKey) -> bool {
        let slots = self.slots.lock().unwrap();
        slots
            .get(host_key)
            .is_some_and(|e| matches!(e.state, SlotState::StopUnconfirmed { .. }))
    }

    /// Return the last allocated generation (0 if never acquired).
    pub fn last_generation(&self, host_key: &ExclusiveHostKey) -> u64 {
        let slots = self.slots.lock().unwrap();
        slots
            .get(host_key)
            .map_or(0, |e| e.next_generation.saturating_sub(1))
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
                    ..
                } => ExclusiveCoordinatorSlotSnapshot {
                    exclusive_host_key: key.clone(),
                    state: "active",
                    mode: Some(ExclusiveCollectorMode::StandardPush),
                    generation: *generation,
                    active_holders: *holders,
                    instance_short_id: Some(instance_key.short_id()),
                },
                SlotState::StopUnconfirmed {
                    generation,
                    previous_mode,
                } => ExclusiveCoordinatorSlotSnapshot {
                    exclusive_host_key: key.clone(),
                    state: "stop_unconfirmed",
                    mode: Some(*previous_mode),
                    generation: *generation,
                    active_holders: 0,
                    instance_short_id: None,
                },
            })
            .collect();
        out.sort_by(|a, b| a.exclusive_host_key.cmp(&b.exclusive_host_key));
        out
    }

    fn release_legacy_collect_inner(&self, host_key: &ExclusiveHostKey, generation: u64) {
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
        let mut slots = self.slots.lock().unwrap();
        let Some(entry) = slots.get_mut(host_key) else {
            return false;
        };
        let became_vacant = match &mut entry.state {
            SlotState::StandardPush {
                generation: g,
                holders,
                ..
            } if *g == generation => {
                if *holders > 1 {
                    *holders -= 1;
                    if !stop_confirmed {
                        entry.state = SlotState::StopUnconfirmed {
                            generation,
                            previous_mode: ExclusiveCollectorMode::StandardPush,
                        };
                    }
                    false
                } else if stop_confirmed {
                    entry.state = SlotState::Vacant;
                    true
                } else {
                    entry.state = SlotState::StopUnconfirmed {
                        generation,
                        previous_mode: ExclusiveCollectorMode::StandardPush,
                    };
                    false
                }
            }
            _ => false,
        };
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
        );
    }
}

impl Drop for ExclusiveCollectLeaseGuard {
    fn drop(&mut self) {
        if !self.settled {
            self.coordinator
                .release_legacy_collect_inner(&self.host_key, self.generation);
        }
    }
}

/// Lease guard held by one active standard Push subscription worker on a
/// verified exclusive source.
pub struct ExclusivePushLeaseGuard {
    coordinator: ExclusiveCollectorCoordinator,
    host_key: ExclusiveHostKey,
    generation: u64,
    lease_token: String,
    settled: bool,
}

impl ExclusivePushLeaseGuard {
    pub fn exclusive_host_key(&self) -> &ExclusiveHostKey {
        &self.host_key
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

    /// Transition the slot to `StopUnconfirmed` when instance teardown could
    /// not be confirmed.
    pub fn mark_stop_unconfirmed(mut self) {
        self.settled = true;
        self.coordinator
            .release_standard_push_inner(&self.host_key, self.generation, false);
    }
}

impl Drop for ExclusivePushLeaseGuard {
    fn drop(&mut self) {
        if !self.settled {
            self.coordinator
                .release_standard_push_inner(&self.host_key, self.generation, true);
        }
    }
}

/// Cloneable fence passed into `StreamFence` to reject late commits from
/// superseded, rotated, revoked, or stopped exclusive Push generations.
#[derive(Clone)]
pub struct ExclusiveLeaseFence {
    coordinator: ExclusiveCollectorCoordinator,
    host_key: ExclusiveHostKey,
    generation: u64,
    lease_token: String,
}

impl ExclusiveLeaseFence {
    pub fn is_live(&self) -> bool {
        self.coordinator
            .is_lease_live(&self.host_key, self.generation, &self.lease_token)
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
