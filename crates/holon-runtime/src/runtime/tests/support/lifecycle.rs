use super::*;

pub(crate) const PRE_COMMIT_FAULTS: [crate::runtime_db::transitions::TransitionFaultPoint; 4] = [
    crate::runtime_db::transitions::TransitionFaultPoint::AfterValidation,
    crate::runtime_db::transitions::TransitionFaultPoint::AfterCanonicalWrites,
    crate::runtime_db::transitions::TransitionFaultPoint::AfterAuditWrites,
    crate::runtime_db::transitions::TransitionFaultPoint::BeforeCommit,
];

pub(crate) const TERMINAL_PRE_COMMIT_FAULTS:
    [crate::runtime_db::transitions::TransitionFaultPoint; 6] = [
    crate::runtime_db::transitions::TransitionFaultPoint::AfterValidation,
    crate::runtime_db::transitions::TransitionFaultPoint::AfterTerminalAgentStateWrite,
    crate::runtime_db::transitions::TransitionFaultPoint::AfterTerminalTurnRecordWrite,
    crate::runtime_db::transitions::TransitionFaultPoint::AfterCanonicalWrites,
    crate::runtime_db::transitions::TransitionFaultPoint::AfterAuditWrites,
    crate::runtime_db::transitions::TransitionFaultPoint::BeforeCommit,
];

pub(crate) const POST_COMMIT_FAULTS: [(
    crate::runtime_db::transitions::TransitionFaultPoint,
    &str,
); 3] = [
    (
        crate::runtime_db::transitions::TransitionFaultPoint::BeforeCacheUpdate,
        "projection_cache_update",
    ),
    (
        crate::runtime_db::transitions::TransitionFaultPoint::BeforeEventPublication,
        "event_publication",
    ),
    (
        crate::runtime_db::transitions::TransitionFaultPoint::BeforeSchedulerNotification,
        "scheduler_notification",
    ),
];

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct DurableLifecycleSnapshot {
    pub(crate) agent_state: Option<AgentState>,
    pub(crate) execution_protocol:
        Option<crate::domain::execution_protocol::ExecutionProtocolState>,
    pub(crate) work_items: Vec<WorkItemRecord>,
    pub(crate) work_item_continuations: Vec<crate::types::WorkItemContinuationFrame>,
    pub(crate) wait_conditions: Vec<crate::types::WaitConditionRecord>,
    pub(crate) queue_entries: Vec<QueueEntryRecord>,
    pub(crate) tasks: Vec<TaskRecord>,
    pub(crate) messages: Vec<crate::types::MessageEnvelope>,
    pub(crate) briefs: Vec<BriefRecord>,
    pub(crate) audit_events: Vec<AuditEvent>,
    pub(crate) transcript_entries: Vec<crate::types::TranscriptEntry>,
    pub(crate) index_outbox_high_watermark: i64,
}

pub(crate) fn controlled_clock() -> Arc<crate::runtime::clock::TestClock> {
    Arc::new(crate::runtime::clock::TestClock::new(
        chrono::DateTime::parse_from_rfc3339("2026-07-19T00:00:00Z")
            .expect("valid controlled clock timestamp")
            .with_timezone(&Utc),
    ))
}

pub(crate) async fn advance_lifecycle_time(
    clock: &crate::runtime::clock::TestClock,
    duration: std::time::Duration,
) {
    clock.advance(duration);
    tokio::time::advance(duration).await;
    tokio::task::yield_now().await;
}

/// Bounded, diagnosable wait for a lifecycle condition under paused time.
///
/// Paused Tokio time drives the runtime's business timers (for example a
/// blocked WorkItem recheck deadline), while the recheck-to-turn chain also
/// needs real scheduler slots and blocking-pool I/O completion that virtual
/// time cannot advance. A fixed budget of virtual steps with a single yield
/// per step therefore flakes on loaded CI runners (#4185).
///
/// Every iteration re-checks `predicate` first (polling cannot miss a wake),
/// then gives both completion dimensions a controlled step: several
/// `yield_now()` calls for scheduler slots, one 20ms virtual step (capped in
/// total so far-future fixture timers never fire) for business timers, and a
/// 1ms real sleep for blocking-pool completion. The total wait is bounded by
/// wall-clock time, which is independent of paused virtual time. On timeout
/// the panic reports the label, elapsed wall time, total virtual advancement,
/// and `diagnostics()`. Errors raised inside `predicate` propagate unchanged.
pub(crate) async fn wait_for_lifecycle_condition(
    clock: &crate::runtime::clock::TestClock,
    label: &str,
    mut predicate: impl FnMut() -> bool,
    diagnostics: impl FnOnce() -> String,
) {
    const WALL_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);
    const VIRTUAL_STEP: std::time::Duration = std::time::Duration::from_millis(20);
    const MAX_VIRTUAL_ADVANCE: std::time::Duration = std::time::Duration::from_secs(10);
    const YIELDS_PER_ITERATION: usize = 4;
    const REAL_SLEEP_STEP: std::time::Duration = std::time::Duration::from_millis(1);

    let started = std::time::Instant::now();
    let mut virtual_advanced = std::time::Duration::ZERO;
    loop {
        if predicate() {
            return;
        }
        if started.elapsed() >= WALL_BUDGET {
            panic!(
                "lifecycle condition '{label}' not met within {WALL_BUDGET:?} wall time \
                 (virtual advanced {virtual_advanced:?}); diagnostics:\n{}",
                diagnostics()
            );
        }
        for _ in 0..YIELDS_PER_ITERATION {
            tokio::task::yield_now().await;
        }
        if virtual_advanced < MAX_VIRTUAL_ADVANCE {
            advance_lifecycle_time(clock, VIRTUAL_STEP).await;
            virtual_advanced += VIRTUAL_STEP;
        }
        std::thread::sleep(REAL_SLEEP_STEP);
    }
}

pub(crate) struct LifecycleHarness {
    data_dir: TempDir,
    workspace: TempDir,
    clock: Arc<crate::runtime::clock::TestClock>,
    provider: Arc<dyn AgentProvider>,
    runtime: RuntimeHandle,
}

impl LifecycleHarness {
    pub(crate) fn new() -> Self {
        Self::with_provider(Arc::new(StubProvider::new("unused")))
    }

    pub(crate) fn with_provider(provider: Arc<dyn AgentProvider>) -> Self {
        Self::with_provider_and_reader_budget(provider, None)
    }

    pub(crate) fn new_with_reader_budget(budget: std::time::Duration) -> Self {
        Self::with_provider_and_reader_budget(Arc::new(StubProvider::new("unused")), Some(budget))
    }

    fn with_provider_and_reader_budget(
        provider: Arc<dyn AgentProvider>,
        reader_budget: Option<std::time::Duration>,
    ) -> Self {
        let data_dir = tempdir().expect("create lifecycle data dir");
        let workspace = tempdir().expect("create lifecycle workspace");
        let clock = controlled_clock();
        let runtime = Self::open_runtime_with_reader_budget(
            &data_dir,
            &workspace,
            clock.clone(),
            provider.clone(),
            reader_budget,
        );
        Self {
            data_dir,
            workspace,
            clock,
            provider,
            runtime,
        }
    }

    fn open_runtime_with_reader_budget(
        data_dir: &TempDir,
        workspace: &TempDir,
        clock: Arc<crate::runtime::clock::TestClock>,
        provider: Arc<dyn AgentProvider>,
        reader_budget: Option<std::time::Duration>,
    ) -> RuntimeHandle {
        let runtime_db = reader_budget.map(|budget| {
            let mut db = crate::runtime_db::RuntimeDb::open_and_migrate(
                data_dir.path().join(".holon/state/runtime.sqlite"),
                data_dir.path().join(".holon/state/runtime.lock"),
            )
            .expect("open bounded-reader lifecycle database");
            db.configure_reader_pool_for_tests(4, budget)
                .expect("configure explicit test reader budget");
            // Open all pooled reader connections up front so lazy SQLite WAL
            // initialization does not consume a short test reader budget.
            let warm_deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            loop {
                match crate::runtime_db::cold_fixture::warm_readers(&db) {
                    Ok(_) => break,
                    Err(error)
                        if crate::runtime_db::is_reader_checkout_pressure(&error)
                            && std::time::Instant::now() < warm_deadline =>
                    {
                        std::thread::yield_now();
                    }
                    Err(error) => {
                        panic!("warm bounded-reader lifecycle database: {error:#}");
                    }
                }
            }
            db
        });
        let runtime = RuntimeHandle::new_with_clock_and_runtime_db(
            "default",
            data_dir.path().to_path_buf(),
            workspace.path().to_path_buf(),
            "http://127.0.0.1:7878".into(),
            provider,
            "default".into(),
            context_config(),
            clock,
            runtime_db,
        )
        .expect("open lifecycle runtime");
        super::isolate_test_user_home(&runtime);
        runtime
    }

    pub(crate) fn runtime(&self) -> &RuntimeHandle {
        &self.runtime
    }

    pub(crate) fn arm_fault(&self, fault: crate::runtime_db::transitions::TransitionFaultPoint) {
        self.runtime.inject_next_transition_fault(fault);
    }

    pub(crate) fn restart(&mut self) {
        self.restart_with_reader_budget(None);
    }

    pub(crate) fn restart_with_reader_budget(
        &mut self,
        reader_budget: Option<std::time::Duration>,
    ) {
        self.runtime = Self::open_runtime_with_reader_budget(
            &self.data_dir,
            &self.workspace,
            self.clock.clone(),
            self.provider.clone(),
            reader_budget,
        );
    }

    // Startup recovery needs to drop the original runtime before minting the
    // Host's exclusive preactivation capability. Ordinary restart stays intact.
    pub(crate) fn into_startup_fixture_parts(self) -> (TempDir, TempDir, RuntimeHandle) {
        (self.data_dir, self.workspace, self.runtime)
    }

    pub(crate) async fn recover_daemon_startup(
        self,
    ) -> (
        Self,
        crate::runtime_db::transitions::StartupRuntimeRecoveryReport,
    ) {
        let Self {
            data_dir,
            workspace,
            clock,
            provider,
            runtime,
        } = self;
        let (runtime, report) = Box::pin(super::recover_quiescent_startup_fixture(
            runtime,
            data_dir.path(),
            workspace.path(),
        ))
        .await;
        (
            Self {
                data_dir,
                workspace,
                clock,
                provider,
                runtime,
            },
            report,
        )
    }

    pub(crate) fn now(&self) -> chrono::DateTime<Utc> {
        self.runtime.now()
    }

    pub(crate) fn clock(&self) -> Arc<crate::runtime::clock::TestClock> {
        self.clock.clone()
    }

    pub(crate) async fn advance(&self, duration: std::time::Duration) {
        advance_lifecycle_time(&self.clock, duration).await;
    }

    pub(crate) fn snapshot(&self) -> DurableLifecycleSnapshot {
        let runtime_db = &self.runtime.inner.runtime_db;
        DurableLifecycleSnapshot {
            agent_state: runtime_db
                .agent_states()
                .latest("default")
                .expect("read agent state"),
            execution_protocol: runtime_db
                .transitions()
                .load_execution_protocol_state_if_initialized("default")
                .expect("read execution protocol"),
            work_items: runtime_db
                .work_items()
                .latest_all()
                .expect("read work items"),
            work_item_continuations: runtime_db
                .work_item_continuations()
                .latest_all()
                .expect("read work item continuations"),
            wait_conditions: runtime_db
                .wait_conditions()
                .latest_all()
                .expect("read wait conditions"),
            queue_entries: runtime_db
                .queue_entries()
                .latest_all()
                .expect("read queue entries"),
            tasks: runtime_db.tasks().latest_all().expect("read tasks"),
            messages: self
                .runtime
                .storage()
                .read_recent_messages(usize::MAX)
                .expect("read messages"),
            briefs: self
                .runtime
                .storage()
                .read_recent_briefs(usize::MAX)
                .expect("read briefs"),
            audit_events: self
                .runtime
                .storage()
                .read_recent_events(usize::MAX)
                .expect("read audit events"),
            transcript_entries: self
                .runtime
                .storage()
                .read_all_transcript()
                .expect("read transcript"),
            index_outbox_high_watermark: runtime_db
                .runtime_index_outbox()
                .high_watermark_for_agent("default")
                .expect("read index outbox"),
        }
    }

    pub(crate) fn assert_unchanged(&self, before: &DurableLifecycleSnapshot) {
        assert_eq!(&self.snapshot(), before);
    }

    pub(crate) fn assert_post_commit_result<T: std::fmt::Debug>(
        &self,
        result: Result<T>,
        fault: crate::runtime_db::transitions::TransitionFaultPoint,
        expected_effect: &str,
    ) -> Option<T> {
        if fault == crate::runtime_db::transitions::TransitionFaultPoint::BeforeCacheUpdate {
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("publication requires reconciliation"));
            assert!(self.runtime.inner.mutation_owner.capture().is_err());
            None
        } else {
            let value = result.unwrap();
            self.assert_post_commit_warning(expected_effect);
            Some(value)
        }
    }

    pub(crate) fn assert_post_commit_warning(&self, expected_effect: &str) {
        let warnings = self
            .runtime
            .take_transition_warnings()
            .into_iter()
            .filter(|warning| warning.effect == expected_effect)
            .collect::<Vec<_>>();
        assert_eq!(
            warnings.len(),
            1,
            "expected one durable post-commit warning for {expected_effect}"
        );
    }
}

pub(crate) fn assert_injected_transition_fault(error: &anyhow::Error) {
    assert!(
        error
            .to_string()
            .contains("injected runtime transition fault"),
        "unexpected transition error: {error:#}"
    );
}
