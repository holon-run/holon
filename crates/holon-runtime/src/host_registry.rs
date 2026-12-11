use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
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
    runtime_db::{agent_relations::independent_creation_records, RuntimeDb},
    storage::AppStorage,
    system::WorkspaceAccessMode,
    types::{
        agent_home_workspace_id, AgentCanonicalDurability, AgentIdentityRecord, WorkspaceEntry,
        WorkspaceOccupancyRecord,
    },
};

#[derive(Clone)]
pub(crate) struct RuntimeRegistry {
    inner: Arc<RuntimeRegistryInner>,
}

pub(crate) struct WorkspaceCleanupLeaseGuard {
    registry: RuntimeRegistry,
    execution_root_id: String,
}

impl WorkspaceCleanupLeaseGuard {
    pub(crate) fn execution_root_id(&self) -> &str {
        &self.execution_root_id
    }
}

impl Drop for WorkspaceCleanupLeaseGuard {
    fn drop(&mut self) {
        self.registry
            .release_workspace_cleanup_lease(&self.execution_root_id);
    }
}

struct RuntimeRegistryInner {
    config: ArcSwap<RegistryConfigSnapshot>,
    disk_monitor_config: tokio::sync::watch::Sender<crate::config::DaemonDiskMonitorConfig>,
    host_storage: AppStorage,
    agent_identities: StdRwLock<HashMap<String, AgentIdentityRecord>>,
    workspace_cleanup_leases: StdMutex<HashSet<String>>,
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
                workspace_cleanup_leases: StdMutex::new(HashSet::new()),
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

        let fallback = self
            .agent_identity_records()?
            .into_iter()
            .filter(|identity| {
                identity.status == crate::types::AgentRegistryStatus::Active
                    && identity.visibility == crate::types::AgentVisibility::Public
            })
            .min_by(|left, right| {
                left.created_at
                    .cmp(&right.created_at)
                    .then_with(|| left.agent_id.cmp(&right.agent_id))
            });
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

    pub(crate) fn acquire_workspace_occupancy(
        &self,
        workspace_id: &str,
        execution_root_id: &str,
        holder_agent_id: &str,
        access_mode: WorkspaceAccessMode,
    ) -> Result<Option<WorkspaceOccupancyRecord>> {
        let cleanup_leases = self
            .inner
            .workspace_cleanup_leases
            .lock()
            .expect("workspace cleanup lease set poisoned");
        if cleanup_leases.contains(execution_root_id) {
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
        drop(cleanup_leases);
        Ok(Some(record))
    }

    pub(crate) fn acquire_workspace_cleanup_lease(
        &self,
        execution_root_id: &str,
    ) -> Result<WorkspaceCleanupLeaseGuard> {
        self.reserve_workspace_cleanup_lease(execution_root_id, None, || Ok(()))
    }

    /// Matches the occupancy snapshot and performs the durable handoff while
    /// admission to this execution root is excluded.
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

    fn acquire_workspace_cleanup_lease_inner(
        &self,
        execution_root_id: &str,
        expected_occupancy: Option<&WorkspaceOccupancyRecord>,
        handoff: impl FnOnce() -> Result<()>,
        reconcile_occupancy: bool,
    ) -> Result<WorkspaceCleanupLeaseGuard> {
        let mut cleanup_leases = self
            .inner
            .workspace_cleanup_leases
            .lock()
            .expect("workspace cleanup lease set poisoned");
        if cleanup_leases.contains(execution_root_id) {
            return Err(anyhow!(
                "execution root {} already has an active cleanup lease",
                execution_root_id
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
        cleanup_leases.insert(execution_root_id.to_string());
        Ok(WorkspaceCleanupLeaseGuard {
            registry: self.clone(),
            execution_root_id: execution_root_id.to_string(),
        })
    }

    fn release_workspace_cleanup_lease(&self, execution_root_id: &str) {
        self.inner
            .workspace_cleanup_leases
            .lock()
            .expect("workspace cleanup lease set poisoned")
            .remove(execution_root_id);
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
        let workspace_anchor = crate::system::workspace::normalize_path(&workspace_anchor)?;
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

#[cfg(holon_lib_test_shard = "c")]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::runtime_db::RuntimeDb;
    use tempfile::tempdir;

    fn test_sqlite_startup() -> (tempfile::TempDir, AppConfig, RuntimeDb) {
        let home = tempdir().unwrap();
        std::fs::write(
            home.path().join("config.json"),
            r#"{"model":{"default":"openai/gpt-5.4"}}"#,
        )
        .unwrap();
        let config = AppConfig::load_with_home(Some(home.path().to_path_buf())).unwrap();
        let runtime_db =
            RuntimeDb::open_and_migrate(config.runtime_db_path(), config.runtime_db_lock_path())
                .unwrap();
        (home, config, runtime_db)
    }

    fn test_registry() -> (tempfile::TempDir, RuntimeRegistry) {
        let (home, config, runtime_db) = test_sqlite_startup();
        let registry = RuntimeRegistry::new(config, runtime_db).unwrap();
        (home, registry)
    }

    #[test]
    fn sqlite_only_startup_ignores_unreadable_legacy_files_and_fifos() {
        let (_home, config, db) = test_sqlite_startup();
        let default_legacy = config
            .agent_root_dir()
            .join(&config.default_agent_id)
            .join(".holon/state/agent.json");
        std::fs::create_dir_all(default_legacy.parent().unwrap()).unwrap();
        std::fs::write(&default_legacy, b"\xffunreadable legacy state").unwrap();

        #[cfg(unix)]
        let fifo_path = {
            let fifo = config
                .agent_root_dir()
                .join(&config.default_agent_id)
                .join(".holon/ledger/events.jsonl");
            std::fs::create_dir_all(fifo.parent().unwrap()).unwrap();
            let c_path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
            fifo
        };

        RuntimeRegistry::new(config, db.clone()).unwrap();
        let storage_domains_exists: bool = db
            .connection()
            .unwrap()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='storage_domains')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!storage_domains_exists);
        assert_eq!(
            std::fs::read(&default_legacy).unwrap(),
            b"\xffunreadable legacy state"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::FileTypeExt;
            assert!(std::fs::symlink_metadata(&fifo_path)
                .unwrap()
                .file_type()
                .is_fifo());
        }
    }

    #[test]
    fn sqlite_only_startup_ignores_nondefault_legacy_files_and_preserves_sqlite_state() {
        let (_home, config, db) = test_sqlite_startup();
        let state = crate::types::AgentState::new("old-nondefault");
        db.agent_states().upsert_for_fixture(&state).unwrap();
        let path = config
            .agent_root_dir()
            .join(&state.id)
            .join(".holon/ledger/messages.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "unimported legacy messages").unwrap();
        RuntimeRegistry::new(config, db.clone()).unwrap();
        assert_eq!(db.agent_states().latest(&state.id).unwrap(), Some(state));
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "unimported legacy messages"
        );
    }

    #[test]
    fn sqlite_only_startup_reopens_current_database_without_legacy_body_replay() {
        let (_home, config, db) = test_sqlite_startup();
        let state = crate::types::AgentState::new(&config.default_agent_id);
        db.agent_states().upsert_for_fixture(&state).unwrap();
        drop(RuntimeRegistry::new(config.clone(), db.clone()).unwrap());
        let path = config
            .agent_root_dir()
            .join(&state.id)
            .join(".holon/state/agent.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"\xffignored old state").unwrap();
        let reopened =
            RuntimeDb::open_and_migrate(config.runtime_db_path(), config.runtime_db_lock_path())
                .unwrap();
        RuntimeRegistry::new(config, reopened.clone()).unwrap();
        assert_eq!(
            reopened.agent_states().latest(&state.id).unwrap(),
            Some(state)
        );
        assert_eq!(std::fs::read(path).unwrap(), b"\xffignored old state");
    }

    #[test]
    fn validate_agent_id_rejects_deleting_trash_suffix() {
        assert!(validate_agent_id_format("agent.deleting_trash").is_err());
        // Plain ids containing dots or the words without the suffix stay legal.
        assert!(validate_agent_id_format("deleting_trash").is_ok());
        assert!(validate_agent_id_format("a-b_c.d").is_ok());
        assert!(validate_agent_id_format("").is_err());
    }

    const ROOT_ID: &str = "canonical_root:ws_test";
    const WS_ID: &str = "ws_test";

    // ── SharedRead conflict matrix ──

    #[test]
    fn multiple_shared_read_on_same_root_succeed() {
        let (_home, registry) = test_registry();

        let r1 = registry
            .acquire_workspace_occupancy(WS_ID, ROOT_ID, "agent-a", WorkspaceAccessMode::SharedRead)
            .unwrap();
        assert!(r1.is_some());

        let r2 = registry
            .acquire_workspace_occupancy(WS_ID, ROOT_ID, "agent-b", WorkspaceAccessMode::SharedRead)
            .unwrap();
        assert!(r2.is_some());

        // Both should be active.
        let active = registry
            .active_workspace_occupancies_for_root(ROOT_ID)
            .unwrap();
        assert_eq!(active.len(), 2);
    }

    #[test]
    fn same_agent_same_mode_acquiry_is_idempotent() {
        let (_home, registry) = test_registry();

        let r1 = registry
            .acquire_workspace_occupancy(WS_ID, ROOT_ID, "agent-a", WorkspaceAccessMode::SharedRead)
            .unwrap()
            .unwrap();

        let r2 = registry
            .acquire_workspace_occupancy(WS_ID, ROOT_ID, "agent-a", WorkspaceAccessMode::SharedRead)
            .unwrap()
            .unwrap();

        // Should return the same record, not create a new one.
        assert_eq!(r1.occupancy_id, r2.occupancy_id);

        let active = registry
            .active_workspace_occupancies_for_root(ROOT_ID)
            .unwrap();
        assert_eq!(
            active.len(),
            1,
            "idempotent acquire should not create duplicate"
        );
    }

    // ── ExclusiveWrite conflict matrix ──

    #[test]
    fn exclusive_write_blocks_other_exclusive_write() {
        let (_home, registry) = test_registry();

        registry
            .acquire_workspace_occupancy(
                WS_ID,
                ROOT_ID,
                "agent-a",
                WorkspaceAccessMode::ExclusiveWrite,
            )
            .unwrap();

        let err = registry
            .acquire_workspace_occupancy(
                WS_ID,
                ROOT_ID,
                "agent-b",
                WorkspaceAccessMode::ExclusiveWrite,
            )
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("already has an exclusive_write holder"),
            "second exclusive_write from different agent should fail"
        );
    }

    #[test]
    fn same_agent_exclusive_write_is_idempotent() {
        let (_home, registry) = test_registry();

        let r1 = registry
            .acquire_workspace_occupancy(
                WS_ID,
                ROOT_ID,
                "agent-a",
                WorkspaceAccessMode::ExclusiveWrite,
            )
            .unwrap()
            .unwrap();

        // Same agent + same mode should be idempotent even for ExclusiveWrite.
        let r2 = registry
            .acquire_workspace_occupancy(
                WS_ID,
                ROOT_ID,
                "agent-a",
                WorkspaceAccessMode::ExclusiveWrite,
            )
            .unwrap()
            .unwrap();

        assert_eq!(r1.occupancy_id, r2.occupancy_id);
    }

    #[test]
    fn cleanup_lease_blocks_new_occupancy_until_released() {
        let (_home, registry) = test_registry();

        let lease = registry.acquire_workspace_cleanup_lease(ROOT_ID).unwrap();
        let error = registry
            .acquire_workspace_occupancy(
                WS_ID,
                ROOT_ID,
                "agent-a",
                WorkspaceAccessMode::ExclusiveWrite,
            )
            .unwrap_err();
        assert!(error.to_string().contains("is being removed"));

        drop(lease);
        assert!(registry
            .acquire_workspace_occupancy(
                WS_ID,
                ROOT_ID,
                "agent-a",
                WorkspaceAccessMode::ExclusiveWrite,
            )
            .unwrap()
            .is_some());
    }

    #[test]
    fn cleanup_lease_rejects_any_active_occupancy() {
        let (_home, registry) = test_registry();

        registry
            .acquire_workspace_occupancy(WS_ID, ROOT_ID, "agent-a", WorkspaceAccessMode::SharedRead)
            .unwrap();

        let error = registry
            .acquire_workspace_cleanup_lease(ROOT_ID)
            .err()
            .expect("active occupancy should block cleanup lease");
        assert!(error.to_string().contains("still has active occupancy"));
    }

    #[test]
    fn task_worktree_handoff_requires_the_exact_occupancy_and_reserves_the_root() {
        let (_home, registry) = test_registry();
        let original = registry
            .acquire_workspace_occupancy(
                WS_ID,
                ROOT_ID,
                "child",
                WorkspaceAccessMode::ExclusiveWrite,
            )
            .unwrap()
            .unwrap();
        let mut stale = original.clone();
        stale.occupancy_id = "different-occupancy".to_owned();
        assert!(registry
            .reserve_workspace_cleanup_lease(ROOT_ID, Some(&stale), || {
                panic!("a stale snapshot must not reach the handoff")
            })
            .is_err());
        assert!(registry
            .reserve_workspace_cleanup_lease(ROOT_ID, Some(&original), || {
                anyhow::bail!("durable handoff rejected")
            })
            .is_err());
        let lease = registry
            .reserve_workspace_cleanup_lease(ROOT_ID, Some(&original), || {
                registry.release_workspace_occupancy(&original.occupancy_id)?;
                Ok(())
            })
            .unwrap();
        assert!(registry
            .acquire_workspace_occupancy(WS_ID, ROOT_ID, "other", WorkspaceAccessMode::SharedRead)
            .is_err());
        drop(lease);
        assert!(registry
            .acquire_workspace_occupancy(WS_ID, ROOT_ID, "other", WorkspaceAccessMode::SharedRead)
            .is_ok());
    }

    #[test]
    fn exclusive_write_then_shared_read_from_other_agent_allowed() {
        // Documents current behavior: ExclusiveWrite does not block SharedRead
        // from another agent. The conflict check only blocks ExclusiveWrite × ExclusiveWrite.
        let (_home, registry) = test_registry();

        registry
            .acquire_workspace_occupancy(
                WS_ID,
                ROOT_ID,
                "agent-a",
                WorkspaceAccessMode::ExclusiveWrite,
            )
            .unwrap();

        let r2 = registry
            .acquire_workspace_occupancy(WS_ID, ROOT_ID, "agent-b", WorkspaceAccessMode::SharedRead)
            .unwrap();
        assert!(
            r2.is_some(),
            "SharedRead from another agent is allowed alongside ExclusiveWrite"
        );
    }

    // ── Release behavior ──

    #[test]
    fn release_marks_occupancy_as_released() {
        let (_home, registry) = test_registry();

        let record = registry
            .acquire_workspace_occupancy(WS_ID, ROOT_ID, "agent-a", WorkspaceAccessMode::SharedRead)
            .unwrap()
            .unwrap();

        let released = registry
            .release_workspace_occupancy(&record.occupancy_id)
            .unwrap();
        assert!(released.is_some());
        assert!(released.unwrap().released_at.is_some());

        let active = registry
            .active_workspace_occupancies_for_root(ROOT_ID)
            .unwrap();
        assert!(
            active.is_empty(),
            "released occupancy should not appear in active list"
        );
    }

    #[test]
    fn release_is_idempotent() {
        let (_home, registry) = test_registry();

        let record = registry
            .acquire_workspace_occupancy(WS_ID, ROOT_ID, "agent-a", WorkspaceAccessMode::SharedRead)
            .unwrap()
            .unwrap();

        // First release.
        let first = registry
            .release_workspace_occupancy(&record.occupancy_id)
            .unwrap();
        assert!(first.is_some());

        // Second release should also return the record (already released).
        let second = registry
            .release_workspace_occupancy(&record.occupancy_id)
            .unwrap();
        assert!(second.is_some());
        assert!(second.unwrap().released_at.is_some());
    }

    #[test]
    fn release_nonexistent_id_returns_none() {
        let (_home, registry) = test_registry();
        let result = registry
            .release_workspace_occupancy("occ_nonexistent")
            .unwrap();
        assert!(result.is_none());
    }

    // ── active_workspace_occupancies_for_root ──

    #[test]
    fn active_occupancies_filter_excludes_released() {
        let (_home, registry) = test_registry();

        let r1 = registry
            .acquire_workspace_occupancy(WS_ID, ROOT_ID, "agent-a", WorkspaceAccessMode::SharedRead)
            .unwrap()
            .unwrap();
        let _r2 = registry
            .acquire_workspace_occupancy(WS_ID, ROOT_ID, "agent-b", WorkspaceAccessMode::SharedRead)
            .unwrap()
            .unwrap();

        // Release one.
        registry
            .release_workspace_occupancy(&r1.occupancy_id)
            .unwrap();

        let active = registry
            .active_workspace_occupancies_for_root(ROOT_ID)
            .unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].holder_agent_id, "agent-b");
    }

    #[test]
    fn active_occupancies_filter_by_root_id() {
        let (_home, registry) = test_registry();

        registry
            .acquire_workspace_occupancy(
                WS_ID,
                "canonical_root:ws_a",
                "agent-a",
                WorkspaceAccessMode::SharedRead,
            )
            .unwrap();
        registry
            .acquire_workspace_occupancy(
                WS_ID,
                "canonical_root:ws_b",
                "agent-b",
                WorkspaceAccessMode::SharedRead,
            )
            .unwrap();

        let active_a = registry
            .active_workspace_occupancies_for_root("canonical_root:ws_a")
            .unwrap();
        assert_eq!(active_a.len(), 1);
        assert_eq!(active_a[0].holder_agent_id, "agent-a");
    }

    // ── ensure_workspace_entry ──

    #[test]
    fn ensure_workspace_entry_creates_deterministic_id() {
        let (_home, registry) = test_registry();
        let dir = tempdir().unwrap();

        let entry = registry
            .ensure_workspace_entry(dir.path().to_path_buf())
            .unwrap();
        let expected_id = ids::deterministic_workspace_id(dir.path());
        assert_eq!(entry.workspace_id, expected_id);
    }

    #[test]
    fn ensure_workspace_entry_is_idempotent() {
        let (_home, registry) = test_registry();
        let dir = tempdir().unwrap();

        let entry1 = registry
            .ensure_workspace_entry(dir.path().to_path_buf())
            .unwrap();
        let entry2 = registry
            .ensure_workspace_entry(dir.path().to_path_buf())
            .unwrap();

        assert_eq!(entry1.workspace_id, entry2.workspace_id);
    }

    #[test]
    fn ensure_workspace_entry_rejects_legacy_random_id_without_migrating() {
        use holon_client::wire::WorkspaceRepairStatus;

        let (_home, registry) = test_registry();
        let dir = tempdir().unwrap();
        let anchor = dir.path().join("repo with 'quote");
        let legacy = WorkspaceEntry::new(
            "legacy-random-workspace-id",
            anchor.clone(),
            Some("legacy-workspace".into()),
        );
        registry
            .inner
            .host_storage
            .append_workspace_entry(&legacy)
            .unwrap();

        let error = registry.ensure_workspace_entry(anchor.clone()).unwrap_err();
        let expected_id = ids::deterministic_workspace_id(&anchor);
        assert!(
            error
                .to_string()
                .contains("unsupported legacy workspace ID"),
            "unexpected error: {error:#}"
        );
        assert!(
            error.to_string().contains(&expected_id),
            "error should identify the expected deterministic ID: {error:#}"
        );

        assert!(error.to_string().contains(&format!(
            "holon workspace repair '{}/repo with '\\''quote'",
            dir.path().display()
        )));
        assert_eq!(registry.workspace_entries().unwrap(), vec![legacy.clone()]);

        let config = registry.config();
        let db = registry.inner.host_storage.runtime_db().unwrap().unwrap();
        let repair = || {
            crate::runtime_db::workspace_repair::repair_workspace(
                &db,
                &config.data_dir,
                &config.default_agent_id,
                &anchor,
            )
            .unwrap()
        };
        let repaired = repair();
        assert_eq!(repaired.status, WorkspaceRepairStatus::Repaired);
        assert_eq!(repaired.changed_rows, 1);
        assert_eq!(
            repaired.old_workspace_id.as_deref(),
            Some(legacy.workspace_id.as_str())
        );
        assert_eq!(repaired.expected_workspace_id, expected_id);
        let current = WorkspaceEntry {
            workspace_id: expected_id,
            ..legacy
        };
        assert_eq!(registry.workspace_entries().unwrap(), vec![current.clone()]);
        let agent_rows: u32 = db
            .connection()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM agent_states", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            agent_rows, 0,
            "repair must not bind or select an agent workspace"
        );

        let unchanged = repair();
        assert_eq!(unchanged.status, WorkspaceRepairStatus::Unchanged);
        assert_eq!(unchanged.changed_rows, 0);
        assert_eq!(registry.ensure_workspace_entry(anchor).unwrap(), current);
    }

    #[test]
    fn ensure_workspace_entry_extracts_repo_name() {
        let (_home, registry) = test_registry();
        let dir = tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("my-repo-name")).unwrap();
        let repo_path = dir.path().join("my-repo-name");

        let entry = registry.ensure_workspace_entry(repo_path).unwrap();
        assert_eq!(entry.repo_name.as_deref(), Some("my-repo-name"));
    }

    #[test]
    fn ensure_workspace_entry_recognizes_agent_home_path() {
        let (_home, registry) = test_registry();
        let identity = registry.ensure_default_agent_identity().unwrap();
        let projection = registry
            .inner
            .host_storage
            .runtime_db()
            .unwrap()
            .unwrap()
            .agent_canonical_relations()
            .latest(&identity.agent_id)
            .unwrap()
            .unwrap();
        assert_eq!(
            projection.sources.durability,
            Some(crate::types::AgentCanonicalValueSource::Canonical)
        );
        assert_eq!(
            projection.sources.lifecycle_attachment,
            Some(crate::types::AgentCanonicalValueSource::Canonical)
        );
        assert_eq!(
            projection.sources.capability_policy,
            Some(crate::types::AgentCanonicalValueSource::Canonical)
        );
        assert_eq!(
            projection.sources.message_policy,
            Some(crate::types::AgentCanonicalValueSource::Canonical)
        );
        let agent_id = registry.config().default_agent_id.clone();
        let agent_home = registry.config().agent_root_dir().join(&agent_id);
        std::fs::create_dir_all(&agent_home).unwrap();

        let entry = registry.ensure_workspace_entry(agent_home.clone()).unwrap();

        assert_eq!(entry.workspace_id, agent_home_workspace_id(&agent_id));
        assert_eq!(entry.workspace_alias.as_deref(), Some("agent_home"));
        assert_eq!(entry.workspace_kind.as_deref(), Some("agent_home"));
        assert_eq!(entry.owner_agent_id.as_deref(), Some(agent_id.as_str()));
        assert_eq!(
            entry.workspace_id,
            registry
                .ensure_workspace_entry(agent_home)
                .unwrap()
                .workspace_id
        );
    }
}
