//! Shared read-only Git inspection cache for `workspace_state` display reads (#5981).
//!
//! Safety boundaries:
//! - Read-only display surface only (`GetWorkspaceState`, `holon workspace status`,
//!   `GET /api/control/agents/{agent_id}/workspace/state`). Destructive cleanup,
//!   handoff, reconciliation, and execution admission never consult this cache.
//! - Every cache slot is fenced by a monotonic epoch bumped on `refresh = true`
//!   and on workspace/worktree mutations. Callers after a refresh or mutation
//!   never join an older pre-bump singleflight fetch, and late-completing older
//!   fetches cannot overwrite newer results or clear newer in-flight slots.
//! - Failed fetches are never cached and never fall back to returning stale old
//!   cached values.
//! - Dropping/cancelling a singleflight leader cleans up its `in_flight` slot via
//!   an RAII drop guard so waiting followers and subsequent callers can retry
//!   immediately.
//! - All three cache tables enforce strict entry-count bounds.

use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use tokio::sync::{watch, OwnedSemaphorePermit, Semaphore};

use super::workspace_control::GitWorktreeRecord;

pub(crate) const DISPLAY_GIT_CACHE_TTL: Duration = Duration::from_secs(15);
pub(crate) const DISPLAY_GIT_COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const MAX_CONCURRENT_WORKTREE_INSPECTIONS: usize = 8;

const DEFAULT_MAX_WORKSPACE_INVENTORIES: usize = 256;
const DEFAULT_MAX_COMMON_DIR_MARKERS: usize = 256;
const DEFAULT_MAX_WORKTREE_STATUSES: usize = 1024;

pub(crate) type WorktreeMarkerTable = HashMap<String, (PathBuf, Option<PathBuf>)>;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct WorkspaceInventoryKey {
    pub workspace_id: String,
    pub workspace_anchor: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct WorktreeStatusKey {
    pub workspace_id: String,
    pub execution_root_id: String,
    pub filesystem_path: PathBuf,
    pub generation_token: String,
    pub head_commit: Option<String>,
    pub branch_ref: Option<String>,
    pub detached: bool,
    pub locked: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CachedWorktreeStatus {
    pub changed_files: Vec<String>,
    pub inspected_at: DateTime<Utc>,
}

#[derive(Clone)]
struct CachedValue<V> {
    epoch: u64,
    cached_at: Instant,
    value: V,
}

struct InFlightEntry<V> {
    flight_id: u64,
    epoch: u64,
    rx: watch::Receiver<Option<std::result::Result<V, String>>>,
    #[cfg(test)]
    joined_followers: Arc<std::sync::atomic::AtomicUsize>,
}

struct KeySlot<V> {
    epoch: u64,
    cached: Option<CachedValue<V>>,
    in_flight: Option<InFlightEntry<V>>,
}

impl<V> Default for KeySlot<V> {
    fn default() -> Self {
        Self {
            epoch: 0,
            cached: None,
            in_flight: None,
        }
    }
}

struct CacheTableState<K, V> {
    global_epoch: u64,
    next_flight_id: u64,
    entries: HashMap<K, KeySlot<V>>,
}

impl<K, V> Default for CacheTableState<K, V> {
    fn default() -> Self {
        Self {
            global_epoch: 0,
            next_flight_id: 0,
            entries: HashMap::new(),
        }
    }
}

struct ScopedTtlSingleflightCache<K, V> {
    ttl: Duration,
    max_entries: usize,
    state: Mutex<CacheTableState<K, V>>,
}

enum LookupAction<V> {
    Hit(V),
    Join(watch::Receiver<Option<std::result::Result<V, String>>>),
    Lead {
        flight_id: u64,
        epoch: u64,
        tx: watch::Sender<Option<std::result::Result<V, String>>>,
    },
}

struct LeaderDropGuard<'a, K: Eq + Hash + Clone, V: Clone> {
    cache: &'a ScopedTtlSingleflightCache<K, V>,
    key: Option<K>,
    flight_id: u64,
}

impl<K: Eq + Hash + Clone, V: Clone> Drop for LeaderDropGuard<'_, K, V> {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            self.cache.abort_flight(&key, self.flight_id);
        }
    }
}

impl<K: Eq + Hash + Clone, V: Clone> ScopedTtlSingleflightCache<K, V> {
    fn new(ttl: Duration, max_entries: usize) -> Self {
        Self {
            ttl,
            max_entries: max_entries.max(1),
            state: Mutex::new(CacheTableState::default()),
        }
    }

    fn invalidate_all(&self) {
        let mut guard = self
            .state
            .lock()
            .expect("workspace git cache mutex poisoned");
        guard.global_epoch = guard
            .global_epoch
            .checked_add(1)
            .expect("workspace git cache global_epoch overflow");
        let global_epoch = guard.global_epoch;
        for slot in guard.entries.values_mut() {
            slot.epoch = slot.epoch.max(global_epoch);
            slot.cached = None;
            slot.in_flight = None;
        }
        guard.entries.clear();
    }

    fn invalidate_where(&self, mut predicate: impl FnMut(&K) -> bool) {
        let mut guard = self
            .state
            .lock()
            .expect("workspace git cache mutex poisoned");
        let global_epoch = guard.global_epoch;
        for (key, slot) in guard.entries.iter_mut() {
            if predicate(key) {
                slot.epoch = slot
                    .epoch
                    .max(global_epoch)
                    .checked_add(1)
                    .expect("workspace git cache slot epoch overflow");
                slot.cached = None;
                slot.in_flight = None;
            }
        }
    }

    fn ensure_capacity_locked(&self, guard: &mut CacheTableState<K, V>, incoming_key: &K) {
        if guard.entries.contains_key(incoming_key) || guard.entries.len() < self.max_entries {
            return;
        }
        let now = Instant::now();
        let ttl = self.ttl;
        let global_epoch = guard.global_epoch;
        guard.entries.retain(|_, slot| {
            if slot.in_flight.is_some() {
                return true;
            }
            let effective_epoch = slot.epoch.max(global_epoch);
            slot.cached.as_ref().is_some_and(|cached| {
                cached.epoch == effective_epoch
                    && now.saturating_duration_since(cached.cached_at) < ttl
            })
        });
        while guard.entries.len() >= self.max_entries {
            // Prefer evicting idle slots (no active singleflight); fall back to oldest overall.
            let idle_victim = guard
                .entries
                .iter()
                .filter(|(_, slot)| slot.in_flight.is_none())
                .min_by_key(|(_, slot)| slot.cached.as_ref().map(|c| c.cached_at))
                .map(|(k, _)| k.clone());
            let victim = idle_victim.or_else(|| {
                guard
                    .entries
                    .iter()
                    .min_by_key(|(_, slot)| slot.cached.as_ref().map(|c| c.cached_at))
                    .map(|(k, _)| k.clone())
            });
            let Some(victim_key) = victim else {
                break;
            };
            guard.entries.remove(&victim_key);
        }
    }

    fn prepare_lookup(&self, key: &K, refresh: bool) -> LookupAction<V> {
        let mut guard = self
            .state
            .lock()
            .expect("workspace git cache mutex poisoned");
        self.ensure_capacity_locked(&mut guard, key);
        let global_epoch = guard.global_epoch;
        guard.next_flight_id = guard
            .next_flight_id
            .checked_add(1)
            .expect("workspace git cache flight_id overflow");
        let next_flight_id = guard.next_flight_id;
        let slot = guard.entries.entry(key.clone()).or_default();

        if refresh {
            slot.epoch = slot
                .epoch
                .max(global_epoch)
                .checked_add(1)
                .expect("workspace git cache slot epoch overflow");
            slot.cached = None;
            slot.in_flight = None;
            let epoch = slot.epoch;
            let (tx, rx) = watch::channel(None);
            slot.in_flight = Some(InFlightEntry {
                flight_id: next_flight_id,
                epoch,
                rx,
                #[cfg(test)]
                joined_followers: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            });
            return LookupAction::Lead {
                flight_id: next_flight_id,
                epoch,
                tx,
            };
        }

        let current_epoch = slot.epoch.max(global_epoch);
        slot.epoch = current_epoch;
        let now = Instant::now();
        if let Some(cached) = slot.cached.as_ref() {
            if cached.epoch == current_epoch
                && now.saturating_duration_since(cached.cached_at) < self.ttl
            {
                return LookupAction::Hit(cached.value.clone());
            }
            slot.cached = None;
        }

        if let Some(in_flight) = slot.in_flight.as_ref() {
            if in_flight.epoch == current_epoch {
                #[cfg(test)]
                in_flight
                    .joined_followers
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                return LookupAction::Join(in_flight.rx.clone());
            }
            slot.in_flight = None;
        }

        let (tx, rx) = watch::channel(None);
        slot.in_flight = Some(InFlightEntry {
            flight_id: next_flight_id,
            epoch: current_epoch,
            rx,
            #[cfg(test)]
            joined_followers: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        });
        LookupAction::Lead {
            flight_id: next_flight_id,
            epoch: current_epoch,
            tx,
        }
    }

    fn abort_flight(&self, key: &K, flight_id: u64) {
        let mut guard = self
            .state
            .lock()
            .expect("workspace git cache mutex poisoned");
        let should_remove = if let Some(slot) = guard.entries.get_mut(key) {
            if slot
                .in_flight
                .as_ref()
                .is_some_and(|flight| flight.flight_id == flight_id)
            {
                slot.in_flight = None;
            }
            slot.in_flight.is_none() && slot.cached.is_none() && slot.epoch <= guard.global_epoch
        } else {
            false
        };
        if should_remove {
            guard.entries.remove(key);
        }
    }

    fn complete_flight(
        &self,
        key: &K,
        flight_id: u64,
        epoch: u64,
        result: &std::result::Result<V, String>,
    ) {
        let mut guard = self
            .state
            .lock()
            .expect("workspace git cache mutex poisoned");
        let global_epoch = guard.global_epoch;
        let Some(slot) = guard.entries.get_mut(key) else {
            return;
        };
        let current_epoch = slot.epoch.max(global_epoch);
        slot.epoch = current_epoch;
        if !slot
            .in_flight
            .as_ref()
            .is_some_and(|flight| flight.flight_id == flight_id)
        {
            return;
        }
        slot.in_flight = None;
        // Write back only when this flight is still the active in-flight owner of an
        // un-evicted slot in the current epoch. Evicted, invalidated, or superseded
        // flights skip cache writeback while still notifying their original waiters.
        if current_epoch == epoch {
            match result {
                Ok(value) => {
                    slot.cached = Some(CachedValue {
                        epoch,
                        cached_at: Instant::now(),
                        value: value.clone(),
                    });
                }
                Err(_) => {
                    slot.cached = None;
                }
            }
        }
    }

    async fn get_or_try_load<F, Fut>(
        &self,
        key: K,
        mut refresh: bool,
        mut load: F,
    ) -> std::result::Result<(V, bool), String>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = std::result::Result<V, String>>,
    {
        loop {
            match self.prepare_lookup(&key, refresh) {
                LookupAction::Hit(value) => return Ok((value, true)),
                LookupAction::Join(mut rx) => {
                    // Wait for the leader to publish `Some(result)`. If the leader
                    // future was cancelled/dropped without completing, `changed()`
                    // returns `Err` and we loop around to retry as a new leader.
                    loop {
                        if let Some(result) = rx.borrow_and_update().clone() {
                            return result.map(|value| (value, true));
                        }
                        if rx.changed().await.is_err() {
                            if let Some(result) = rx.borrow().clone() {
                                return result.map(|value| (value, true));
                            }
                            refresh = false;
                            break;
                        }
                    }
                }
                LookupAction::Lead {
                    flight_id,
                    epoch,
                    tx,
                } => {
                    let mut drop_guard = LeaderDropGuard {
                        cache: self,
                        key: Some(key.clone()),
                        flight_id,
                    };
                    let result = load().await;
                    drop_guard.key = None;
                    self.complete_flight(&key, flight_id, epoch, &result);
                    let _ = tx.send(Some(result.clone()));
                    return result.map(|value| (value, false));
                }
            }
        }
    }

    #[cfg(test)]
    fn entry_count(&self) -> usize {
        self.state
            .lock()
            .expect("workspace git cache mutex poisoned")
            .entries
            .len()
    }
}

/// Host-shared, short-TTL, epoch-fenced read-only Git inspection cache for
/// `workspace_state` display reads (#5981).
pub struct WorkspaceStateGitCache {
    inspection_semaphore: Arc<Semaphore>,
    inventories:
        ScopedTtlSingleflightCache<WorkspaceInventoryKey, Arc<HashMap<PathBuf, GitWorktreeRecord>>>,
    common_dir_markers: ScopedTtlSingleflightCache<PathBuf, Arc<WorktreeMarkerTable>>,
    statuses: ScopedTtlSingleflightCache<WorktreeStatusKey, CachedWorktreeStatus>,
}

impl Default for WorkspaceStateGitCache {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkspaceStateGitCache {
    pub fn new() -> Self {
        Self::with_limits(
            DISPLAY_GIT_CACHE_TTL,
            DEFAULT_MAX_WORKSPACE_INVENTORIES,
            DEFAULT_MAX_COMMON_DIR_MARKERS,
            DEFAULT_MAX_WORKTREE_STATUSES,
            MAX_CONCURRENT_WORKTREE_INSPECTIONS,
        )
    }

    pub(crate) fn with_limits(
        ttl: Duration,
        max_inventories: usize,
        max_common_dirs: usize,
        max_statuses: usize,
        max_concurrency: usize,
    ) -> Self {
        Self {
            inspection_semaphore: Arc::new(Semaphore::new(max_concurrency.max(1))),
            inventories: ScopedTtlSingleflightCache::new(ttl, max_inventories),
            common_dir_markers: ScopedTtlSingleflightCache::new(ttl, max_common_dirs),
            statuses: ScopedTtlSingleflightCache::new(ttl, max_statuses),
        }
    }

    pub(crate) async fn acquire_inspection_permit(&self) -> OwnedSemaphorePermit {
        self.inspection_semaphore
            .clone()
            .acquire_owned()
            .await
            .expect("workspace state git inspection semaphore is never closed")
    }

    pub(crate) async fn get_or_load_inventory<F, Fut>(
        &self,
        key: WorkspaceInventoryKey,
        refresh: bool,
        load: F,
    ) -> std::result::Result<(Arc<HashMap<PathBuf, GitWorktreeRecord>>, bool), String>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = std::result::Result<Arc<HashMap<PathBuf, GitWorktreeRecord>>, String>>,
    {
        self.inventories.get_or_try_load(key, refresh, load).await
    }

    pub(crate) async fn get_or_load_common_dir_markers<F, Fut>(
        &self,
        common_dir: PathBuf,
        refresh: bool,
        load: F,
    ) -> std::result::Result<(Arc<WorktreeMarkerTable>, bool), String>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = std::result::Result<Arc<WorktreeMarkerTable>, String>>,
    {
        self.common_dir_markers
            .get_or_try_load(common_dir, refresh, load)
            .await
    }

    pub(crate) async fn get_or_load_worktree_status<F, Fut>(
        &self,
        key: WorktreeStatusKey,
        refresh: bool,
        load: F,
    ) -> std::result::Result<(CachedWorktreeStatus, bool), String>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = std::result::Result<CachedWorktreeStatus, String>>,
    {
        // Defensive guard: legacy roots without a proven generation token must
        // never reuse cached `git status` across requests.
        if key.generation_token.trim().is_empty() {
            let mut load = load;
            return load().await.map(|status| (status, false));
        }
        self.statuses.get_or_try_load(key, refresh, load).await
    }

    pub fn invalidate_all(&self) {
        self.inventories.invalidate_all();
        self.common_dir_markers.invalidate_all();
        self.statuses.invalidate_all();
    }

    pub fn invalidate_workspace(&self, workspace_id: &str) {
        self.inventories
            .invalidate_where(|key| key.workspace_id == workspace_id);
        self.statuses
            .invalidate_where(|key| key.workspace_id == workspace_id);
        self.common_dir_markers.invalidate_all();
    }

    pub fn invalidate_common_dir(&self, common_dir: &Path) {
        self.common_dir_markers
            .invalidate_where(|key| key.as_path() == common_dir);
    }

    pub fn invalidate_execution_root(&self, execution_root_id: &str) {
        self.statuses
            .invalidate_where(|key| key.execution_root_id == execution_root_id);
        self.common_dir_markers.invalidate_all();
    }
}

#[cfg(all(test, holon_lib_test_shard = "a"))]
#[path = "workspace_git_cache_tests.rs"]
mod tests;
