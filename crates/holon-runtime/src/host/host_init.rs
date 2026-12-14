use super::*;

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
        Self::prepare_runtime_storage_inner(config, lease, None, None)
    }

    pub(crate) fn prepare_runtime_storage_for_daemon_startup_with_maintenance_lease(
        config: &AppConfig,
        lease: &crate::runtime_db::RuntimeDbLock,
        startup: &crate::startup::StartupObservation,
    ) -> Result<()> {
        Self::prepare_runtime_storage_inner(config, lease, Some(startup), None)
    }

    pub(crate) fn prepare_runtime_storage_for_daemon_startup_in_scope(
        config: &AppConfig,
        lease: &crate::runtime_db::RuntimeDbLock,
        startup: &crate::startup::StartupObservation,
        scope: &crate::startup::StartupPhase,
    ) -> Result<()> {
        Self::prepare_runtime_storage_inner(config, lease, Some(startup), Some(scope))
    }

    fn prepare_runtime_storage_inner(
        config: &AppConfig,
        lease: &crate::runtime_db::RuntimeDbLock,
        startup: Option<&crate::startup::StartupObservation>,
        scope: Option<&crate::startup::StartupPhase>,
    ) -> Result<()> {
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
            return Ok(());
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
                return Ok(());
            }
        }
        if let Some(span) = default_agent_span {
            if result.is_err() {
                span.counters().add_failed(1);
            }
            span.finish(&result);
        }
        result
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
            )
        } else {
            build_provider_from_config(&config).and_then(|_| {
                Self::new_inner_with_event_bus_capacity_and_bootstrap_observed(
                    config,
                    None,
                    1024,
                    false,
                    Some(&scope),
                )
            })
        };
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
        );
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
        )
    }

    fn new_inner_with_bootstrap_provider(config: AppConfig) -> Result<Self> {
        Self::new_inner_with_event_bus_capacity_and_bootstrap_observed(
            config,
            Some(Arc::new(BootstrapProvider)),
            1024,
            true,
            None,
        )
    }

    fn new_inner_with_event_bus_capacity_and_bootstrap_observed(
        config: AppConfig,
        static_provider: Option<Arc<dyn AgentProvider>>,
        event_bus_capacity: usize,
        bootstrap_provider_active: bool,
        scope: Option<&crate::startup::StartupPhase>,
    ) -> Result<Self> {
        let input_evidence_budget =
            crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger::new(
                config.stored_config.runtime.state_memory.resolve()?,
            )?;
        let runtime_db = RuntimeDb::open_and_migrate_with_reader_config_observed(
            config.runtime_db_path(),
            config.runtime_db_lock_path(),
            config.stored_config.runtime.db_readers.resolve()?,
            scope,
            crate::runtime_db::RuntimeDbStartupCallSite::HostInit,
        )?;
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
                mcp_host: crate::mcp::McpHostState::default(),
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
                daemon_deletion_notify: Arc::new(Notify::new()),
                daemon_deletion_handle: Mutex::new(None),
                agent_home_cleanup_lock: AsyncMutex::new(()),
                runtime_db_maintenance_lock: Mutex::new(None),
                startup_recovery_report: Mutex::new(Default::default()),
                startup_dispatch: Default::default(),
                startup_progress: std::sync::RwLock::new(None),
                task_stop_supervisor: Default::default(),
                skills_registry: Arc::new(RwLock::new(SkillsRegistry::new())),
                context_resources: Arc::new(context_resources::ContextResources::new()?),
                static_provider: Mutex::new(static_provider),
                acp_model_refresh: Default::default(),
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
                startup_recovery_agent_timeout_override: Mutex::new(None),
                #[cfg(any(
                    all(test, any(holon_lib_test_shard = "d", holon_lib_test_shard = "core-b")),
                    feature = "http-test-support"
                ))]
                test_constructor_outcomes: Mutex::new(BTreeMap::new()),
                bootstrap_provider_active: AtomicBool::new(bootstrap_provider_active),
                bootstrap_ready_notify: Notify::new(),
                runtimes: RwLock::new(HostRuntimeRegistry {
                    phase: HostRuntimePhase::Open,
                    ever_activated: false,
                    agents: BTreeMap::new(),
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
                detail_native_model_summary_fault: Mutex::new(None),
                runtime_recovery_tx,
                runtime_recovery_rx: Mutex::new(Some(runtime_recovery_rx)),
                runtime_recovery_token: CancellationToken::new(),
                runtime_recovery_handle: Mutex::new(None),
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

    #[cfg(any(all(test, holon_lib_test_shard = "c"), feature = "http-test-support"))]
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
mod startup_observation_tests {
    use std::io::{self, Write};
    use std::sync::{Arc, Mutex};

    use anyhow::Result;

    use super::*;
    use crate::{
        daemon::prepare_runtime_before_server_observed_with_maintenance_lease,
        provider::StubProvider,
        runtime_db::RuntimeDbLock,
        startup::{ManualStartupClock, StartupObservation},
        types::{AgentKind, AgentOwnership, AgentProfilePreset, AgentVisibility},
    };

    struct CaptureWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for CaptureWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn capture_tracing<T>(f: impl FnOnce() -> T) -> (T, String) {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let writer_buf = buffer.clone();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_writer(move || CaptureWriter(writer_buf.clone()))
            .finish();
        let result = tracing::subscriber::with_default(subscriber, f);
        let logs = String::from_utf8(buffer.lock().unwrap().clone()).unwrap();
        (result, logs)
    }

    fn test_config(home: &tempfile::TempDir) -> Result<AppConfig> {
        fs::write(
            home.path().join("config.json"),
            r#"{"model":{"default":"openai/gpt-5.4"}}"#,
        )?;
        let mut config = AppConfig::load_with_home(Some(home.path().to_path_buf()))?;
        config.workspace_dir = home.path().join("workspace");
        fs::create_dir_all(&config.workspace_dir)?;
        Ok(config)
    }

    fn find_line<'a>(logs: &'a str, phase: &str, state: &str) -> Option<&'a str> {
        logs.lines().find(|line| {
            line.contains(&format!("phase=\"{phase}\""))
                && line.contains(&format!("state=\"{state}\""))
        })
    }

    #[test]
    fn storage_prepare_and_host_init_distinguish_call_sites_and_default_agent_execution(
    ) -> Result<()> {
        let home = tempfile::tempdir()?;
        let config = test_config(&home)?;
        let lease = RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())?;

        // 1. Fresh DB without default agent: schema_migrate runs, default_agent_prepare is unexecuted.
        let clock = ManualStartupClock::new();
        let events = Arc::new(Mutex::new(Vec::<(&'static str, &'static str)>::new()));
        let listener_clock = clock.clone();
        let listener_events = events.clone();
        let startup = StartupObservation::with_id("startup-fresh-db".into())
            .with_clock(clock.clone())
            .with_phase_listener(Arc::new(move |phase, state| {
                listener_events.lock().unwrap().push((phase, state));
                if state == "started" {
                    let delta = match phase {
                        "storage_prepare" => 4,
                        "storage_prepare.db_open_lock" => 11,
                        "storage_prepare.schema_migrate" => 23,
                        "storage_prepare.legacy_dispatch_backfill" => 5,
                        "storage_prepare.metadata_compat" => 7,
                        "storage_prepare.observer_verify" => 3,
                        "storage_prepare.protection_init" => 2,
                        _ => 0,
                    };
                    listener_clock.advance_ms(delta);
                }
            }));

        let (res, fresh_logs) = capture_tracing(|| {
            prepare_runtime_before_server_observed_with_maintenance_lease(&config, &startup, &lease)
        });
        res?;

        let storage_counters = find_line(&fresh_logs, "storage_prepare", "counters")
            .expect("storage_prepare counters");
        assert!(
            storage_counters.contains("elapsed_ms=55")
                && storage_counters.contains("attributed_ms=51")
                && storage_counters.contains("unattributed_ms=4")
                && storage_counters.contains("failed=0"),
            "{storage_counters}"
        );
        let schema_counters = find_line(&fresh_logs, "storage_prepare.schema_migrate", "counters")
            .expect("schema_migrate counters");
        assert!(
            schema_counters.contains("elapsed_ms=23")
                && schema_counters.contains("skipped=0")
                && !schema_counters.contains("candidates=0"),
            "{schema_counters}"
        );
        assert!(
            find_line(&fresh_logs, "storage_prepare.default_agent_prepare", "started").is_none(),
            "fresh install without default agent must leave default_agent_prepare unexecuted:\n{fresh_logs}"
        );
        let recorded = events.lock().unwrap().clone();
        let started_phases: Vec<&'static str> = recorded
            .iter()
            .filter_map(|(phase, state)| (*state == "started").then_some(*phase))
            .collect();
        assert_eq!(
            started_phases,
            vec![
                "storage_prepare",
                "storage_prepare.db_open_lock",
                "storage_prepare.schema_migrate",
                "storage_prepare.legacy_dispatch_backfill",
                "storage_prepare.metadata_compat",
                "storage_prepare.observer_verify",
                "storage_prepare.protection_init",
            ]
        );

        // 2. Reopen with no migration and frozen 0ms clock: executed phases report elapsed_ms=0,
        // schema_migrate reports skipped=1, and default_agent_prepare remains unexecuted.
        let frozen_startup = StartupObservation::with_id("startup-noop-db".into())
            .with_clock(ManualStartupClock::new());
        let (res, noop_logs) = capture_tracing(|| {
            prepare_runtime_before_server_observed_with_maintenance_lease(
                &config,
                &frozen_startup,
                &lease,
            )
        });
        res?;
        for phase in [
            "storage_prepare.db_open_lock",
            "storage_prepare.schema_migrate",
            "storage_prepare.legacy_dispatch_backfill",
            "storage_prepare.metadata_compat",
            "storage_prepare.observer_verify",
            "storage_prepare.protection_init",
        ] {
            let line = find_line(&noop_logs, phase, "finished")
                .unwrap_or_else(|| panic!("missing finished for {phase}:\n{noop_logs}"));
            assert!(
                line.contains("outcome=\"ok\"") && line.contains("elapsed_ms=0"),
                "{line}"
            );
        }
        let noop_schema = find_line(&noop_logs, "storage_prepare.schema_migrate", "counters")
            .expect("noop schema counters");
        assert!(
            noop_schema.contains("candidates=0") && noop_schema.contains("skipped=1"),
            "{noop_schema}"
        );
        assert!(
            !noop_logs.contains("runtime schema backup timings")
                && !noop_logs.contains("finished runtime database migration"),
            "no-migration path must not run backup or migrations:\n{noop_logs}"
        );
        assert!(
            find_line(
                &noop_logs,
                "storage_prepare.default_agent_prepare",
                "started"
            )
            .is_none(),
            "{noop_logs}"
        );

        // 3. Seed a default agent identity, then run storage_prepare and host_init under one startup_id.
        {
            let db = RuntimeDb::open_and_migrate(
                config.runtime_db_path(),
                config.runtime_db_lock_path(),
            )?;
            let identity = AgentIdentityRecord::new(
                &config.default_agent_id,
                AgentKind::Named,
                AgentVisibility::Public,
                AgentOwnership::SelfOwned,
                AgentProfilePreset::PublicNamed,
                None,
                None,
            );
            db.agent_identities()
                .create_with_relations(&identity, &Default::default())?;
        }

        let shared_clock = ManualStartupClock::new();
        let shared_listener_clock = shared_clock.clone();
        let shared_startup = StartupObservation::with_id("startup-shared-boot".into())
            .with_clock(shared_clock)
            .with_phase_listener(Arc::new(move |phase, state| {
                if state == "started" {
                    let delta = match phase {
                        "storage_prepare.default_agent_prepare" => 13,
                        "host_init" => 2,
                        "host_init.db_open_lock" => 6,
                        "host_init.schema_migrate" => 1,
                        "host_init.legacy_dispatch_backfill" => 2,
                        "host_init.metadata_compat" => 3,
                        "host_init.observer_verify" => 4,
                        "host_init.protection_init" => 5,
                        _ => 0,
                    };
                    shared_listener_clock.advance_ms(delta);
                }
            }));
        let (prep_res, prep_logs) = capture_tracing(|| {
            prepare_runtime_before_server_observed_with_maintenance_lease(
                &config,
                &shared_startup,
                &lease,
            )
        });
        prep_res?;
        let default_prep = find_line(
            &prep_logs,
            "storage_prepare.default_agent_prepare",
            "finished",
        )
        .expect("default_agent_prepare executed");
        assert!(
            default_prep.contains("startup_id=startup-shared-boot")
                && default_prep.contains("outcome=\"ok\"")
                && default_prep.contains("elapsed_ms=13"),
            "{default_prep}"
        );
        assert!(
            !prep_logs
                .lines()
                .any(|line| { line.contains("holon::startup") && line.contains("agent_id=") }),
            "storage_prepare startup logs must not emit agent_id:\n{prep_logs}"
        );

        drop(lease);
        let (host_res, host_logs) = capture_tracing(|| {
            RuntimeHost::new_with_provider_for_daemon_startup(
                config.clone(),
                Arc::new(StubProvider::new("unused")),
                &shared_startup,
            )
        });
        let (_host, host_summary) = host_res?;
        assert_eq!(host_summary.elapsed_ms, 23);
        assert_eq!(host_summary.attributed_ms, 21);
        for phase in [
            "host_init.db_open_lock",
            "host_init.schema_migrate",
            "host_init.legacy_dispatch_backfill",
            "host_init.metadata_compat",
            "host_init.observer_verify",
            "host_init.protection_init",
        ] {
            let line = find_line(&host_logs, phase, "finished")
                .unwrap_or_else(|| panic!("missing {phase}:\n{host_logs}"));
            assert!(
                line.contains("startup_id=startup-shared-boot") && line.contains("outcome=\"ok\""),
                "{line}"
            );
        }
        assert!(
            !host_logs.contains("default_agent_prepare") && !host_logs.contains("storage_prepare."),
            "host_init must use host_init.* phases only:\n{host_logs}"
        );
        assert!(
            !host_logs
                .lines()
                .any(|line| { line.contains("holon::startup") && line.contains("agent_id=") }),
            "host_init startup logs must not emit agent_id:\n{host_logs}"
        );
        Ok(())
    }

    #[test]
    fn storage_prepare_migration_needed_reuses_backup_and_migration_timings_without_double_counting(
    ) -> Result<()> {
        let home = tempfile::tempdir()?;
        let config = test_config(&home)?;
        // Seed a current DB, then rewind the latest idempotent migration (v138) so
        // reopening triggers a real cross-version backup + migration.
        {
            let db = RuntimeDb::open_and_migrate(
                config.runtime_db_path(),
                config.runtime_db_lock_path(),
            )?;
            db.connection()?
                .execute("DELETE FROM schema_migrations WHERE version = 138", [])?;
        }

        let lease = RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())?;
        let clock = ManualStartupClock::new();
        let listener_clock = clock.clone();
        let startup = StartupObservation::with_id("startup-upgrade".into())
            .with_clock(clock)
            .with_phase_listener(Arc::new(move |phase, state| {
                if state == "started" {
                    let delta = match phase {
                        "storage_prepare" => 3,
                        "storage_prepare.db_open_lock" => 4,
                        "storage_prepare.schema_migrate" => 30,
                        "storage_prepare.legacy_dispatch_backfill" => 2,
                        "storage_prepare.metadata_compat" => 5,
                        "storage_prepare.observer_verify" => 6,
                        "storage_prepare.protection_init" => 1,
                        _ => 0,
                    };
                    listener_clock.advance_ms(delta);
                }
            }));

        let (res, logs) = capture_tracing(|| {
            prepare_runtime_before_server_observed_with_maintenance_lease(&config, &startup, &lease)
        });
        res?;

        assert!(
            logs.contains("runtime schema backup timings"),
            "cross-version upgrade must emit existing backup timing log:\n{logs}"
        );
        assert!(
            logs.contains("finished runtime database migration")
                && logs.contains("migration_version=138"),
            "cross-version upgrade must emit existing migration timing log:\n{logs}"
        );
        let schema_counters = find_line(&logs, "storage_prepare.schema_migrate", "counters")
            .expect("schema_migrate counters");
        assert!(
            schema_counters.contains("elapsed_ms=30")
                && schema_counters.contains("candidates=1")
                && schema_counters.contains("skipped=0")
                && schema_counters.contains("failed=0"),
            "{schema_counters}"
        );
        // Parent attributes the 6 child steps exactly once (4+30+2+5+6+1 = 48); backup and
        // migration timings are not double-counted.
        let parent_counters =
            find_line(&logs, "storage_prepare", "counters").expect("storage_prepare counters");
        assert!(
            parent_counters.contains("elapsed_ms=51")
                && parent_counters.contains("attributed_ms=48")
                && parent_counters.contains("unattributed_ms=3"),
            "{parent_counters}"
        );
        Ok(())
    }

    #[test]
    fn storage_prepare_injected_failures_locate_failing_step_and_skip_subsequent_steps(
    ) -> Result<()> {
        // Case 1: migration failure (schema_migrations name mismatch on v138).
        {
            let home = tempfile::tempdir()?;
            let config = test_config(&home)?;
            {
                let db = RuntimeDb::open_and_migrate(
                    config.runtime_db_path(),
                    config.runtime_db_lock_path(),
                )?;
                db.connection()?.execute(
                    "UPDATE schema_migrations SET name = 'corrupted_migration_name' WHERE version = 138",
                    [],
                )?;
            }
            let lease = RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())?;
            let startup = StartupObservation::with_id("startup-fail-migrate".into())
                .with_clock(ManualStartupClock::new());
            let (res, logs) = capture_tracing(|| {
                prepare_runtime_before_server_observed_with_maintenance_lease(
                    &config, &startup, &lease,
                )
            });
            assert!(res.is_err(), "corrupted migration name must fail");

            let open_finished = find_line(&logs, "storage_prepare.db_open_lock", "finished")
                .expect("db_open_lock finished");
            assert!(open_finished.contains("outcome=\"ok\""), "{open_finished}");

            let schema_finished = find_line(&logs, "storage_prepare.schema_migrate", "finished")
                .expect("schema_migrate finished");
            assert!(
                schema_finished.contains("outcome=\"error\"")
                    && schema_finished.contains("error_class=\"storage_prepare.schema_migrate\""),
                "{schema_finished}"
            );
            let schema_counters = find_line(&logs, "storage_prepare.schema_migrate", "counters")
                .expect("schema_migrate counters");
            assert!(schema_counters.contains("failed=1"), "{schema_counters}");

            for skipped_phase in [
                "storage_prepare.legacy_dispatch_backfill",
                "storage_prepare.metadata_compat",
                "storage_prepare.observer_verify",
                "storage_prepare.protection_init",
                "storage_prepare.default_agent_prepare",
            ] {
                assert!(
                    find_line(&logs, skipped_phase, "started").is_none(),
                    "{skipped_phase} must remain unexecuted after schema_migrate failure:\n{logs}"
                );
            }
            let parent_finished =
                find_line(&logs, "storage_prepare", "finished").expect("storage_prepare finished");
            assert!(
                parent_finished.contains("outcome=\"error\""),
                "{parent_finished}"
            );
        }

        // Case 2: observer_verify failure (invalid visibility_policy_generation metadata).
        {
            let home = tempfile::tempdir()?;
            let config = test_config(&home)?;
            {
                let db = RuntimeDb::open_and_migrate(
                    config.runtime_db_path(),
                    config.runtime_db_lock_path(),
                )?;
                db.connection()?.execute(
                    "UPDATE runtime_metadata SET value = 'not-a-u64' WHERE key = 'visibility_policy_generation'",
                    [],
                )?;
            }
            let lease = RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())?;
            let startup = StartupObservation::with_id("startup-fail-observer".into())
                .with_clock(ManualStartupClock::new());
            let (res, logs) = capture_tracing(|| {
                prepare_runtime_before_server_observed_with_maintenance_lease(
                    &config, &startup, &lease,
                )
            });
            assert!(
                res.is_err(),
                "corrupted policy generation must fail observer_verify"
            );

            for ok_phase in [
                "storage_prepare.db_open_lock",
                "storage_prepare.schema_migrate",
                "storage_prepare.legacy_dispatch_backfill",
                "storage_prepare.metadata_compat",
            ] {
                let line = find_line(&logs, ok_phase, "finished")
                    .unwrap_or_else(|| panic!("missing {ok_phase}:\n{logs}"));
                assert!(line.contains("outcome=\"ok\""), "{line}");
            }
            let observer_finished = find_line(&logs, "storage_prepare.observer_verify", "finished")
                .expect("observer_verify finished");
            assert!(
                observer_finished.contains("outcome=\"error\"")
                    && observer_finished
                        .contains("error_class=\"storage_prepare.observer_verify\""),
                "{observer_finished}"
            );
            for skipped_phase in [
                "storage_prepare.protection_init",
                "storage_prepare.default_agent_prepare",
            ] {
                assert!(
                    find_line(&logs, skipped_phase, "started").is_none(),
                    "{skipped_phase} must remain unexecuted after observer_verify failure:\n{logs}"
                );
            }
            let parent_counters =
                find_line(&logs, "storage_prepare", "counters").expect("storage_prepare counters");
            assert!(parent_counters.contains("failed=1"), "{parent_counters}");
        }
        Ok(())
    }

    #[tokio::test(flavor = "current_thread")]
    async fn storage_prepare_deferrable_default_agent_failure_records_child_error_and_allows_activation(
    ) -> Result<()> {
        use crate::runtime::resident_input_evidence::InputEvidenceScope;
        use crate::runtime_db::{
            evidence::append_message_tx,
            input_evidence_snapshot::{
                register_committed_input_evidence_tx, CanonicalInputEvidence,
            },
            repositories::upsert_turn_record_tx,
        };
        use crate::types::{
            AuthorityClass, MessageBody, MessageEnvelope, MessageKind, MessageOrigin, Priority,
            TurnRecord, TurnTerminalKind, TurnTerminalSummary, TurnTriggerSummary,
        };

        let home = tempfile::tempdir()?;
        let config = test_config(&home)?;
        let default_agent = config.default_agent_id.clone();

        // Seed a healthy peer and a default agent whose committed turn references a deleted input
        // message (a certified deferrable StrictInputEvidenceReferenceMissing failure).
        let incarnation = {
            let db = RuntimeDb::open_and_migrate(
                config.runtime_db_path(),
                config.runtime_db_lock_path(),
            )?;
            for agent_id in ["a-healthy", default_agent.as_str()] {
                let identity = AgentIdentityRecord::new(
                    agent_id,
                    AgentKind::Named,
                    AgentVisibility::Public,
                    AgentOwnership::SelfOwned,
                    AgentProfilePreset::PublicNamed,
                    None,
                    None,
                );
                db.agent_identities()
                    .create_with_relations(&identity, &Default::default())?;
            }
            let incarnation = db
                .agent_identities()
                .latest(&default_agent)?
                .expect("default agent identity")
                .incarnation;
            let scope = InputEvidenceScope {
                agent_id: default_agent.clone(),
                identity_incarnation: incarnation,
            };
            let source = MessageEnvelope::new(
                default_agent.clone(),
                MessageKind::OperatorPrompt,
                MessageOrigin::Operator {
                    actor_id: None,
                    actor_display_name: None,
                },
                AuthorityClass::OperatorInstruction,
                Priority::Normal,
                MessageBody::Text {
                    text: "original input".into(),
                },
            );
            db.transaction(|tx| {
                let (source, _) = append_message_tx(tx, &source)?;
                let mut turn = TurnRecord::new(&default_agent, "turn-deferrable-default", 1);
                turn.trigger = Some(TurnTriggerSummary::from_message(&source));
                turn.input_message_ids = vec![source.id.clone()];
                turn.terminal = Some(TurnTerminalSummary {
                    kind: TurnTerminalKind::Completed,
                    reason: None,
                    no_brief_reason: None,
                    completed_at: chrono::Utc::now(),
                    duration_ms: 1,
                });
                upsert_turn_record_tx(tx, &turn)?;
                register_committed_input_evidence_tx(
                    tx,
                    &scope,
                    &[
                        CanonicalInputEvidence::Message(source.clone()),
                        CanonicalInputEvidence::Turn(turn),
                    ],
                )?;
                Ok(())
            })?;
            db.connection()?.execute(
                "DELETE FROM messages WHERE agent_id = ?1 AND evidence_id = ?2",
                rusqlite::params![default_agent, source.id],
            )?;
            incarnation
        };

        let lease = RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())?;
        let clock = ManualStartupClock::new();
        let listener_clock = clock.clone();
        let startup = StartupObservation::with_id("startup-defer-default".into())
            .with_clock(clock)
            .with_phase_listener(Arc::new(move |phase, state| {
                if state == "started" {
                    let delta = match phase {
                        "storage_prepare.db_open_lock" => 3,
                        "storage_prepare.schema_migrate" => 5,
                        "storage_prepare.default_agent_prepare" => 17,
                        _ => 0,
                    };
                    listener_clock.advance_ms(delta);
                }
            }));

        let (res, logs) = capture_tracing(|| {
            prepare_runtime_before_server_observed_with_maintenance_lease(&config, &startup, &lease)
        });
        res?;

        assert!(
            logs.contains("deferred to default_activation"),
            "deferrable failure must still defer to default_activation:\n{logs}"
        );
        let child_finished = find_line(&logs, "storage_prepare.default_agent_prepare", "finished")
            .expect("default_agent_prepare finished");
        assert!(
            child_finished.contains("outcome=\"error\"")
                && child_finished.contains("error_class=\"storage_prepare.default_agent_prepare\"")
                && child_finished.contains("elapsed_ms=17"),
            "deferrable child failure must not be recorded as ok:\n{child_finished}"
        );
        let parent_finished =
            find_line(&logs, "storage_prepare", "finished").expect("storage_prepare finished");
        assert!(
            parent_finished.contains("outcome=\"ok\""),
            "parent storage_prepare must remain ok when failure is deferred:\n{parent_finished}"
        );
        let parent_counters =
            find_line(&logs, "storage_prepare", "counters").expect("storage_prepare counters");
        assert!(
            parent_counters.contains("failed=1")
                && parent_counters.contains("skipped=1")
                && parent_counters.contains("attributed_ms=25"),
            "parent counters must count the child failure once without counting it as skipped:\n{parent_counters}"
        );

        // Subsequent host_init and default_activation must still take over cleanly: isolate the
        // broken default agent and keep healthy peers serving.
        drop(lease);
        let (host, _host_summary) = RuntimeHost::new_with_provider_for_daemon_startup(
            config,
            Arc::new(StubProvider::new("done")),
            &startup,
        )?;
        host.begin_quarantine_report(&startup).await;
        let (_, dispatch) = host.recover_startup_deferred_observed(&startup).await?;
        host.prepare_default_runtime_for_serve_observed(&startup)
            .await?;
        assert!(host.try_get_loaded_runtime(&default_agent).await.is_none());
        assert!(host.agent_is_quarantined(&default_agent, incarnation).await);
        // The host remains healthy and able to activate peer agents.
        host.activate_agent("a-healthy", RuntimeActivationReason::AgentLifecycle)
            .await?;
        assert!(host.try_get_loaded_runtime("a-healthy").await.is_some());
        dispatch.release();
        host.shutdown().await?;
        Ok(())
    }

    #[test]
    fn storage_prepare_missing_intermediate_migration_at_current_head_is_not_reported_skipped(
    ) -> Result<()> {
        let home = tempfile::tempdir()?;
        let config = test_config(&home)?;
        // Seed a DB at the highest migration version, then remove intermediate migration v92
        // (and its tables) while leaving the highest ledger version intact.
        {
            let db = RuntimeDb::open_and_migrate(
                config.runtime_db_path(),
                config.runtime_db_lock_path(),
            )?;
            let conn = db.connection()?;
            conn.execute_batch(
                "DROP TABLE source_revision_repair_block_publications;
                 DROP TABLE source_revision_repair_block_sources;
                 DROP TABLE source_revision_repair_blocks;
                 DELETE FROM schema_migrations WHERE version = 92;",
            )?;
            let max_ver: i64 =
                conn.query_row("SELECT MAX(version) FROM schema_migrations", [], |r| {
                    r.get(0)
                })?;
            assert_eq!(
                max_ver,
                holon_storage::migrations::max_known_migration_version()
            );
        }

        let lease = RuntimeDbLock::try_lock(config.runtime_db_maintenance_lock_path())?;
        let clock = ManualStartupClock::new();
        let listener_clock = clock.clone();
        let startup = StartupObservation::with_id("startup-gap-migration".into())
            .with_clock(clock)
            .with_phase_listener(Arc::new(move |phase, state| {
                if state == "started" && phase == "storage_prepare.schema_migrate" {
                    listener_clock.advance_ms(14);
                }
            }));

        let (res, logs) = capture_tracing(|| {
            prepare_runtime_before_server_observed_with_maintenance_lease(&config, &startup, &lease)
        });
        res?;

        assert!(
            logs.contains("finished runtime database migration")
                && logs.contains("migration_version=92"),
            "missing intermediate migration v92 must actually be applied:\n{logs}"
        );
        let schema_counters = find_line(&logs, "storage_prepare.schema_migrate", "counters")
            .expect("schema_migrate counters");
        assert!(
            schema_counters.contains("elapsed_ms=14")
                && schema_counters.contains("candidates=1")
                && schema_counters.contains("skipped=0")
                && schema_counters.contains("failed=0"),
            "missing intermediate migration must not be misreported as skipped:\n{schema_counters}"
        );
        Ok(())
    }
}
