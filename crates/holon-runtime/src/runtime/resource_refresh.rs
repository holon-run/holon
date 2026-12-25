//! Event-only resource acquisition. Capture never calls a loader.
use super::resource_observation::{
    ContextPlanSource, ContextResourceBody, ContextResourceRegistry, ContextResourceSource,
    PreparedResourceRefresh, ResourceInvalidation, ResourceObservation, ResourceObservationError,
};
use super::*;
use crate::{
    host::context_resources::ContextResources,
    runtime::resident_input_evidence::InputEvidenceScope,
    skills::{SkillVisibility, SkillsRegistry},
};
use sha2::{Digest, Sha256};
use std::sync::Weak;

pub(super) struct RuntimeResources {
    pub registry: Arc<ContextResourceRegistry>,
    pub gate: Arc<ContextResources>,
    notify: Arc<Notify>,
    initial_done: AtomicBool,
    initial: Notify,
    closed: AtomicBool,
    pub(super) scope: InputEvidenceScope,
    standalone_skills: Arc<RwLock<SkillsRegistry>>,
    refresh_admission: Arc<RwLock<()>>,
    refresh_lock: Arc<Mutex<()>>,
    refresh_in_flight: AtomicBool,
    refresh_finished: Notify,
    observer: StdMutex<Option<super::join_once::JoinOnce<()>>>,
    observer_drain: Mutex<Option<super::join_once::JoinOnce<()>>>,
    closing: Notify,
    retry_owner: AtomicBool,
    last_failure: StdMutex<Option<RefreshFailure>>,
    #[cfg(test)]
    checkpoint: StdMutex<Option<Arc<RefreshIoBarrier>>>,
    #[cfg(test)]
    attempts: AtomicUsize,
    #[cfg(test)]
    reads: AtomicUsize,
    #[cfg(test)]
    flight_waits: AtomicUsize,
}

struct ResourceRefreshFlight<'a>(&'a RuntimeResources);

impl Drop for ResourceRefreshFlight<'_> {
    fn drop(&mut self) {
        self.0.refresh_in_flight.store(false, Ordering::Release);
        self.0.refresh_finished.notify_waiters();
    }
}

#[cfg(test)]
pub(crate) struct ResourcePreparationHold<'a> {
    _flight: ResourceRefreshFlight<'a>,
}

struct ResourceRefreshSource {
    state: Arc<AgentState>,
    source: ContextResourceSource,
}

struct PreparedContextResources {
    prepared: PreparedResourceRefresh,
    inventory: Arc<RwLock<SkillsRegistry>>,
    base: SkillsRegistry,
    catalogue: Arc<SkillsRegistry>,
}

#[cfg(test)]
#[derive(Default)]
struct RefreshIoBarrier {
    reached: Notify,
    released: StdMutex<bool>,
    release: std::sync::Condvar,
    inventory_base: StdMutex<Option<SkillsRegistry>>,
}
#[cfg(test)]
pub(crate) struct PausedRefreshIo(Arc<RefreshIoBarrier>);
#[cfg(test)]
impl PausedRefreshIo {
    pub(crate) async fn wait(&self) {
        self.0.reached.notified().await;
    }
    pub(crate) fn release(&self) {
        *self.0.released.lock().unwrap() = true;
        self.0.release.notify_all();
    }
}
#[cfg(test)]
impl Drop for PausedRefreshIo {
    fn drop(&mut self) {
        self.release();
    }
}
#[derive(Clone, Copy)]
enum RefreshFailure {
    Exhausted,
    Io(std::io::ErrorKind),
    /// The published source moved while the refresh was reading it. The typed
    /// error survives, so a later capture can re-prepare instead of surfacing
    /// an opaque refresh failure.
    SourceChanged,
    Other,
}
/// Bounded re-preparations for a source that moves between the preparation
/// and the capture. The bound matches the writer-conflict re-entry that the
/// Context preparation path already allows.
pub(super) const RESOURCE_SOURCE_CHANGE_REPREPARES: usize = 2;
pub(super) const CONTEXT_RESOURCE_RETRY_MIN: Duration = Duration::from_millis(50);
pub(super) const CONTEXT_RESOURCE_RETRY_MAX: Duration = Duration::from_secs(1);
/// Preparation retries only resource conflicts; closed and foreign scopes fail.
pub(super) fn is_resource_preparation_conflict(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<ResourceObservationError>()
            .is_some_and(ResourceObservationError::is_preparation_conflict)
    })
}
impl RefreshFailure {
    fn from_error(error: &anyhow::Error) -> Self {
        if crate::runtime_error::describe_runtime_error(error).code == "context_resource_exhausted"
        {
            Self::Exhausted
        } else if is_resource_preparation_conflict(error) {
            Self::SourceChanged
        } else if let Some(kind) = error.chain().find_map(|cause| {
            cause
                .downcast_ref::<std::io::Error>()
                .map(std::io::Error::kind)
        }) {
            Self::Io(kind)
        } else {
            Self::Other
        }
    }
    fn error(self) -> anyhow::Error {
        match self {
            Self::Exhausted => crate::runtime_error::RuntimeError::new(
                crate::runtime_error::RuntimeErrorDomain::Io,
                "context_resource_exhausted",
                "ResourceExhausted: context resource refresh material",
            )
            .with_retryable(true)
            .into(),
            Self::Io(kind) => {
                std::io::Error::new(kind, "context resource refresh reader failed").into()
            }
            Self::SourceChanged => ResourceObservationError::SourceChanged.into(),
            Self::Other => anyhow!("context resource refresh failed"),
        }
    }
}
impl RuntimeResources {
    pub(super) fn new(
        ledger: &input_evidence_budget::InputEvidenceBudgetLedger,
        scope: InputEvidenceScope,
        bridge: Option<&RuntimeHostBridge>,
    ) -> Result<Self> {
        let gate = match bridge {
            Some(bridge) => bridge.context_resources()?,
            None => Arc::new(ContextResources::new()?),
        };
        let notify = Arc::new(Notify::new());
        let registry = Arc::new(ContextResourceRegistry::new(ledger.clone()));
        gate.subscribe(&registry, &notify)?;
        Ok(Self {
            registry,
            gate,
            notify,
            scope,
            initial_done: AtomicBool::new(false),
            initial: Notify::new(),
            closed: AtomicBool::new(false),
            standalone_skills: Arc::new(RwLock::new(SkillsRegistry::new())),
            refresh_admission: Arc::new(RwLock::new(())),
            refresh_lock: Arc::new(Mutex::new(())),
            refresh_in_flight: AtomicBool::new(false),
            refresh_finished: Notify::new(),
            observer: StdMutex::new(None),
            observer_drain: Mutex::new(None),
            closing: Notify::new(),
            retry_owner: AtomicBool::new(false),
            last_failure: StdMutex::new(None),
            #[cfg(test)]
            checkpoint: StdMutex::new(None),
            #[cfg(test)]
            attempts: AtomicUsize::new(0),
            #[cfg(test)]
            reads: AtomicUsize::new(0),
            #[cfg(test)]
            flight_waits: AtomicUsize::new(0),
        })
    }
    pub(super) fn notify(&self) {
        self.notify.notify_one();
    }
    pub(super) fn close(&self) {
        let _observer = self.observer.lock().expect("resource observer poisoned");
        self.closed.store(true, Ordering::Release);
        let _ = self.registry.close();
        self.finish_initial();
        self.closing.notify_waiters();
        self.notify();
    }
    fn finish_initial(&self) {
        self.initial_done.store(true, Ordering::Release);
        self.initial.notify_waiters();
    }
    async fn closed(&self) {
        loop {
            let notified = self.closing.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.closed.load(Ordering::Acquire) {
                return;
            }
            notified.await;
        }
    }
}
/// File ownership physically exits before this carrier is handed off.
/// Source terminal releases only the writer; immutable material follows clones.
pub(crate) struct WorkPlanPreparation {
    scope: InputEvidenceScope,
    writer: StdMutex<Option<crate::host::resource_writes::ResourceWrite>>,
    notify: Arc<Notify>,
}
impl std::fmt::Debug for WorkPlanPreparation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkPlanPreparation")
            .finish_non_exhaustive()
    }
}
impl WorkPlanPreparation {
    pub(super) fn validate_scope(&self, scope: &InputEvidenceScope) -> Result<()> {
        anyhow::ensure!(&self.scope == scope, "plan preparation scope differs");
        Ok(())
    }

    pub(super) fn source_terminal(&self) {
        let writer = self
            .writer
            .lock()
            .expect("plan preparation writer poisoned")
            .take();
        if writer.is_some() {
            drop(writer);
            self.notify.notify_one();
        }
    }
}

pub(super) struct ResourceOwnerWake(pub Weak<RuntimeInner>);
impl Drop for ResourceOwnerWake {
    fn drop(&mut self) {
        if let Some(inner) = self.0.upgrade() {
            if inner.resources.retry_owner.load(Ordering::Acquire) {
                inner.resources.notify();
            }
        }
    }
}
impl RuntimeHandle {
    pub(super) async fn wait_context_resource_retry(&self, delay: Duration) {
        let notified = self.inner.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let refreshed = self.inner.resources.refresh_finished.notified();
        tokio::pin!(refreshed);
        refreshed.as_mut().enable();
        if !self.accepts_execution_admission() {
            return;
        }
        let now = tokio::time::Instant::now();
        tokio::select! {
            _ = notified => {}
            _ = self.inner.resources.closed() => {}
            _ = async {
                // Even a failed refresh completes a flight. Debounce repeated
                // completions, with a deadline for an already missed event.
                tokio::time::sleep_until(now + CONTEXT_RESOURCE_RETRY_MIN.min(delay)).await;
                tokio::select! {
                    _ = refreshed => {}
                    _ = tokio::time::sleep_until(now + delay) => {}
                }
            } => {}
        }
    }

    fn trace_resource_refresh(&self, phase: &'static str) {
        tracing::debug!(
            target: "holon::resource_refresh",
            agent_id = self.inner.mutation_owner.agent_id(),
            owner_epoch = self.inner.mutation_owner.owner_epoch(),
            phase,
            initial_done = self.inner.resources.initial_done.load(Ordering::Acquire),
            retry_owner = self.inner.resources.retry_owner.load(Ordering::Acquire),
            closed = self.inner.resources.closed.load(Ordering::Acquire),
            "context resource refresh stage"
        );
    }

    pub(super) async fn prepare_work_plan_file(
        &self,
        record: &mut WorkItemRecord,
        initial: Option<&str>,
    ) -> Result<(bool, Arc<WorkPlanPreparation>)> {
        let writer =
            self.begin_context_resource_write_for_paths(vec![crate::work_item_plan::plan_path(
                &self.agent_home(),
                &record.id,
            )])?;
        let (owned_record, initial, home) = (
            record.clone(),
            initial.map(str::to_owned),
            self.agent_home(),
        );
        let notify = self.inner.resources.notify.clone();
        let scope = self.inner.resources.scope.clone();
        let (send, receive) = tokio::sync::oneshot::channel();
        self.spawn_owned_mutation(async move {
            let result = tokio::task::spawn_blocking(move || {
                writer.enter_physical()?;
                let mut owned_record = owned_record;
                let artifact = if owned_record.plan_artifact.is_none() {
                    crate::work_item_plan::ensure_plan_artifact(
                        &home,
                        &owned_record,
                        initial.as_deref(),
                    )
                } else {
                    crate::work_item_plan::refresh_plan_artifact_metadata(&home, &mut owned_record)
                        .and_then(|_| {
                            owned_record
                                .plan_artifact
                                .take()
                                .context("prepared plan metadata missing")
                        })
                }?;
                let preparation = Arc::new(WorkPlanPreparation {
                    scope,
                    writer: StdMutex::new(Some(writer)),
                    notify,
                });
                Ok::<_, anyhow::Error>((artifact, preparation))
            })
            .await
            .context("plan file physical worker failed")
            .and_then(|result| result);
            let _ = send.send(result);
        })?;
        let (artifact, preparation) = receive.await.context("plan file owner disappeared")??;
        let changed = record.plan_artifact.as_ref() != Some(&artifact);
        record.plan_artifact = Some(artifact);
        Ok((changed, preparation))
    }

    #[cfg(test)]
    pub(crate) fn pause_next_resource_refresh(&self) -> PausedRefreshIo {
        let checkpoint = Arc::new(RefreshIoBarrier::default());
        *self.inner.resources.checkpoint.lock().unwrap() = Some(checkpoint.clone());
        PausedRefreshIo(checkpoint)
    }
    pub(super) fn start_resource_worker(&self) -> Result<()> {
        if tokio::runtime::Handle::try_current().is_err() {
            return Ok(());
        }
        let mut observer = self
            .inner
            .resources
            .observer
            .lock()
            .expect("resource observer poisoned");
        if observer.is_some() || self.inner.resources.closed.load(Ordering::Acquire) {
            return Ok(());
        }
        let weak = Arc::downgrade(&self.inner);
        let notify = self.inner.resources.notify.clone();
        *observer = Some(super::join_once::JoinOnce::new(tokio::spawn(async move {
            loop {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                if inner.resources.closed.load(Ordering::Acquire) {
                    return;
                }
                let runtime = RuntimeHandle { inner };
                runtime.trace_resource_refresh("worker_observation_start");
                let result = runtime.ensure_context_resources().await;
                runtime.trace_resource_refresh("worker_observation_returned");
                let owner_busy = matches!(
                    result.as_ref().err().and_then(
                        |error| error.downcast_ref::<mutation_owner::MutationOwnerError>()
                    ),
                    Some(mutation_owner::MutationOwnerError::Busy)
                );
                if let Err(error) = &result {
                    tracing::debug!(agent_id = %runtime.instance_agent_id(), error = %error,
                        "context resource refresh deferred or failed; awaiting a new event");
                }
                // The registry/captures, not an idle worker, own the observation.
                drop(result);
                // Busy has not completed an initial observation. Its existing
                // owner-release wake must run before initial capture proceeds.
                if !owner_busy {
                    runtime.inner.resources.finish_initial();
                    runtime.trace_resource_refresh("initial_ready");
                }
                let closed = runtime.inner.resources.closed.load(Ordering::Acquire);
                runtime.trace_resource_refresh("event_wait_start");
                drop(runtime);
                if closed {
                    return;
                }
                notify.notified().await;
            }
        })));
        Ok(())
    }
    /// Pure read-only check matching [`Self::quiesce_resource_refresh`] without
    /// holding guards, closing refresh admission, or waking workers.
    pub(super) fn resource_refresh_busy_for_cleanup(&self) -> bool {
        if self.inner.resources.refresh_admission.try_write().is_err() {
            return true;
        }
        if !self
            .inner
            .mutation_tasks
            .lock()
            .expect("mutation tasks poisoned")
            .resource_refresh_finished()
        {
            return true;
        }
        self.inner.resources.refresh_lock.try_lock().is_err()
    }
    pub(super) fn quiesce_resource_refresh(
        &self,
    ) -> Result<(
        tokio::sync::RwLockWriteGuard<'_, ()>,
        tokio::sync::MutexGuard<'_, ()>,
    )> {
        // A supervisor can be queued or awaiting an owner without physical I/O.
        let admission = self
            .inner
            .resources
            .refresh_admission
            .try_write()
            .map_err(|_| anyhow!("agent_cleanup_blocked: resource_refresh_exit_pending"))?;
        // A future can release its admission guard before Tokio marks it exited.
        anyhow::ensure!(
            self.inner
                .mutation_tasks
                .lock()
                .expect("mutation tasks poisoned")
                .resource_refresh_finished(),
            "agent_cleanup_blocked: resource_refresh_exit_pending"
        );
        let physical = self
            .inner
            .resources
            .refresh_lock
            .try_lock()
            .map_err(|_| anyhow!("agent_cleanup_blocked: resource_refresh_exit_pending"))?;
        Ok((admission, physical))
    }
    #[cfg(any(test, feature = "http-test-support"))]
    pub async fn hold_resource_refresh_for_test(&self) -> Result<tokio::sync::OwnedMutexGuard<()>> {
        self.lock_context_resource_refresh().await
    }
    #[cfg(test)]
    pub(crate) async fn hold_resource_preparation_for_test(
        &self,
    ) -> Result<ResourcePreparationHold<'_>> {
        // Budget assertions must also freeze source capture before physical I/O.
        Ok(ResourcePreparationHold {
            _flight: self.claim_resource_refresh().await?,
        })
    }
    pub(crate) fn resource_refresh_pending(&self) -> bool {
        let resources = &self.inner.resources;
        (!resources.initial_done.load(Ordering::Acquire)
            && resources
                .observer
                .lock()
                .expect("resource observer poisoned")
                .is_some())
            || resources.refresh_in_flight.load(Ordering::Acquire)
            || resources.refresh_admission.try_write().is_err()
            || !self
                .inner
                .mutation_tasks
                .lock()
                .expect("mutation tasks poisoned")
                .resource_refresh_finished()
            || resources.refresh_lock.try_lock().is_err()
    }
    pub(super) async fn join_resource_worker(&self) -> Result<()> {
        self.inner.resources.close();
        let mut drain = self.inner.resources.observer_drain.lock().await;
        if drain.is_none() {
            *drain = self
                .inner
                .resources
                .observer
                .lock()
                .expect("resource observer poisoned")
                .take();
        }
        if let Some(observer) = drain.as_mut() {
            let result = observer.await;
            *drain = None;
            result?;
        }
        Ok(())
    }
    pub async fn await_initial_resources(&self) {
        self.start_resource_worker()
            .expect("resource observer startup");
        self.trace_resource_refresh("initial_wait_start");
        loop {
            let notified = self.inner.resources.initial.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.inner.resources.initial_done.load(Ordering::Acquire) {
                self.trace_resource_refresh("initial_wait_done");
                return;
            }
            notified.await;
        }
    }
    #[cfg(any(test, feature = "http-test-support"))]
    pub async fn await_initial_resources_for_test(&self) {
        self.await_initial_resources().await;
    }
    /// Explicit refresh/event worker only; no mutation owner survives the I/O.
    #[cfg(test)]
    pub(crate) async fn refresh_context_resources(&self) -> Result<Arc<ResourceObservation>> {
        self.run_context_resource_refresh(true).await
    }
    #[cfg(test)]
    pub(crate) async fn try_refresh_context_resources_for_test(
        &self,
    ) -> Result<Arc<ResourceObservation>> {
        // Probe admission only when a test deliberately holds the owner.
        drop(self.inner.mutation_owner.try_reserve()?);
        self.refresh_context_resources().await
    }
    pub(super) async fn prepare_summary_instruction_resources(&self) -> Result<()> {
        let captured = {
            let root = self
                .observer_ready_root_bounded(&self.inner.runtime_db)
                .await?;
            let config = self.inner.config_snapshot.load_full();
            self.capture_instruction_resources(&root, &config)
        };
        match captured {
            Ok(_) => Ok(()),
            Err(error) if is_resource_preparation_conflict(&error) => {
                // Only an invalidated resource needs its existing refresh protocol.
                drop(self.ensure_context_resources().await?);
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    pub(super) async fn ensure_context_resources(&self) -> Result<Arc<ResourceObservation>> {
        self.prepare_context_resources(true).await
    }

    pub(super) async fn ensure_context_resources_for_claim(
        &self,
    ) -> Result<Arc<ResourceObservation>> {
        self.prepare_context_resources(false).await
    }

    async fn prepare_context_resources(
        &self,
        wait_for_inventory: bool,
    ) -> Result<Arc<ResourceObservation>> {
        let mut source_changes = 0usize;
        let mut inventory_retry_delay = CONTEXT_RESOURCE_RETRY_MIN;
        loop {
            {
                let _owner = self.reserve_resource_source().await?;
                let root = self
                    .inner
                    .mutation_owner
                    .capture()?
                    .context("resource source has no published root")?;
                let config = self.inner.config_snapshot.load_full();
                if let Ok(observation) = self.capture_context_resources(&root.state, &config) {
                    return Ok(observation);
                }
            }
            let result = self.run_context_resource_refresh(false).await;
            if matches!(
                result.as_ref().err().and_then(|error| error.downcast_ref()),
                Some(ResourceObservationError::InventoryContended)
            ) {
                if !wait_for_inventory {
                    return result;
                }
                // The refresh has released its owner and inventory guards.
                // An observer or an admitted Turn can wait between flights.
                tokio::select! {
                    _ = tokio::time::sleep(inventory_retry_delay) => {},
                    _ = self.inner.resources.closed() => {
                        return Err(ResourceObservationError::NotReady(
                            super::resource_observation::ResourceFreshness::Closed
                        ).into());
                    }
                }
                inventory_retry_delay = (inventory_retry_delay * 2).min(CONTEXT_RESOURCE_RETRY_MAX);
                continue;
            }
            if result.as_ref().err().is_some_and(|error| {
                error
                    .downcast_ref::<crate::host::context_resources::ContextResourceWritersActive>()
                    .is_some()
            }) {
                // The physical attempt has exited. A plan writer may need SQL,
                // so neither its refresh lock nor an agent owner can be held.
                self.trace_resource_refresh("writers_wait_start");
                tokio::select! {
                    result = self.inner.resources.gate.wait_for_writers(&self.inner.resources.registry) => result?,
                    _ = self.inner.resources.closed() => {
                        return Err(ResourceObservationError::NotReady(
                            super::resource_observation::ResourceFreshness::Closed
                        ).into());
                    }
                }
                self.trace_resource_refresh("writers_wait_done");
                continue;
            }
            if source_changes < RESOURCE_SOURCE_CHANGE_REPREPARES
                && result
                    .as_ref()
                    .err()
                    .is_some_and(is_resource_preparation_conflict)
            {
                // The published source moved while the refresh was reading it.
                // Re-prepare with the current source on this bounded path
                // instead of returning the failed attempt or a stale view.
                // The refresh keeps its own owner discipline: the owner is
                // taken after the physical read and released with it.
                source_changes += 1;
                continue;
            }
            return result;
        }
    }
    #[cfg(test)]
    pub(super) async fn observe_context_resources_for_test(&self) -> Result<()> {
        self.run_context_resource_refresh(false).await.map(|_| ())
    }
    async fn reserve_resource_source(&self) -> Result<mutation_owner::MutationReservation> {
        self.trace_resource_refresh("owner_wait_start");
        self.inner
            .resources
            .retry_owner
            .store(true, Ordering::Release);
        let result = tokio::select! {
            owner = self.inner.mutation_owner.reserve() => {
                self.trace_resource_refresh("owner_wait_returned");
                Ok(owner?)
            },
            _ = self.inner.resources.closed() => {
                Err(ResourceObservationError::NotReady(
                    super::resource_observation::ResourceFreshness::Closed
                ).into())
            }
        };
        self.inner
            .resources
            .retry_owner
            .store(false, Ordering::Release);
        result
    }

    async fn claim_resource_refresh(&self) -> Result<ResourceRefreshFlight<'_>> {
        let resources = &self.inner.resources;
        loop {
            let finished = resources.refresh_finished.notified();
            tokio::pin!(finished);
            finished.as_mut().enable();
            anyhow::ensure!(
                !resources.closed.load(Ordering::Acquire),
                ResourceObservationError::NotReady(
                    super::resource_observation::ResourceFreshness::Closed
                )
            );
            if resources
                .refresh_in_flight
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Ok(ResourceRefreshFlight(resources));
            }
            #[cfg(test)]
            resources.flight_waits.fetch_add(1, Ordering::AcqRel);
            tokio::select! {
                _ = finished => {},
                _ = resources.closed() => {
                    return Err(ResourceObservationError::NotReady(
                        super::resource_observation::ResourceFreshness::Closed
                    ).into());
                }
            }
        }
    }

    async fn lock_context_resource_refresh(&self) -> Result<tokio::sync::OwnedMutexGuard<()>> {
        self.trace_resource_refresh("refresh_lock_wait_start");
        let refresh = tokio::select! {
            guard = self.inner.resources.refresh_lock.clone().lock_owned() => guard,
            _ = self.inner.resources.closed() => {
                return Err(ResourceObservationError::NotReady(
                    super::resource_observation::ResourceFreshness::Closed
                ).into());
            }
        };
        self.trace_resource_refresh("refresh_lock_ready");
        anyhow::ensure!(
            !self.inner.resources.closed.load(Ordering::Acquire),
            ResourceObservationError::NotReady(
                super::resource_observation::ResourceFreshness::Closed
            )
        );
        Ok(refresh)
    }
    async fn run_context_resource_refresh(
        &self,
        explicit: bool,
    ) -> Result<Arc<ResourceObservation>> {
        // Reserve before spawning, including the supervisor's unpolled window.
        let admission = self
            .inner
            .resources
            .refresh_admission
            .clone()
            .read_owned()
            .await;
        let runtime = self.clone();
        let (send, receive) = tokio::sync::oneshot::channel();
        // A cancelled observer/caller cannot detach physical I/O or its budget.
        self.spawn_owned_resource_refresh(async move {
            let _admission = admission;
            runtime.trace_resource_refresh("supervisor_ready");
            let result = runtime.refresh_context_resources_owned(explicit).await;
            runtime.trace_resource_refresh("supervisor_done");
            let _ = send.send(result);
        })?;
        receive
            .await
            .context("resource refresh supervisor failed")?
    }
    async fn refresh_context_resources_owned(
        &self,
        explicit: bool,
    ) -> Result<Arc<ResourceObservation>> {
        // Logical single-flight survives owner waits without holding the I/O
        // lock. Joining ensures capture the original flight's published view.
        let _flight = self.claim_resource_refresh().await?;
        if explicit {
            self.inner
                .resources
                .registry
                .invalidate(ResourceInvalidation::ExplicitRefresh)?;
        }
        let mut reordered = false;
        let result = loop {
            self.trace_resource_refresh("source_owner_start");
            let owner = self.reserve_resource_source().await?;
            self.trace_resource_refresh("source_owner_ready");
            let source = self.capture_resource_refresh_source(&owner)?;
            drop(owner);
            if !explicit {
                if let Ok(value) = self.inner.resources.registry.capture(&source.source) {
                    break Ok(value);
                }
            }
            let refresh = self.lock_context_resource_refresh().await?;
            #[cfg(test)]
            self.inner.resources.attempts.fetch_add(1, Ordering::AcqRel);
            let runtime = self.clone();
            self.trace_resource_refresh("blocking_dispatch");
            let prepared = tokio::task::spawn_blocking(move || {
                let _refresh = refresh;
                runtime.prepare_context_resources_sync(source)
            })
            .await
            .context("resource refresh physical worker failed")?;
            self.trace_resource_refresh("blocking_returned");
            let result = match prepared {
                Ok(prepared) => {
                    self.trace_resource_refresh("publication_owner_start");
                    match self.reserve_resource_source().await {
                        Ok(owner) => {
                            self.trace_resource_refresh("publication_owner_ready");
                            self.publish_context_resources(prepared, owner)
                        }
                        Err(error) => {
                            self.inner
                                .resources
                                .registry
                                .fail_prepared(prepared.prepared)?;
                            Err(error)
                        }
                    }
                }
                Err(error) => Err(error),
            };
            match result
                .as_ref()
                .err()
                .and_then(|error| error.downcast_ref::<ResourceObservationError>())
            {
                Some(ResourceObservationError::InventoryContended) => {
                    self.trace_resource_refresh("inventory_contended");
                    return result;
                }
                Some(ResourceObservationError::InventorySnapshotChanged) if !reordered => {
                    reordered = true;
                }
                _ => break result,
            }
        };
        let mut failure = self
            .inner
            .resources
            .last_failure
            .lock()
            .map_err(|_| anyhow!("resource refresh failure observation poisoned"))?;
        if result.is_ok() {
            *failure = None;
        } else if !matches!(
            result
                .as_ref()
                .err()
                .and_then(|error| error.downcast_ref::<mutation_owner::MutationOwnerError>()),
            Some(mutation_owner::MutationOwnerError::Busy)
        ) {
            *failure = result.as_ref().err().map(RefreshFailure::from_error);
        }
        result
    }
    pub(super) fn context_resource_source(
        &self,
        state: &AgentState,
        config: &ConfigSnapshot,
    ) -> Result<ContextResourceSource> {
        let root = self
            .inner
            .mutation_owner
            .capture()?
            .context("plan source has no root")?;
        self.context_resource_source_with_root(state, config, &root)
    }

    pub(super) fn context_resource_source_with_root(
        &self,
        state: &AgentState,
        config: &ConfigSnapshot,
        root: &super::resident_state::AgentSnapshot,
    ) -> Result<ContextResourceSource> {
        let workspace = state.active_workspace_entry.as_ref();
        let selector = Sha256::digest(serde_json::to_vec(&state.active_skills)?);
        let work = root
            .work
            .as_ref()
            .context("plan source has no prepared Work")?;
        anyhow::ensure!(
            work.scope() == &self.inner.resources.scope,
            "plan source Work scope differs"
        );
        let captured =
            work.capture(&super::context_capture::context_work_capture_request(state))?;
        let mut plans = Vec::new();
        for value in &captured.records {
            if let super::resident_work::CanonicalWorkRecord::Work(item) = &value.record {
                let hash = item.plan_artifact.as_ref().map(|artifact| &artifact.hash);
                plans.push(ContextPlanSource {
                    work_item_id: item.id.clone(),
                    recorded_hash: hash.cloned(),
                });
            }
        }
        plans.sort_by(|left, right| left.work_item_id.cmp(&right.work_item_id));
        Ok(ContextResourceSource {
            scope: self.inner.resources.scope.clone(),
            agent_home: self.agent_home(),
            user_home: config.user_home_dir.clone(),
            workspace_id: workspace.map(|entry| entry.workspace_id.clone()),
            workspace_anchor: self
                .workspace_anchor_for_state_ref(state)
                .map(Path::to_path_buf),
            execution_root_id: workspace.map(|entry| entry.execution_root_id.clone()),
            execution_root: workspace.map(|entry| entry.execution_root.clone()),
            include_user_skills: state.id == self.inner.default_agent_id,
            config_generation: config.resource_generation,
            active_skills_selector: selector.into(),
            plans,
        })
    }
    pub(super) fn capture_context_resources(
        &self,
        state: &AgentState,
        config: &ConfigSnapshot,
    ) -> Result<Arc<ResourceObservation>> {
        let root = self
            .inner
            .mutation_owner
            .capture()?
            .context("plan source has no root")?;
        self.capture_context_resources_from_root(state, &root, config)
    }

    pub(super) fn capture_context_resources_from_root(
        &self,
        state: &AgentState,
        root: &super::resident_state::AgentSnapshot,
        config: &ConfigSnapshot,
    ) -> Result<Arc<ResourceObservation>> {
        let source = self.context_resource_source_with_root(state, config, root)?;
        let _fence = self
            .inner
            .resources
            .gate
            .ready_for(&self.inner.resources.registry)?;
        self.inner
            .resources
            .registry
            .capture(&source)
            .map_err(|error| self.context_resource_capture_error(error))
    }
    pub(super) fn capture_instruction_resources(
        &self,
        root: &super::resident_state::AgentSnapshot,
        config: &ConfigSnapshot,
    ) -> Result<super::resource_observation::InstructionResourceRead> {
        anyhow::ensure!(
            root.state.id == self.inner.resources.scope.agent_id
                && root.token.identity_incarnation
                    == self.inner.resources.scope.identity_incarnation,
            "instruction resource Root scope differs"
        );
        let source = self.context_resource_source_with_root(&root.state, config, root)?;
        let _fence = self
            .inner
            .resources
            .gate
            .ready_for(&self.inner.resources.registry)?;
        self.inner
            .resources
            .registry
            .capture_instructions(&source)
            .map_err(|error| self.context_resource_capture_error(error))
    }
    fn context_resource_capture_error(&self, error: anyhow::Error) -> anyhow::Error {
        if matches!(
            self.inner.resources.registry.freshness(),
            Ok(
                super::resource_observation::ResourceFreshness::RefreshFailed
                    | super::resource_observation::ResourceFreshness::Unobserved
            )
        ) {
            if let Ok(failure) = self.inner.resources.last_failure.lock() {
                if let Some(failure) = *failure {
                    return failure.error();
                }
            }
        }
        error
    }
    fn capture_resource_refresh_source(
        &self,
        owner: &mutation_owner::MutationReservation,
    ) -> Result<ResourceRefreshSource> {
        let root = owner
            .capture_ready_snapshot()?
            .context("resource source has no published root")?;
        let state = root.state.clone();
        drop(root);
        let config = self.inner.config_snapshot.load_full();
        let source = self.context_resource_source(&state, &config)?;
        // A queued notification can reach this path after another refresh has
        // already installed the same source. Keep its physical aliases intact.
        if self.inner.resources.registry.capture(&source).is_err() {
            self.inner.resources.gate.set_paths(
                &self.inner.resources.registry,
                resource_dependency_paths(&source),
            )?;
        }
        drop(
            self.inner
                .resources
                .gate
                .ready_for(&self.inner.resources.registry)?,
        );
        self.trace_resource_refresh("source_done");
        Ok(ResourceRefreshSource { state, source })
    }

    fn prepare_context_resources_sync(
        &self,
        captured: ResourceRefreshSource,
    ) -> Result<PreparedContextResources> {
        self.trace_resource_refresh("physical_start");
        let resources = &self.inner.resources;
        anyhow::ensure!(
            !resources.closed.load(Ordering::Acquire),
            ResourceObservationError::NotReady(
                super::resource_observation::ResourceFreshness::Closed
            )
        );
        let ResourceRefreshSource { state, source } = captured;
        let inventory = match self.inner.host_bridge.as_ref() {
            Some(bridge) => bridge.skills_registry()?,
            None => resources.standalone_skills.clone(),
        };
        let base = inventory
            .try_read()
            .map_err(|_| ResourceObservationError::InventoryContended)?
            .clone();
        let mut candidate = None;
        let read = || {
            #[cfg(test)]
            resources.reads.fetch_add(1, Ordering::AcqRel);
            #[cfg(test)]
            let checkpoint = resources.checkpoint.lock().unwrap().take();
            #[cfg(test)]
            if let Some(checkpoint) = checkpoint {
                *checkpoint.inventory_base.lock().unwrap() = Some(base.clone());
                checkpoint.reached.notify_one();
                let mut released = checkpoint.released.lock().unwrap();
                while !*released {
                    released = checkpoint.release.wait(released).unwrap();
                }
            }
            // The refresh ticket already exists. Discover aliases before body
            // reads so writes through another alias can obsolete that ticket.
            let paths = physical_resource_dependency_paths(&source)?;
            resources
                .gate
                .set_paths(&resources.registry, resources.gate.resolve_paths(paths)?)?;
            drop(resources.gate.ready_for(&resources.registry)?);
            // Parser scratch exits before the independent Host skill inventory is retained.
            self.trace_resource_refresh("templates_start");
            let agent_templates_catalog =
                discover_agent_templates_catalog(source.user_home.as_deref(), &source.agent_home);
            self.trace_resource_refresh("catalogue_start");
            let mut catalogue = base.clone();
            let roots = effective_skill_root_registrations(
                if source.include_user_skills {
                    SkillVisibility::DefaultAgent
                } else {
                    SkillVisibility::NonDefaultAgent
                },
                source.user_home.as_deref(),
                &source.scope.agent_id,
                &source.agent_home,
                source.execution_root.as_deref(),
            );
            catalogue.sync_effective_roots(roots.clone())?;
            for root in catalogue.roots() {
                if let crate::types::SkillRootScanStatus::Failed { error } = &root.scan_status {
                    bail!("context skill catalogue read failed: {error}");
                }
            }
            let catalogue = Arc::new(catalogue);
            let mut skills = skills_runtime_view_from_catalog(
                catalogue.effective_catalog_for_roots(&roots),
                &roots,
                &state.active_skills,
            )?;
            skills.agent_templates_catalog = agent_templates_catalog;
            self.trace_resource_refresh("plans_start");
            let mut plans = std::collections::BTreeMap::new();
            for plan in &source.plans {
                let observed = crate::work_item_plan::observe_plan_artifact(
                    &source.agent_home,
                    &source.scope.agent_id,
                    &plan.work_item_id,
                    plan.recorded_hash.is_some(),
                )?;
                plans.insert(plan.work_item_id.clone(), observed);
            }
            self.trace_resource_refresh("guidance_start");
            let guidance = crate::agents_md::load_agents_md_for_agent(
                &source.scope.agent_id,
                source.user_home.as_deref(),
                &source.agent_home,
                source.workspace_anchor.as_deref(),
            )?;
            self.trace_resource_refresh("memory_start");
            let memory = load_agent_memory(&source.agent_home)?;
            self.trace_resource_refresh("notes_start");
            let notes =
                crate::notes_catalog::render_agent_home_notes_catalog_checked(&source.agent_home)?;
            self.trace_resource_refresh("body_done");
            let body = ContextResourceBody {
                guidance,
                memory,
                notes,
                skills,
                plans,
                _host_catalogue: Some(catalogue.clone()),
            };
            candidate = Some(catalogue);
            Ok(body)
        };
        let prepared = resources.registry.prepare_refresh(&source, read)?;
        Ok(PreparedContextResources {
            prepared,
            inventory,
            base,
            catalogue: candidate.context("resource catalogue candidate missing")?,
        })
    }

    fn publish_context_resources(
        &self,
        prepared: PreparedContextResources,
        owner: mutation_owner::MutationReservation,
    ) -> Result<Arc<ResourceObservation>> {
        let resources = &self.inner.resources;
        let PreparedContextResources {
            prepared,
            inventory,
            base,
            catalogue,
        } = prepared;
        resources
            .registry
            .publish_refresh_fenced(prepared, owner, |owner, expected| {
                self.trace_resource_refresh("publication_validate_start");
                anyhow::ensure!(
                    !resources.closed.load(Ordering::Acquire),
                    ResourceObservationError::NotReady(
                        super::resource_observation::ResourceFreshness::Closed
                    )
                );
                let root = owner
                    .capture_ready_snapshot()?
                    .context("resource validation has no published root")?;
                let current_config = self.inner.config_snapshot.load_full();
                let actual = self.context_resource_source(&root.state, &current_config)?;
                anyhow::ensure!(actual == *expected, ResourceObservationError::SourceChanged);
                let fence = resources.gate.ready_for(&resources.registry)?;
                let mut inventory = inventory
                    .try_write()
                    .map_err(|_| ResourceObservationError::InventoryContended)?;
                anyhow::ensure!(
                    inventory.same_snapshot(&base),
                    ResourceObservationError::InventorySnapshotChanged
                );
                *inventory = catalogue.as_ref().clone();
                drop(inventory);
                self.trace_resource_refresh("publication_ready");
                Ok(fence)
            })
    }
    #[cfg(test)]
    pub(crate) fn begin_context_resource_write(
        &self,
    ) -> Result<crate::host::resource_writes::ResourceWrite> {
        self.begin_context_resource_write_for_paths(Vec::new())
    }
    pub(crate) fn begin_context_resource_write_for_paths(
        &self,
        mut paths: Vec<PathBuf>,
    ) -> Result<crate::host::resource_writes::ResourceWrite> {
        anyhow::ensure!(
            !self.inner.resources.closed.load(Ordering::Acquire),
            ResourceObservationError::NotReady(
                super::resource_observation::ResourceFreshness::Closed
            )
        );
        paths.push(self.agent_home());
        self.inner.resources.gate.begin_path_write(paths)
    }
}

fn resource_dependency_paths(source: &ContextResourceSource) -> Vec<PathBuf> {
    let mut paths = vec![source.agent_home.clone()];
    if let Some(anchor) = &source.workspace_anchor {
        paths.push(anchor.join("AGENTS.md"));
        paths.push(anchor.join("CLAUDE.md"));
    }
    if let Some(root) = &source.execution_root {
        paths.extend(
            crate::skills::SKILL_ROOT_SUFFIXES
                .iter()
                .map(|suffix| root.join(suffix)),
        );
    }
    if let Some(home) = &source.user_home {
        paths.push(home.join(".agents/AGENTS.md"));
        paths.push(home.join(".agents/agent_templates"));
        // Non-default agents may attach a library skill by symlink.
        paths.extend(crate::skills::user_global_skill_root_candidates(home));
    }
    paths
}

fn physical_resource_dependency_paths(source: &ContextResourceSource) -> Result<Vec<PathBuf>> {
    let mut paths = resource_dependency_paths(source);
    paths.extend(
        ["AGENTS.md", "memory/operator.md", "memory/self.md", "notes"]
            .map(|suffix| source.agent_home.join(suffix)),
    );
    paths.extend(
        source
            .plans
            .iter()
            .map(|plan| crate::work_item_plan::plan_path(&source.agent_home, &plan.work_item_id)),
    );
    let mut skill_roots = crate::skills::SKILL_ROOT_SUFFIXES
        .iter()
        .map(|suffix| source.agent_home.join(suffix))
        .collect::<Vec<_>>();
    if let Some(root) = &source.execution_root {
        skill_roots.extend(
            crate::skills::SKILL_ROOT_SUFFIXES
                .iter()
                .map(|suffix| root.join(suffix)),
        );
    }
    if source.include_user_skills {
        if let Some(home) = &source.user_home {
            skill_roots.extend(crate::skills::user_global_skill_root_candidates(home));
        }
    }
    for root in skill_roots {
        paths.push(root.clone());
        append_catalogue_dependency_paths(&mut paths, &root, &["SKILL.md"])?;
    }
    let mut template_roots = vec![source.agent_home.join("agent_templates")];
    if let Some(home) = &source.user_home {
        template_roots.push(home.join(".agents/agent_templates"));
    }
    for root in template_roots {
        paths.push(root.clone());
        append_catalogue_dependency_paths(
            &mut paths,
            &root,
            &["AGENTS.md", "template.toml", "skills.toml"],
        )?;
    }
    Ok(paths)
}

// Match the catalogues' one-level traversal, without scanning skill assets or
// unrelated AgentHome history/artifacts. Entrypoints may themselves be links.
fn append_catalogue_dependency_paths(
    paths: &mut Vec<PathBuf>,
    root: &Path,
    files: &[&str],
) -> Result<()> {
    let Ok(entries) = crate::diagnostics::io_probe::read_dir(root) else {
        return Ok(());
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() || kind.is_symlink() {
            let path = entry.path();
            paths.push(path.clone());
            paths.extend(files.iter().map(|name| path.join(name)));
        }
    }
    Ok(())
}

#[cfg(holon_lib_test_shard = "a")]
#[cfg(test)]
mod tests;
