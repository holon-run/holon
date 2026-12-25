use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, RwLock as StdRwLock};

use anyhow::{anyhow, Result};
use arc_swap::ArcSwap;

#[cfg(holon_lib_test_shard = "c")]
#[cfg(test)]
#[path = "host_registry/model_catalog_tests.rs"]
mod model_catalog_tests;

use crate::{
    config::{AppConfig, RuntimeModelCatalog},
    ids,
    runtime::workspace::{
        canonicalize_with_ancestor, normalize_or_raw, WorkspaceExecutionObservation,
        WorkspaceExecutionState,
    },
    runtime_db::{agent_relations::independent_creation_records, RuntimeDb},
    storage::AppStorage,
    system::WorkspaceAccessMode,
    types::{
        agent_home_workspace_id, AgentCanonicalDurability, AgentIdentityRecord, ExecutionRootEntry,
        WorkspaceEntry, WorkspaceOccupancyRecord,
    },
};

#[derive(Clone)]
pub(crate) struct RuntimeRegistry {
    inner: Arc<RuntimeRegistryInner>,
}

/// Identifies a real checkout (by `execution_root_id` and/or filesystem paths,
/// including symlink aliases) for serializing destructive cleanup against
/// selection, task handoff, execution admission, and recovery.
#[derive(Debug, Clone, Default)]
pub(crate) struct CheckoutFenceTarget {
    pub execution_root_id: Option<String>,
    pub paths: Vec<PathBuf>,
}

impl CheckoutFenceTarget {
    pub(crate) fn from_root_id(execution_root_id: impl Into<String>) -> Self {
        Self {
            execution_root_id: Some(execution_root_id.into()),
            paths: Vec::new(),
        }
    }

    pub(crate) fn from_root_id_and_path(
        execution_root_id: impl Into<String>,
        path: impl Into<PathBuf>,
    ) -> Self {
        Self {
            execution_root_id: Some(execution_root_id.into()),
            paths: vec![path.into()],
        }
    }

    pub(crate) fn from_root_entry(root: &ExecutionRootEntry) -> Self {
        Self::from_root_id_and_path(&root.execution_root_id, &root.filesystem_path)
    }

    pub(crate) fn with_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.paths.push(path.into());
        self
    }
}

#[derive(Debug, Clone)]
struct CheckoutFenceKeys {
    root_ids: HashSet<String>,
    paths: Vec<PathBuf>,
}

impl CheckoutFenceKeys {
    fn cleanup_overlaps_cleanup(&self, other: &Self) -> bool {
        if self.root_ids.iter().any(|id| other.root_ids.contains(id)) {
            return true;
        }
        self.paths.iter().any(|left| {
            other
                .paths
                .iter()
                .any(|right| left == right || left.starts_with(right) || right.starts_with(left))
        })
    }

    fn admission_overlaps_cleanup(&self, cleanup: &Self) -> bool {
        if self.root_ids.iter().any(|id| cleanup.root_ids.contains(id)) {
            return true;
        }
        self.paths.iter().any(|admission_path| {
            cleanup.paths.iter().any(|cleanup_path| {
                admission_path == cleanup_path || admission_path.starts_with(cleanup_path)
            })
        })
    }
}

#[derive(Default)]
struct CheckoutFenceState {
    next_id: u64,
    cleanup_leases: HashMap<u64, CheckoutFenceKeys>,
    active_admissions: HashMap<u64, CheckoutFenceKeys>,
    live_executions: HashMap<String, WorkspaceExecutionObservation>,
}

impl CheckoutFenceState {
    fn allocate_id(&mut self) -> u64 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.next_id
    }

    fn has_overlapping_cleanup(&self, keys: &CheckoutFenceKeys, is_cleanup: bool) -> bool {
        self.cleanup_leases.values().any(|active| {
            if is_cleanup {
                keys.cleanup_overlaps_cleanup(active)
            } else {
                keys.admission_overlaps_cleanup(active)
            }
        })
    }

    fn has_overlapping_admission(&self, cleanup_keys: &CheckoutFenceKeys) -> bool {
        self.active_admissions
            .values()
            .any(|admission| admission.admission_overlaps_cleanup(cleanup_keys))
    }

    fn live_executions_snapshot(&self) -> Vec<WorkspaceExecutionObservation> {
        self.live_executions.values().cloned().collect()
    }
}

pub(crate) struct WorkspaceCleanupLeaseGuard {
    registry: RuntimeRegistry,
    lease_id: u64,
    execution_root_id: String,
}

impl WorkspaceCleanupLeaseGuard {
    pub(crate) fn execution_root_id(&self) -> &str {
        &self.execution_root_id
    }
}

impl Drop for WorkspaceCleanupLeaseGuard {
    fn drop(&mut self) {
        self.registry.release_workspace_cleanup_lease(self.lease_id);
    }
}

/// Short non-exclusive guard held by checkout selection, execution admission,
/// and recovery critical sections so destructive cleanup cannot race past a
/// concurrent admission before its durable/live reference is visible.
/// Ordinary concurrent users do not exclude each other.
pub(crate) struct CheckoutAdmissionGuard {
    registry: RuntimeRegistry,
    admission_id: u64,
}

impl Drop for CheckoutAdmissionGuard {
    fn drop(&mut self) {
        self.registry.release_checkout_admission(self.admission_id);
    }
}

/// Live execution guard registered in `RuntimeRegistry` under the per-checkout
/// fence. Preserves protection across root switches and cancellation; an
/// execution marked `ExitUnknown` remains registered after the last clone drops
/// until exit is explicitly confirmed.
#[derive(Clone)]
pub(crate) struct CheckoutExecutionGuard {
    inner: Arc<CheckoutExecutionGuardInner>,
}

struct CheckoutExecutionGuardInner {
    registry: RuntimeRegistry,
    execution_id: String,
}

impl std::fmt::Debug for CheckoutExecutionGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CheckoutExecutionGuard")
            .field("execution_id", &self.inner.execution_id)
            .finish()
    }
}

impl CheckoutExecutionGuard {
    #[allow(dead_code)]
    pub(crate) fn execution_id(&self) -> &str {
        &self.inner.execution_id
    }

    #[allow(dead_code)]
    pub(crate) fn set_state(&self, state: WorkspaceExecutionState) {
        self.inner
            .registry
            .update_live_execution_state(&self.inner.execution_id, state);
    }
}

impl Drop for CheckoutExecutionGuardInner {
    fn drop(&mut self) {
        self.registry
            .finish_live_execution_guard(&self.execution_id);
    }
}

struct RuntimeRegistryInner {
    config: ArcSwap<RegistryConfigSnapshot>,
    disk_monitor_config: tokio::sync::watch::Sender<crate::config::DaemonDiskMonitorConfig>,
    host_storage: AppStorage,
    agent_identities: StdRwLock<HashMap<String, AgentIdentityRecord>>,
    checkout_fence: StdMutex<CheckoutFenceState>,
}

struct RegistryConfigSnapshot {
    config: Arc<AppConfig>,
    models: Arc<RuntimeModelCatalog>,
}

impl RegistryConfigSnapshot {
    fn new(config: AppConfig) -> Self {
        let models = Arc::new(RuntimeModelCatalog::from_config(&config));
        Self {
            config: Arc::new(config),
            models,
        }
    }
}

impl RuntimeRegistry {
    pub(crate) fn new(config: AppConfig, runtime_db: RuntimeDb) -> Result<Self> {
        let host_storage =
            AppStorage::new_global(config.home_dir.join("host"), runtime_db.clone())?;
        let identities = host_storage.latest_agent_identities()?;
        let sqlite_scopes = runtime_db.agent_states().startup_mutation_agent_ids()?;
        for agent_id in std::iter::once(config.default_agent_id.as_str())
            .chain(sqlite_scopes.iter().map(String::as_str))
        {
            validate_agent_id_format(agent_id)?;
        }
        runtime_db.prepare_workspace_context()?;
        let agent_identities = identities
            .into_iter()
            .map(|record| (record.agent_id.clone(), record))
            .collect();
        Ok(Self {
            inner: Arc::new(RuntimeRegistryInner {
                disk_monitor_config: tokio::sync::watch::channel(config.daemon_disk_monitor).0,
                config: ArcSwap::from_pointee(RegistryConfigSnapshot::new(config)),
                host_storage,
                agent_identities: StdRwLock::new(agent_identities),
                checkout_fence: StdMutex::new(CheckoutFenceState::default()),
            }),
        })
    }

    pub(crate) fn config(&self) -> Arc<AppConfig> {
        self.inner.config.load().config.clone()
    }

    pub(crate) fn model_catalog(&self) -> Arc<RuntimeModelCatalog> {
        self.inner.config.load().models.clone()
    }

    pub(crate) fn replace_config(&self, config: AppConfig) {
        let disk_monitor_config = config.daemon_disk_monitor;
        self.inner
            .config
            .store(Arc::new(RegistryConfigSnapshot::new(config)));
        self.inner.disk_monitor_config.send_if_modified(|current| {
            let modified = *current != disk_monitor_config;
            *current = disk_monitor_config;
            modified
        });
    }

    pub(crate) fn subscribe_disk_monitor_config(
        &self,
    ) -> tokio::sync::watch::Receiver<crate::config::DaemonDiskMonitorConfig> {
        self.inner.disk_monitor_config.subscribe()
    }

    /// Host-scoped storage backing shared, non-agent-scoped indexes.
    pub(crate) fn host_storage(&self) -> AppStorage {
        self.inner.host_storage.clone()
    }

    pub(crate) fn restore_default_agent_selection(&self) -> Result<Option<String>> {
        let config = self.config();
        if self
            .agent_identity_record(&config.default_agent_id)?
            .is_some_and(|identity| identity.status == crate::types::AgentRegistryStatus::Active)
        {
            return Ok(Some(config.default_agent_id.clone()));
        }
        if config.default_agent_explicitly_configured {
            return Ok(None);
        }

        let axes = match self.inner.host_storage.runtime_db()? {
            Some(db) => db
                .agent_canonical_relations()
                .active_attachment_and_durability_map()?,
            None => std::collections::HashMap::new(),
        };
        let mut fallback: Option<crate::types::AgentIdentityRecord> = None;
        for identity in self.agent_identity_records()? {
            let (attachment, durability) = axes
                .get(&identity.agent_id)
                .copied()
                .unwrap_or((None, None));
            if identity.status != crate::types::AgentRegistryStatus::Active
                || !crate::host::is_persistent_independent_from_axes(
                    &identity, attachment, durability,
                )
            {
                continue;
            }
            let replace = fallback.as_ref().map_or(true, |best| {
                (identity.created_at, &identity.agent_id) < (best.created_at, &best.agent_id)
            });
            if replace {
                fallback = Some(identity);
            }
        }
        let Some(fallback) = fallback else {
            return Ok(None);
        };

        let mut updated = (*config).clone();
        updated.default_agent_id = fallback.agent_id.clone();
        self.replace_config(updated);
        Ok(Some(fallback.agent_id))
    }

    pub(crate) fn agent_identity_record(
        &self,
        agent_id: &str,
    ) -> Result<Option<AgentIdentityRecord>> {
        Ok(self
            .inner
            .agent_identities
            .read()
            .expect("agent identities cache poisoned")
            .get(agent_id)
            .cloned())
    }

    pub(crate) fn matches_agent_identity(&self, identity: &AgentIdentityRecord) -> bool {
        self.inner
            .agent_identities
            .read()
            .expect("agent identities cache poisoned")
            .get(&identity.agent_id)
            == Some(identity)
    }

    pub(crate) fn agent_identity_records(&self) -> Result<Vec<AgentIdentityRecord>> {
        let mut records = self
            .inner
            .agent_identities
            .read()
            .expect("agent identities cache poisoned")
            .values()
            .cloned()
            .collect::<Vec<_>>();
        records.sort_by(|left, right| left.agent_id.cmp(&right.agent_id));
        Ok(records)
    }

    pub(crate) fn child_identity_reads(
        &self,
        parent_agent_id: &str,
    ) -> Result<Vec<AgentIdentityRecord>> {
        self.agent_identity_reads(|record| {
            record.status == crate::types::AgentRegistryStatus::Active
                && record.kind == crate::types::AgentKind::Child
                && record.ownership() == crate::types::AgentOwnership::ParentSupervised
                && record.parent_agent_id.as_deref() == Some(parent_agent_id)
        })
    }

    pub(crate) fn agent_identity_reads(
        &self,
        selected: impl Fn(&AgentIdentityRecord) -> bool,
    ) -> Result<Vec<AgentIdentityRecord>> {
        let identities = self
            .inner
            .agent_identities
            .read()
            .expect("agent identities cache poisoned");
        let mut records = identities
            .values()
            .filter(|record| selected(record))
            .cloned()
            .collect::<Vec<_>>();
        records.sort_unstable_by(|left, right| left.agent_id.cmp(&right.agent_id));
        Ok(records)
    }

    #[cfg(any(test, feature = "http-test-support"))]
    pub(crate) fn append_agent_identity(&self, record: &AgentIdentityRecord) -> Result<()> {
        self.inner.host_storage.append_agent_identity(record)?;
        self.cache_agent_identity(record)
    }

    pub(crate) fn cache_agent_identity(&self, record: &AgentIdentityRecord) -> Result<()> {
        self.inner
            .agent_identities
            .write()
            .expect("agent identities cache poisoned")
            .insert(record.agent_id.clone(), record.clone());
        Ok(())
    }

    pub(crate) fn forget_agent_identity(&self, agent_id: &str, incarnation: u64) {
        let mut identities = self
            .inner
            .agent_identities
            .write()
            .expect("agent identities cache poisoned");
        if identities
            .get(agent_id)
            .is_some_and(|identity| identity.incarnation <= incarnation)
        {
            identities.remove(agent_id);
        }
    }

    pub(crate) fn workspace_entries(&self) -> Result<Vec<WorkspaceEntry>> {
        self.inner.host_storage.latest_workspace_entries()
    }

    pub(crate) fn workspace_occupancies(&self) -> Result<Vec<WorkspaceOccupancyRecord>> {
        self.inner.host_storage.latest_workspace_occupancies()
    }

    pub(crate) fn append_workspace_occupancy(
        &self,
        record: &WorkspaceOccupancyRecord,
    ) -> Result<()> {
        self.inner.host_storage.append_workspace_occupancy(record)
    }

    pub(crate) fn workspace_occupancy_by_id(
        &self,
        occupancy_id: &str,
    ) -> Result<Option<WorkspaceOccupancyRecord>> {
        Ok(self
            .workspace_occupancies()?
            .into_iter()
            .find(|record| record.occupancy_id == occupancy_id))
    }

    pub(crate) fn active_workspace_occupancies_for_root(
        &self,
        execution_root_id: &str,
    ) -> Result<Vec<WorkspaceOccupancyRecord>> {
        Ok(self
            .workspace_occupancies()?
            .into_iter()
            .filter(|record| {
                record.execution_root_id == execution_root_id && record.released_at.is_none()
            })
            .collect())
    }

    /// Derive the unified workspace usage view in one consistent SQLite read
    /// snapshot without consulting legacy `workspace_occupancies` rows.
    pub(crate) fn workspace_usage_view(
        &self,
        query: &crate::runtime::workspace::WorkspaceUsageQuery,
        live_executions: &[crate::runtime::workspace::WorkspaceExecutionObservation],
    ) -> Result<crate::runtime::workspace::WorkspaceUsageView> {
        let db = self
            .inner
            .host_storage
            .runtime_db()?
            .ok_or_else(|| anyhow!("host registry has no runtime database"))?;
        crate::runtime::workspace::query_workspace_usage(&db, query, live_executions)
    }

    /// Project the derived workspace usage view for external display without
    /// weakening the underlying internal safety check.
    pub(crate) fn workspace_usage_display_view(
        &self,
        query: &crate::runtime::workspace::WorkspaceUsageQuery,
        live_executions: &[crate::runtime::workspace::WorkspaceExecutionObservation],
        policy: &crate::runtime::workspace::WorkspaceUsageDisplayPolicy,
    ) -> Result<crate::runtime::workspace::WorkspaceUsageDisplayView> {
        Ok(self
            .workspace_usage_view(query, live_executions)?
            .project_for_display(policy))
    }

    fn resolve_checkout_keys(&self, target: &CheckoutFenceTarget) -> CheckoutFenceKeys {
        let mut root_ids = HashSet::new();
        let mut raw_paths = target.paths.clone();
        if let Some(root_id) = target.execution_root_id.as_deref() {
            root_ids.insert(root_id.to_string());
        }
        let db = self.inner.host_storage.runtime_db().ok().flatten();
        if let (Some(db), Some(root_id)) = (db.as_ref(), target.execution_root_id.as_deref()) {
            if let Ok(Some(entry)) = db.execution_root_entries().get(root_id) {
                raw_paths.push(entry.filesystem_path);
            }
        }
        let mut paths = Vec::new();
        for raw in &raw_paths {
            push_unique_path(&mut paths, normalize_or_raw(raw));
            push_unique_path(&mut paths, canonicalize_with_ancestor(raw));
        }
        if let Some(db) = db.as_ref() {
            if !paths.is_empty() {
                if let Ok(all_roots) = db.execution_root_entries().latest_all_file_roots() {
                    for root in all_roots {
                        if root.removed {
                            continue;
                        }
                        let root_norm = normalize_or_raw(&root.filesystem_path);
                        let root_real = canonicalize_with_ancestor(&root.filesystem_path);
                        if paths.iter().any(|p| p == &root_norm || p == &root_real) {
                            root_ids.insert(root.execution_root_id);
                            push_unique_path(&mut paths, root_norm);
                            push_unique_path(&mut paths, root_real);
                        }
                    }
                }
            }
        }
        CheckoutFenceKeys { root_ids, paths }
    }

    pub(crate) fn live_execution_observations(&self) -> Vec<WorkspaceExecutionObservation> {
        self.inner
            .checkout_fence
            .lock()
            .expect("checkout fence poisoned")
            .live_executions_snapshot()
    }

    /// Enter a non-exclusive critical section for checkout selection, execution
    /// admission, or recovery. Rejects immediately if a destructive cleanup
    /// lease is active for the same real checkout (including symlink aliases).
    pub(crate) fn enter_checkout_admission(
        &self,
        target: &CheckoutFenceTarget,
    ) -> Result<CheckoutAdmissionGuard> {
        let keys = self.resolve_checkout_keys(target);
        let mut fence = self
            .inner
            .checkout_fence
            .lock()
            .expect("checkout fence poisoned");
        if fence.has_overlapping_cleanup(&keys, false) {
            return Err(anyhow!(
                "execution root {} is being removed",
                target
                    .execution_root_id
                    .as_deref()
                    .or_else(|| target.paths.first().and_then(|p| p.to_str()))
                    .unwrap_or("<unknown>")
            ));
        }
        let admission_id = fence.allocate_id();
        fence.active_admissions.insert(admission_id, keys);
        Ok(CheckoutAdmissionGuard {
            registry: self.clone(),
            admission_id,
        })
    }

    /// Atomically admit a live execution on a real checkout (including aliases)
    /// against active cleanup leases and register its `WorkspaceExecutionObservation`.
    pub(crate) fn admit_checkout_execution(
        &self,
        target: &CheckoutFenceTarget,
        observation: WorkspaceExecutionObservation,
    ) -> Result<CheckoutExecutionGuard> {
        let mut full_target = target.clone();
        if full_target.execution_root_id.is_none() {
            full_target.execution_root_id = observation.execution_root_id.clone();
        }
        if let Some(path) = observation.execution_root_path.as_ref() {
            full_target.paths.push(path.clone());
        }
        let keys = self.resolve_checkout_keys(&full_target);
        let mut fence = self
            .inner
            .checkout_fence
            .lock()
            .expect("checkout fence poisoned");
        if fence.has_overlapping_cleanup(&keys, false) {
            return Err(anyhow!(
                "execution root {} is being removed",
                full_target
                    .execution_root_id
                    .as_deref()
                    .or_else(|| full_target.paths.first().and_then(|p| p.to_str()))
                    .unwrap_or("<unknown>")
            ));
        }
        let execution_id = observation.execution_id.clone();
        fence
            .live_executions
            .insert(execution_id.clone(), observation);
        Ok(CheckoutExecutionGuard {
            inner: Arc::new(CheckoutExecutionGuardInner {
                registry: self.clone(),
                execution_id,
            }),
        })
    }

    #[cfg(test)]
    pub(crate) fn register_live_execution_observation(
        &self,
        observation: WorkspaceExecutionObservation,
    ) {
        self.inner
            .checkout_fence
            .lock()
            .expect("checkout fence poisoned")
            .live_executions
            .insert(observation.execution_id.clone(), observation);
    }

    #[cfg(test)]
    pub(crate) fn clear_live_execution_observation(&self, execution_id: &str) {
        self.inner
            .checkout_fence
            .lock()
            .expect("checkout fence poisoned")
            .live_executions
            .remove(execution_id);
    }

    pub(crate) fn has_active_cleanup_lease(&self, target: &CheckoutFenceTarget) -> bool {
        let keys = self.resolve_checkout_keys(target);
        self.inner
            .checkout_fence
            .lock()
            .expect("checkout fence poisoned")
            .has_overlapping_cleanup(&keys, false)
    }

    fn update_live_execution_state(&self, execution_id: &str, state: WorkspaceExecutionState) {
        let mut fence = self
            .inner
            .checkout_fence
            .lock()
            .expect("checkout fence poisoned");
        if let Some(obs) = fence.live_executions.get_mut(execution_id) {
            obs.state = state;
        }
    }

    fn finish_live_execution_guard(&self, execution_id: &str) {
        let mut fence = self
            .inner
            .checkout_fence
            .lock()
            .expect("checkout fence poisoned");
        if fence
            .live_executions
            .get(execution_id)
            .is_some_and(|obs| obs.state == WorkspaceExecutionState::ExitUnknown)
        {
            // Unknown exit keeps protecting the checkout until exit is
            // explicitly confirmed.
            return;
        }
        fence.live_executions.remove(execution_id);
    }

    fn release_checkout_admission(&self, admission_id: u64) {
        self.inner
            .checkout_fence
            .lock()
            .expect("checkout fence poisoned")
            .active_admissions
            .remove(&admission_id);
    }

    pub(crate) fn acquire_workspace_occupancy(
        &self,
        workspace_id: &str,
        execution_root_id: &str,
        holder_agent_id: &str,
        access_mode: WorkspaceAccessMode,
    ) -> Result<Option<WorkspaceOccupancyRecord>> {
        let keys =
            self.resolve_checkout_keys(&CheckoutFenceTarget::from_root_id(execution_root_id));
        let fence = self
            .inner
            .checkout_fence
            .lock()
            .expect("checkout fence poisoned");
        if fence.has_overlapping_cleanup(&keys, false) {
            return Err(anyhow!(
                "execution root {} is being removed",
                execution_root_id
            ));
        }
        let active = self.active_workspace_occupancies_for_root(execution_root_id)?;
        if let Some(existing) = active.iter().find(|record| {
            record.holder_agent_id == holder_agent_id && record.access_mode == access_mode
        }) {
            return Ok(Some(existing.clone()));
        }
        if access_mode == WorkspaceAccessMode::ExclusiveWrite
            && active.iter().any(|record| {
                record.holder_agent_id != holder_agent_id
                    && record.access_mode == WorkspaceAccessMode::ExclusiveWrite
            })
        {
            return Err(anyhow!(
                "execution root {} already has an exclusive_write holder",
                execution_root_id
            ));
        }
        let record = WorkspaceOccupancyRecord {
            occupancy_id: ids::workspace_occupancy_id(),
            execution_root_id: execution_root_id.to_string(),
            workspace_id: workspace_id.to_string(),
            holder_agent_id: holder_agent_id.to_string(),
            access_mode,
            acquired_at: chrono::Utc::now(),
            released_at: None,
        };
        self.append_workspace_occupancy(&record)?;
        drop(fence);
        Ok(Some(record))
    }

    /// Acquire a short destructive cleanup lease for a real checkout (including
    /// symlink aliases) without consulting legacy `workspace_occupancies`.
    ///
    /// Atomically checks for conflicting cleanup leases or in-progress
    /// admissions, installs the cleanup fence, snapshots live execution
    /// observations, and invokes `verify_and_handoff` while the fence is held.
    /// If `verify_and_handoff` returns an error or panics, the cleanup lease
    /// rolls back automatically.
    pub(crate) fn reserve_real_reference_cleanup_lease(
        &self,
        target: &CheckoutFenceTarget,
        verify_and_handoff: impl FnOnce(&[WorkspaceExecutionObservation]) -> Result<()>,
    ) -> Result<WorkspaceCleanupLeaseGuard> {
        let execution_root_id = target
            .execution_root_id
            .clone()
            .unwrap_or_else(|| "<path>".to_string());
        let keys = self.resolve_checkout_keys(target);
        let (lease_id, live_executions) = {
            let mut fence = self
                .inner
                .checkout_fence
                .lock()
                .expect("checkout fence poisoned");
            if fence.has_overlapping_cleanup(&keys, true) {
                return Err(anyhow!(
                    "execution root {} already has an active cleanup lease",
                    execution_root_id
                ));
            }
            if fence.has_overlapping_admission(&keys) {
                return Err(anyhow!(
                    "execution root {} has an active admission in progress",
                    execution_root_id
                ));
            }
            let lease_id = fence.allocate_id();
            fence.cleanup_leases.insert(lease_id, keys);
            let snapshot = fence.live_executions_snapshot();
            (lease_id, snapshot)
        };
        let guard = WorkspaceCleanupLeaseGuard {
            registry: self.clone(),
            lease_id,
            execution_root_id,
        };
        verify_and_handoff(&live_executions)?;
        Ok(guard)
    }

    pub(crate) fn acquire_workspace_cleanup_lease(
        &self,
        execution_root_id: &str,
    ) -> Result<WorkspaceCleanupLeaseGuard> {
        self.reserve_workspace_cleanup_lease(execution_root_id, None, || Ok(()))
    }

    /// Legacy occupancy-checked cleanup lease preserved for deletion jobs
    /// (#5841 keeps deletion-job policy unchanged; #5843 migrates deletion).
    pub(crate) fn reserve_workspace_cleanup_lease(
        &self,
        execution_root_id: &str,
        expected_occupancy: Option<&WorkspaceOccupancyRecord>,
        handoff: impl FnOnce() -> Result<()>,
    ) -> Result<WorkspaceCleanupLeaseGuard> {
        self.acquire_workspace_cleanup_lease_inner(
            execution_root_id,
            expected_occupancy,
            handoff,
            false,
        )
    }

    /// Only reconciliation can examine occupied roots under this fence. The
    /// database transaction must prove and audit every release; this lease does
    /// not itself authorize a release or retirement.
    pub(crate) fn acquire_workspace_reconciliation_lease(
        &self,
        execution_root_id: &str,
    ) -> Result<WorkspaceCleanupLeaseGuard> {
        self.acquire_workspace_cleanup_lease_inner(execution_root_id, None, || Ok(()), true)
    }

    /// Acquire `#5841`'s per-real-checkout cleanup fence for workspace
    /// reconciliation and atomically snapshot live executions under the fence.
    pub(crate) fn acquire_workspace_reconciliation_lease_with_live_executions(
        &self,
        execution_root_id: &str,
    ) -> Result<(
        WorkspaceCleanupLeaseGuard,
        Vec<WorkspaceExecutionObservation>,
    )> {
        let mut captured = Vec::new();
        let guard = self.reserve_real_reference_cleanup_lease(
            &CheckoutFenceTarget::from_root_id(execution_root_id),
            |live| {
                captured = live.to_vec();
                Ok(())
            },
        )?;
        Ok((guard, captured))
    }

    fn acquire_workspace_cleanup_lease_inner(
        &self,
        execution_root_id: &str,
        expected_occupancy: Option<&WorkspaceOccupancyRecord>,
        handoff: impl FnOnce() -> Result<()>,
        reconcile_occupancy: bool,
    ) -> Result<WorkspaceCleanupLeaseGuard> {
        let keys =
            self.resolve_checkout_keys(&CheckoutFenceTarget::from_root_id(execution_root_id));
        let mut fence = self
            .inner
            .checkout_fence
            .lock()
            .expect("checkout fence poisoned");
        if fence.has_overlapping_cleanup(&keys, true) {
            return Err(anyhow!(
                "execution root {} already has an active cleanup lease",
                execution_root_id
            ));
        }
        if fence.has_overlapping_admission(&keys) {
            return Err(crate::types::deletion_failure::mark_ownership_unresolved(
                anyhow!(
                    "execution root {} has an active admission in progress",
                    execution_root_id
                ),
            ));
        }
        if !reconcile_occupancy {
            let active = self.active_workspace_occupancies_for_root(execution_root_id)?;
            if !active.iter().eq(expected_occupancy) {
                return Err(crate::types::deletion_failure::mark_ownership_unresolved(
                    anyhow!(
                        "execution root {} still has active occupancy",
                        execution_root_id
                    ),
                ));
            }
        }
        handoff()?;
        let lease_id = fence.allocate_id();
        fence.cleanup_leases.insert(lease_id, keys);
        Ok(WorkspaceCleanupLeaseGuard {
            registry: self.clone(),
            lease_id,
            execution_root_id: execution_root_id.to_string(),
        })
    }

    fn release_workspace_cleanup_lease(&self, lease_id: u64) {
        self.inner
            .checkout_fence
            .lock()
            .expect("checkout fence poisoned")
            .cleanup_leases
            .remove(&lease_id);
    }

    pub(crate) fn release_workspace_occupancy(
        &self,
        occupancy_id: &str,
    ) -> Result<Option<WorkspaceOccupancyRecord>> {
        let Some(mut record) = self.workspace_occupancy_by_id(occupancy_id)? else {
            return Ok(None);
        };
        if record.released_at.is_some() {
            return Ok(Some(record));
        }
        record.released_at = Some(chrono::Utc::now());
        self.append_workspace_occupancy(&record)?;
        Ok(Some(record))
    }

    pub(crate) fn ensure_workspace_entry(
        &self,
        workspace_anchor: PathBuf,
    ) -> Result<WorkspaceEntry> {
        let workspace_anchor = crate::system::workspace::normalize_path(&workspace_anchor)
            .map_err(|error| {
                crate::runtime_error::RuntimeError::validation(
                    "workspace_path_invalid",
                    format!(
                        "workspace path `{}` cannot be normalized: {error}",
                        workspace_anchor.display()
                    ),
                )
            })?;
        let agent_home = self.agent_home_workspace_entry_for_anchor(&workspace_anchor)?;
        let det_id = agent_home
            .as_ref()
            .map(|entry| entry.workspace_id.clone())
            .unwrap_or_else(|| ids::deterministic_workspace_id(&workspace_anchor));
        if let Some(existing) = self
            .inner
            .host_storage
            .latest_workspace_entries()?
            .into_iter()
            .find(|entry| entry.workspace_anchor == workspace_anchor)
        {
            if existing.workspace_id != det_id {
                let path_arg = workspace_anchor
                    .display()
                    .to_string()
                    .replace('\'', "'\\''");
                return Err(anyhow!(
                    "unsupported legacy workspace ID '{}' for '{}'; expected deterministic ID '{}'. \
                     Run `holon workspace repair '{}'` with the same path, then retry attach if the repair succeeds",
                    existing.workspace_id,
                    workspace_anchor.display(),
                    det_id,
                    path_arg,
                ));
            }
            if let Some(entry) = agent_home {
                if existing.workspace_alias != entry.workspace_alias
                    || existing.workspace_kind != entry.workspace_kind
                    || existing.owner_agent_id != entry.owner_agent_id
                {
                    self.inner.host_storage.append_workspace_entry(&entry)?;
                    return Ok(entry);
                }
            }
            return Ok(existing);
        }

        if let Some(entry) = agent_home {
            self.inner.host_storage.append_workspace_entry(&entry)?;
            return Ok(entry);
        }
        let repo_name = workspace_anchor
            .file_name()
            .and_then(|name| name.to_str())
            .map(ToString::to_string);
        let entry = WorkspaceEntry::new(det_id, workspace_anchor, repo_name);
        self.inner.host_storage.append_workspace_entry(&entry)?;
        Ok(entry)
    }

    fn agent_home_workspace_entry_for_anchor(
        &self,
        workspace_anchor: &std::path::Path,
    ) -> Result<Option<WorkspaceEntry>> {
        let agents_root =
            crate::system::workspace::normalize_path(&self.config().data_dir.join("agents"))?;
        let Ok(agent_id_path) = workspace_anchor.strip_prefix(&agents_root) else {
            return Ok(None);
        };
        if agent_id_path.components().count() != 1 {
            return Ok(None);
        }
        let Some(agent_id) = agent_id_path.file_name().and_then(|name| name.to_str()) else {
            return Ok(None);
        };
        if self.agent_identity_record(agent_id)?.is_none()
            && agent_id != self.config().default_agent_id
        {
            return Ok(None);
        }
        let mut entry = WorkspaceEntry::new(
            agent_home_workspace_id(agent_id),
            workspace_anchor.to_path_buf(),
            Some("AgentHome".into()),
        );
        entry.workspace_alias = Some(crate::types::AGENT_HOME_WORKSPACE_ID.into());
        entry.workspace_kind = Some("agent_home".into());
        entry.owner_agent_id = Some(agent_id.to_string());
        Ok(Some(entry))
    }

    pub(crate) fn ensure_default_agent_identity(&self) -> Result<AgentIdentityRecord> {
        let config = self.config();
        self.validate_agent_id(&config.default_agent_id)?;
        if let Some(existing) = self.agent_identity_record(&config.default_agent_id)? {
            return Ok(existing);
        }
        let record = AgentIdentityRecord::new(
            config.default_agent_id.clone(),
            crate::types::AgentKind::Default,
            crate::types::AgentVisibility::Public,
            crate::types::AgentOwnership::SelfOwned,
            crate::types::AgentProfilePreset::PublicNamed,
            None,
            None,
        );
        let relations =
            independent_creation_records(&record, None, AgentCanonicalDurability::Persistent);
        self.inner
            .host_storage
            .runtime_db()?
            .expect("host storage always has a runtime database")
            .agent_identities()
            .create_with_relations(&record, &relations)?;
        self.cache_agent_identity(&record)?;
        Ok(record)
    }

    pub(crate) fn validate_agent_id(&self, agent_id: &str) -> Result<()> {
        validate_agent_id_format(agent_id)
    }
}

pub(crate) use holon_domain::ids::validate_agent_id_format;

fn push_unique_path(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if !paths.contains(&path) {
        paths.push(path);
    }
}

#[cfg(holon_lib_test_shard = "c")]
#[cfg(test)]
mod tests;
