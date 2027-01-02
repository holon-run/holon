use super::*;

/// Explicit, one-shot ownership handoff of a prepared `RuntimeDb` together with
/// the held maintenance lease for the same process and database.
///
/// Intentionally neither `Clone` nor `Copy`: direct `serve` transfers ownership
/// once from pre-server storage preparation into `RuntimeHost` without
/// releasing or re-acquiring the maintenance lease.
#[derive(Debug)]
pub struct PreparedRuntimeStorage {
    runtime_db: RuntimeDb,
    maintenance_lease: crate::runtime_db::RuntimeDbLock,
    reader_config: crate::runtime_db::RuntimeDbReaderConfig,
}

impl PreparedRuntimeStorage {
    pub(crate) fn new(
        runtime_db: RuntimeDb,
        maintenance_lease: crate::runtime_db::RuntimeDbLock,
        reader_config: crate::runtime_db::RuntimeDbReaderConfig,
    ) -> Self {
        Self {
            runtime_db,
            maintenance_lease,
            reader_config,
        }
    }

    pub fn runtime_db_path(&self) -> &Path {
        self.runtime_db.path()
    }

    pub fn runtime_db_lock_path(&self) -> &Path {
        self.runtime_db.lock_path()
    }

    pub fn maintenance_lease_path(&self) -> &Path {
        self.maintenance_lease.path()
    }

    pub fn reader_config(&self) -> crate::runtime_db::RuntimeDbReaderConfig {
        self.reader_config
    }

    #[cfg(test)]
    pub(crate) fn runtime_db_for_tests(&self) -> &RuntimeDb {
        &self.runtime_db
    }
}

impl RuntimeHost {
    pub fn prepare_runtime_storage(config: &AppConfig) -> Result<()> {
        let lease =
            crate::runtime_db::RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())
                .context("pre-server preparation requires the daemon to be stopped")?;
        Self::prepare_runtime_storage_with_maintenance_lease(config, &lease)
    }

    pub fn prepare_runtime_storage_with_maintenance_lease(
        config: &AppConfig,
        lease: &crate::runtime_db::RuntimeDbLock,
    ) -> Result<()> {
        Self::prepare_runtime_storage_inner(config, lease, None, None).map(|_| ())
    }

    pub(crate) fn prepare_runtime_storage_for_daemon_startup_with_maintenance_lease(
        config: &AppConfig,
        lease: &crate::runtime_db::RuntimeDbLock,
        startup: &crate::startup::StartupObservation,
    ) -> Result<()> {
        Self::prepare_runtime_storage_inner(config, lease, Some(startup), None).map(|_| ())
    }

    pub(crate) fn prepare_runtime_storage_for_daemon_startup_in_scope(
        config: &AppConfig,
        lease: &crate::runtime_db::RuntimeDbLock,
        startup: &crate::startup::StartupObservation,
        scope: &crate::startup::StartupPhase,
    ) -> Result<()> {
        Self::prepare_runtime_storage_inner(config, lease, Some(startup), Some(scope)).map(|_| ())
    }

    pub(crate) fn prepare_runtime_storage_for_handoff_in_scope(
        config: &AppConfig,
        lease: &crate::runtime_db::RuntimeDbLock,
        startup: &crate::startup::StartupObservation,
        scope: &crate::startup::StartupPhase,
    ) -> Result<(RuntimeDb, crate::runtime_db::RuntimeDbReaderConfig)> {
        Self::prepare_runtime_storage_inner(config, lease, Some(startup), Some(scope))
    }

    fn prepare_runtime_storage_inner(
        config: &AppConfig,
        lease: &crate::runtime_db::RuntimeDbLock,
        startup: Option<&crate::startup::StartupObservation>,
        scope: Option<&crate::startup::StartupPhase>,
    ) -> Result<(RuntimeDb, crate::runtime_db::RuntimeDbReaderConfig)> {
        anyhow::ensure!(
            lease.path() == config.runtime_db_maintenance_lock_path(),
            "runtime maintenance lease path mismatch"
        );
        let reader_config = config.stored_config.runtime.db_readers.resolve()?;
        let runtime_db = RuntimeDb::open_and_migrate_with_reader_config_observed(
            config.runtime_db_path(),
            config.runtime_db_lock_path(),
            reader_config,
            scope,
            crate::runtime_db::RuntimeDbStartupCallSite::StoragePrepare,
        )
        .inspect_err(|error| {
            tracing::warn!(
                target: "holon::startup",
                runtime_db_path = %config.runtime_db_path().display(),
                error = %error,
                "could not open or migrate the runtime database during storage preparation"
            );
        })?;
        // The queue is shared even when no default agent resolves. Prepare a
        // projection over its full schema without reading queue entries.
        runtime_db
            .read_for_preparation(|tx| {
                tx.prepare(
                    "SELECT message_id, agent_id, priority, status, created_at, updated_at, payload_json
                     FROM queue_entries LIMIT 0",
                )?;
                Ok(())
            })
            .context("checking required queue_entries columns during storage preparation")?;
        // Pre-server preparation targets the *resolved* default agent. A fresh
        // install has no agent yet, so there is nothing to prepare for the
        // configured fallback id: doing so would seed runtime/index rows for a
        // phantom identity that never becomes a real agent (issue #3445).
        let registry = RuntimeRegistry::new(config.clone(), runtime_db.clone())?;
        let Some(agent_id) = registry.restore_default_agent_selection()? else {
            tracing::info!("skipping pre-server runtime preparation: no default agent configured");
            return Ok((runtime_db, reader_config));
        };
        let default_agent_span = scope.map(|s| s.child("storage_prepare.default_agent_prepare"));
        let result = RuntimeHandle::prepare_runtime_storage(
            agent_id.clone(),
            config.agent_root_dir().join(&agent_id),
            InitialWorkspaceBinding::Detached,
            runtime_db.clone(),
        );
        if let (Some(startup), Err(error)) = (startup, &result) {
            if let Some(failure) = Self::deferrable_default_constructor_failure(
                &config.default_agent_id,
                error,
                || {
                    runtime_db
                        .agent_identities()
                        .latest_for_mutation(&config.default_agent_id)
                },
            ) {
                // Only default_activation may re-check and record the isolation.
                let detail_code = (failure.kind
                    == crate::runtime_db::input_evidence_snapshot::ConstructorQuarantineSource::StrictInputEvidenceReferenceMissing)
                    .then_some("input_evidence_reference_missing");
                tracing::warn!(
                    target: "holon::daemon::lifecycle",
                    startup_id = %startup.startup_id,
                    agent_id = %failure.agent_id,
                    incarnation = failure.incarnation,
                    detail_code,
                    "deferred to default_activation"
                );
                if let Some(span) = default_agent_span {
                    span.counters().add_failed(1);
                    span.finish(&result);
                }
                return Ok((runtime_db, reader_config));
            }
        }
        if let Some(span) = default_agent_span {
            if result.is_err() {
                span.counters().add_failed(1);
            }
            span.finish(&result);
        }
        result?;
        Ok((runtime_db, reader_config))
    }

    pub(super) fn deferrable_default_constructor_failure<'a>(
        configured_default: &str,
        error: &'a anyhow::Error,
        read_identity: impl FnOnce() -> Result<Option<AgentIdentityRecord>>,
    ) -> Option<&'a crate::runtime::AgentRecoveryConstructorQuarantine> {
        use crate::runtime_db::{
            input_evidence_snapshot::ConstructorQuarantineSource, persistence_certainty,
            PersistenceCertainty,
        };
        let failure = crate::runtime::AgentRecoveryConstructorQuarantine::from_error(error)?;
        if failure.agent_id != configured_default {
            return None;
        }
        match failure.kind {
            ConstructorQuarantineSource::StrictInputEvidenceReferenceMissing
                if persistence_certainty(error)
                    == Some(PersistenceCertainty::DefinitelyNotCommitted) => {}
            ConstructorQuarantineSource::WorkProjectionConflict
            | ConstructorQuarantineSource::TaskProjectionConflict => {}
            _ => return None,
        }
        let identity = read_identity().ok()??;
        (identity.agent_id == configured_default
            && identity.status == AgentRegistryStatus::Active
            && identity.incarnation == failure.incarnation)
            .then_some(failure)
    }

    fn validate_prepared_storage(
        config: &AppConfig,
        prepared: &PreparedRuntimeStorage,
    ) -> Result<()> {
        anyhow::ensure!(
            prepared.runtime_db.path() == config.runtime_db_path(),
            "prepared runtime database path mismatch"
        );
        anyhow::ensure!(
            prepared.runtime_db.lock_path() == config.runtime_db_lock_path(),
            "prepared runtime database lock path mismatch"
        );
        anyhow::ensure!(
            prepared.maintenance_lease.path() == config.runtime_db_maintenance_lock_path(),
            "runtime maintenance lease path mismatch"
        );
        let expected_readers = config.stored_config.runtime.db_readers.resolve()?;
        anyhow::ensure!(
            prepared.reader_config == expected_readers
                && prepared.runtime_db.ordinary_reader_capacity()
                    == expected_readers.ordinary_max_connections()
                && prepared.runtime_db.preparation_reader_capacity()
                    == expected_readers.preparation_max_connections(),
            "prepared runtime database reader pool config mismatch"
        );
        prepared.runtime_db.verify_prepared_for_host_handoff()?;
        Ok(())
    }

    pub fn new(config: AppConfig) -> Result<Self> {
        if config.bootstrap_mode_enabled() {
            return Self::new_inner_with_bootstrap_provider(config);
        }
        let _ = build_provider_from_config(&config)?;
        Self::new_inner(config, None)
    }

    pub fn new_for_daemon_startup(
        config: AppConfig,
        startup: &crate::startup::StartupObservation,
    ) -> Result<Self> {
        let scope = startup.scope("host_init");
        let result = if config.bootstrap_mode_enabled() {
            Self::new_inner_with_event_bus_capacity_and_bootstrap_observed(
                config,
                Some(Arc::new(BootstrapProvider)),
                1024,
                true,
                Some(&scope),
                None,
            )
        } else {
            build_provider_from_config(&config).and_then(|_| {
                Self::new_inner_with_event_bus_capacity_and_bootstrap_observed(
                    config,
                    None,
                    1024,
                    false,
                    Some(&scope),
                    None,
                )
            })
        };
        scope.finish(&result);
        result
    }

    /// Construct the daemon `RuntimeHost` by consuming a one-shot
    /// [`PreparedRuntimeStorage`] handed off from pre-server preparation in the
    /// same process.
    ///
    /// Never falls back to reopening or re-migrating the database on error; if
    /// validation or host construction fails, the handed-off database and
    /// maintenance lease are dropped and released immediately.
    pub fn new_for_daemon_startup_with_prepared_storage(
        config: AppConfig,
        startup: &crate::startup::StartupObservation,
        prepared: PreparedRuntimeStorage,
    ) -> Result<Self> {
        let scope = startup.scope("host_init");
        let result = Self::validate_prepared_storage(&config, &prepared).and_then(|()| {
            if config.bootstrap_mode_enabled() {
                Self::new_inner_with_event_bus_capacity_and_bootstrap_observed(
                    config,
                    Some(Arc::new(BootstrapProvider)),
                    1024,
                    true,
                    Some(&scope),
                    Some(prepared),
                )
            } else {
                build_provider_from_config(&config).and_then(|_| {
                    Self::new_inner_with_event_bus_capacity_and_bootstrap_observed(
                        config,
                        None,
                        1024,
                        false,
                        Some(&scope),
                        Some(prepared),
                    )
                })
            }
        });
        scope.finish(&result);
        result
    }

    #[cfg(test)]
    pub(crate) fn new_with_provider_for_daemon_startup(
        config: AppConfig,
        provider: Arc<dyn AgentProvider>,
        startup: &crate::startup::StartupObservation,
    ) -> Result<(Self, crate::startup::StartupPhaseSummary)> {
        let scope = startup.scope("host_init");
        let result = Self::new_inner_with_event_bus_capacity_and_bootstrap_observed(
            config,
            Some(provider),
            1024,
            false,
            Some(&scope),
            None,
        );
        let summary = scope.finish_with_summary(&result);
        Ok((result?, summary))
    }

    #[cfg(test)]
    pub(crate) fn new_with_provider_for_daemon_startup_with_prepared_storage(
        config: AppConfig,
        provider: Arc<dyn AgentProvider>,
        startup: &crate::startup::StartupObservation,
        prepared: PreparedRuntimeStorage,
    ) -> Result<(Self, crate::startup::StartupPhaseSummary)> {
        let scope = startup.scope("host_init");
        let result = Self::validate_prepared_storage(&config, &prepared).and_then(|()| {
            Self::new_inner_with_event_bus_capacity_and_bootstrap_observed(
                config,
                Some(provider),
                1024,
                false,
                Some(&scope),
                Some(prepared),
            )
        });
        let summary = scope.finish_with_summary(&result);
        Ok((result?, summary))
    }

    pub fn new_with_provider(config: AppConfig, provider: Arc<dyn AgentProvider>) -> Result<Self> {
        Self::new_inner(config, Some(provider))
    }

    #[doc(hidden)]
    pub fn new_with_provider_and_event_bus_capacity_for_test(
        config: AppConfig,
        provider: Arc<dyn AgentProvider>,
        event_bus_capacity: usize,
    ) -> Result<Self> {
        Self::new_inner_with_event_bus_capacity(config, Some(provider), event_bus_capacity)
    }

    fn new_inner(
        config: AppConfig,
        static_provider: Option<Arc<dyn AgentProvider>>,
    ) -> Result<Self> {
        Self::new_inner_with_event_bus_capacity_and_bootstrap_observed(
            config,
            static_provider,
            1024,
            false,
            None,
            None,
        )
    }

    fn new_inner_with_event_bus_capacity(
        config: AppConfig,
        static_provider: Option<Arc<dyn AgentProvider>>,
        event_bus_capacity: usize,
    ) -> Result<Self> {
        Self::new_inner_with_event_bus_capacity_and_bootstrap_observed(
            config,
            static_provider,
            event_bus_capacity,
            false,
            None,
            None,
        )
    }

    fn new_inner_with_bootstrap_provider(config: AppConfig) -> Result<Self> {
        Self::new_inner_with_event_bus_capacity_and_bootstrap_observed(
            config,
            Some(Arc::new(BootstrapProvider)),
            1024,
            true,
            None,
            None,
        )
    }

    fn new_inner_with_event_bus_capacity_and_bootstrap_observed(
        config: AppConfig,
        static_provider: Option<Arc<dyn AgentProvider>>,
        event_bus_capacity: usize,
        bootstrap_provider_active: bool,
        scope: Option<&crate::startup::StartupPhase>,
        prepared_storage: Option<PreparedRuntimeStorage>,
    ) -> Result<Self> {
        let input_evidence_budget =
            crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger::new(
                config.stored_config.runtime.state_memory.resolve()?,
            )?;
        let (runtime_db, runtime_db_maintenance_lock) = match prepared_storage {
            Some(prepared) => {
                Self::validate_prepared_storage(&config, &prepared)?;
                (prepared.runtime_db, Some(prepared.maintenance_lease))
            }
            None => (
                RuntimeDb::open_and_migrate_with_reader_config_observed(
                    config.runtime_db_path(),
                    config.runtime_db_lock_path(),
                    config.stored_config.runtime.db_readers.resolve()?,
                    scope,
                    crate::runtime_db::RuntimeDbStartupCallSite::HostInit,
                )?,
                None,
            ),
        };
        let acp_model_cache_path = config.acp_model_cache_path();
        let registry = RuntimeRegistry::new(config, runtime_db.clone())?;
        registry.restore_default_agent_selection()?;
        let mutation_owners = MutationOwnerRegistry::with_agent_list(
            crate::runtime::agent_list_projection::AgentListProjectionSource::new(
                runtime_db.clone(),
                registry.clone(),
                crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger::new(
                    input_evidence_budget.limits(),
                )?,
            ),
        );
        let (runtime_recovery_tx, runtime_recovery_rx) = mpsc::unbounded_channel();
        let mcp_host = crate::mcp::McpHostState::for_home(&registry.config().home_dir);
        let host = Self {
            inner: Arc::new(HostInner {
                registry,
                runtime_db,
                roster_attention: Default::default(),
                inbox: Arc::default(),
                inbox_pruner: Default::default(),
                inbox_wake_notify: Arc::new(Notify::new()),
                inbox_wake_token: CancellationToken::new(),
                inbox_wake_handle: Mutex::new(None),
                mcp_host,
                session_activity: Arc::new(Default::default()),
                session_activity_token: CancellationToken::new(),
                session_activity_handle: Mutex::new(None),
                event_bus: EventBus::new(event_bus_capacity),
                memory_index_notify: Arc::new(Notify::new()),
                daemon_indexer_token: CancellationToken::new(),
                daemon_indexer_handle: Mutex::new(None),
                daemon_retention_token: CancellationToken::new(),
                daemon_retention_handle: Mutex::new(None),
                daemon_deletion_token: CancellationToken::new(),
                deletion_worker_epoch: uuid::Uuid::new_v4().to_string(),
                daemon_deletion_notify: Arc::new(Notify::new()),
                daemon_deletion_handle: Mutex::new(None),
                agent_home_cleanup_lock: AsyncMutex::new(()),
                deletion_commands: Default::default(),
                runtime_db_maintenance_lock: Mutex::new(runtime_db_maintenance_lock),
                startup_recovery_report: Mutex::new(Default::default()),
                startup_dispatch: Default::default(),
                startup_progress: std::sync::RwLock::new(None),
                task_stop_supervisor: Default::default(),
                skills_registry: Arc::new(RwLock::new(SkillsRegistry::new())),
                context_resources: Arc::new(context_resources::ContextResources::new()?),
                static_provider: Mutex::new(static_provider),
                acp_model_refresh: Default::default(),
                acp_model_cache: Arc::new(
                    crate::runtime::acp_model_cache::AcpModelDiscoveryCache::open(
                        acp_model_cache_path,
                    ),
                ),
                workspace_state_git_cache: Arc::new(
                    crate::runtime::workspace_git_cache::WorkspaceStateGitCache::new(),
                ),
                #[cfg(all(test, holon_lib_test_shard = "a"))]
                acp_smoke: Mutex::new(None),
                #[cfg(test)]
                spawn_child_error: Mutex::new(None),
                #[cfg(test)]
                spawn_child_fault: Mutex::new(None),
                #[cfg(test)]
                runtime_constructor_gate: Mutex::new(None),
                #[cfg(test)]
                clock_recovery_dispatch_gates: Mutex::new(BTreeMap::new()),
                #[cfg(test)]
                bootstrap_inactive_queue_before_commit_hooks: Mutex::new(BTreeMap::new()),
                #[cfg(test)]
                startup_recovery_agent_timeout_override: Mutex::new(None),
                #[cfg(any(
                    all(test, any(holon_lib_test_shard = "d", holon_lib_test_shard = "core-b")),
                    feature = "http-test-support"
                ))]
                test_constructor_outcomes: Mutex::new(BTreeMap::new()),
                #[cfg(any(test, feature = "http-test-support"))]
                post_commit_fault_hooks: Mutex::new(BTreeMap::new()),
                #[cfg(any(test, feature = "http-test-support"))]
                post_commit_quarantine_fencing_faults: Mutex::new(BTreeMap::new()),
                #[cfg(any(test, feature = "http-test-support"))]
                runtime_bootstrap_hold_gates: Mutex::new(BTreeMap::new()),
                bootstrap_provider_active: AtomicBool::new(bootstrap_provider_active),
                bootstrap_ready_notify: Notify::new(),
                runtimes: RwLock::new(HostRuntimeRegistry {
                    phase: HostRuntimePhase::Open,
                    ever_activated: false,
                    agents: BTreeMap::new(),
                    constructing: BTreeMap::new(),
                    unloading_mutations: BTreeMap::new(),
                    unloading_exits: BTreeMap::new(),
                    temporary_runtimes: BTreeMap::new(),
                    next_generation: 1,
                    recovering: HashMap::new(),
                    quarantines: Default::default(),
                }),
                shutdown_operation: Mutex::new(None),
                mutation_owners,
                input_evidence_budget,
                external_mutation_tasks: Mutex::new(Vec::new()),
                #[cfg(test)]
                external_publication_fault: AtomicBool::new(false),
                #[cfg(test)]
                startup_cold_publication_error: AtomicBool::new(false),
                #[cfg(any(test, feature = "http-test-support"))]
                parent_deletion_admission_hook: Mutex::new(None),
                #[cfg(any(test, feature = "http-test-support"))]
                public_deletion_test_hook: Mutex::new(None),
                #[cfg(any(test, feature = "http-test-support"))]
                deletion_coordinator_phase_hook: Mutex::new(None),
                #[cfg(any(test, feature = "http-test-support"))]
                promote_before_commit_fault: AtomicBool::new(false),
                #[cfg(any(test, feature = "http-test-support"))]
                force_delete_fail_audit_once: std::sync::atomic::AtomicBool::new(false),
                #[cfg(any(test, feature = "http-test-support"))]
                detail_native_model_summary_fault: Mutex::new(None),
                runtime_recovery_tx,
                runtime_recovery_rx: Mutex::new(Some(runtime_recovery_rx)),
                runtime_recovery_token: CancellationToken::new(),
                runtime_recovery_handle: Mutex::new(None),
                task_result_wakes: std::sync::Mutex::new(std::collections::VecDeque::new()),
                task_result_wake_notify: Notify::new(),
                task_result_wake_token: CancellationToken::new(),
                task_result_wake_coordinator: Mutex::new(None),
                config_reload_requested_generation: AtomicU64::new(0),
                config_reload_completed_generation: AtomicU64::new(0),
                config_reload_state: AtomicU8::new(CONFIG_RELOAD_IDLE),
                config_reload_last_error: Mutex::new(None),
                config_reload_closed: AtomicBool::new(false),
                config_reload_token: CancellationToken::new(),
                config_reload_handle: Mutex::new(None),
                config_reload_notify: Notify::new(),
                bootstrap_locks: Mutex::new(HashMap::new()),
                bootstrap_handoff_lock: AsyncMutex::new(()),
                cold_activation_gates: Mutex::new(HashMap::new()),
                bootstrap_reconcile_waiters: Mutex::new(HashMap::new()),
                runtime_operations: Mutex::new(HostRuntimeOperations {
                    closing: false,
                    tasks: JoinSet::new(),
                }),
                runtime_operations_token: CancellationToken::new(),
                runtime_shutdown_lock: AsyncMutex::new(()),
            }),
        };
        host.ensure_legacy_public_agent_bootstraps()?;
        host.refresh_agent_list()?;
        Ok(host)
    }

    pub fn config(&self) -> Arc<AppConfig> {
        self.inner.registry.config()
    }

    pub fn runtime_db(&self) -> &RuntimeDb {
        &self.inner.runtime_db
    }

    // The only in-crate caller is the deletion lock-window regression, which compiles in
    // shard `d` with the rest of `deletion/tests.rs`.
    #[cfg(any(all(test, holon_lib_test_shard = "d"), feature = "http-test-support"))]
    pub fn configure_reader_pool_for_tests(
        &mut self,
        capacity: u32,
        budget: Duration,
    ) -> Result<()> {
        Arc::get_mut(&mut self.inner)
            .context("configure test readers before sharing the host")?
            .runtime_db
            .configure_reader_pool_for_tests(capacity, budget)
    }

    pub fn skills_registry(&self) -> Arc<RwLock<SkillsRegistry>> {
        self.inner.skills_registry.clone()
    }

    pub fn agent_storage(&self, agent_id: &str) -> Result<AppStorage> {
        let storage = AppStorage::new_for_agent(
            self.agent_data_dir(agent_id),
            agent_id.to_string(),
            self.runtime_db().clone(),
        )?;
        storage.enable_event_bus(self.inner.event_bus.clone())?;
        storage.enable_memory_index_notify(self.inner.memory_index_notify.clone())?;
        Ok(storage)
    }

    pub fn subscribe_events(&self) -> tokio::sync::broadcast::Receiver<PublishedAuditEvent> {
        self.inner.event_bus.subscribe()
    }

    pub(super) fn agent_storage_read_only(&self, agent_id: &str) -> Result<AppStorage> {
        let storage = AppStorage::open_read_only_for_agent(
            self.agent_data_dir(agent_id),
            agent_id.to_string(),
            self.runtime_db().clone(),
        )?;
        Ok(storage)
    }

    pub(crate) fn bridge(&self) -> RuntimeHostBridge {
        RuntimeHostBridge {
            inner: Arc::downgrade(&self.inner),
            owner_activation: None,
        }
    }
}

#[cfg(all(test, any(holon_lib_test_shard = "d", holon_lib_test_shard = "core-b")))]
mod startup_observation_tests;
