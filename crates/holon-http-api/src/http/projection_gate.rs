use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    sync::{Arc, Mutex},
};

use axum::{body::Bytes, http::StatusCode, Json};
use serde_json::{json, Value};
use tokio::{
    sync::{watch, OwnedSemaphorePermit, Semaphore},
    time::{Duration, Instant},
};

use crate::diagnostics;
use crate::runtime_db::RuntimeDbReadScope;

mod owned;
mod preflight;
use owned::BuildLease;

const DEFAULT_MAX_LEADERS: usize = crate::config::DEFAULT_API_PROJECTION_MAX_LEADERS as usize;
const DEFAULT_TTL: Duration =
    Duration::from_millis(crate::config::DEFAULT_API_PROJECTION_CACHE_TTL_MS);
pub(crate) const DEFAULT_BUILD_BUDGET: Duration = Duration::from_secs(10);
/// How long the last successful build for a projection key may be served as
/// a stale fallback after a retryable (service-unavailable) assembly
/// failure. Projection assembly budgets are ten seconds; one fallback window
/// covers client retries through a saturation burst without serving
/// arbitrarily old projections.
pub(crate) const PROJECTION_STALE_FALLBACK_MAX_AGE: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum ProjectionKey {
    AgentsList(Option<String>),
    AgentsRosterSnapshot(String),
    Subagents(String, String),
    AgentProjectionSnapshot(String, String),
    AgentState(String),
    AgentStateEpoch {
        agent_id: String,
        incarnation: u64,
        identity_revision: u64,
    },
    RuntimeStatus,
}

impl ProjectionKey {
    fn allows_stale_fallback(&self) -> bool {
        matches!(
            self,
            Self::AgentsRosterSnapshot(_)
                | Self::AgentProjectionSnapshot(_, _)
                | Self::AgentStateEpoch { .. }
                | Self::RuntimeStatus
        )
    }

    fn caches_ready_entry(&self) -> bool {
        !matches!(
            self,
            Self::AgentState(_) | Self::AgentStateEpoch { .. } | Self::RuntimeStatus
        )
    }

    fn allows_stale_fallback_for(&self, failure: &ProjectionFailure) -> bool {
        self.allows_stale_fallback()
            && is_retryable_service_unavailable(failure)
            && failure.error_code() != Some("agent_reconciliation_pending")
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ProjectionFailure {
    status: StatusCode,
    body: Value,
    pub(super) state_diagnostic: Option<super::state::StateDiagnostic>,
}

impl ProjectionFailure {
    pub(super) fn with_state_diagnostic(
        mut self,
        diagnostic: super::state::StateDiagnostic,
    ) -> Self {
        self.state_diagnostic = Some(diagnostic);
        self
    }

    pub(super) fn leader_cancelled() -> Self {
        Self {
            state_diagnostic: None,
            status: StatusCode::SERVICE_UNAVAILABLE,
            body: json!({
                "ok": false,
                "error": "projection leader was cancelled",
                "code": "projection_leader_cancelled",
                "retryable": true,
            }),
        }
    }

    pub(crate) fn into_http_error(self) -> (StatusCode, Json<Value>) {
        (self.status, Json(self.body))
    }

    pub(crate) fn status(&self) -> StatusCode {
        self.status
    }

    pub(crate) fn error_code(&self) -> Option<&str> {
        self.body.get("code").and_then(Value::as_str)
    }

    pub(crate) fn retryable(&self) -> Option<bool> {
        self.body.get("retryable").and_then(Value::as_bool)
    }
}

impl From<(StatusCode, Json<Value>)> for ProjectionFailure {
    fn from((status, Json(body)): (StatusCode, Json<Value>)) -> Self {
        Self {
            status,
            body,
            state_diagnostic: None,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) enum ProjectionGateError {
    Build(ProjectionFailure),
    /// The assembly failed retryably and a fresh-enough last good projection
    /// exists. Carries the stale bytes so the caller serves them with the
    /// stale marker instead of a bare success the client would read as fresh.
    StaleServed(Bytes),
    Rejected,
}

type ProjectionResult = Result<Bytes, ProjectionFailure>;
type ProjectionDelivery = Result<Bytes, ProjectionGateError>;

/// The stale fallback must not fire for every HTTP 503: this crate
/// deliberately maps the non-retryable `runtime_db_quarantined` error onto
/// HTTP 503 with `retryable: false` in its envelope. Only assembly failures
/// whose envelope opts into retry (`retryable: true`, e.g. the snapshot
/// budget timeout or a cancelled leader) may serve the last good projection.
fn is_retryable_service_unavailable(failure: &ProjectionFailure) -> bool {
    failure.status == StatusCode::SERVICE_UNAVAILABLE
        && failure.body.get("retryable") == Some(&Value::Bool(true))
}

#[derive(Debug, Clone)]
enum FlightState {
    Pending,
    Finished(ProjectionDelivery),
}

#[derive(Debug)]
struct Flight {
    state: watch::Sender<FlightState>,
    scope: Option<RuntimeDbReadScope>,
    deadline: Option<Instant>,
}

#[derive(Debug)]
enum Entry {
    InFlight {
        flight: Arc<Flight>,
        waiters: HashMap<u64, Instant>,
    },
    Ready {
        bytes: Bytes,
        expires_at: Instant,
    },
}

#[derive(Debug)]
struct StaleEntry {
    bytes: Bytes,
    built_at: Instant,
}

#[derive(Debug, Default)]
struct GateState {
    entries: HashMap<ProjectionKey, Entry>,
    stale: HashMap<ProjectionKey, StaleEntry>,
    tasks: tokio::task::JoinSet<()>,
    preflights: HashMap<u64, RuntimeDbReadScope>,
    next_waiter: u64,
    next_preflight: u64,
    preflight_waiters: VecDeque<preflight::PreflightWaiter>,
    next_preflight_waiter: u64,
    closed: bool,
}

#[derive(Debug)]
pub(crate) struct ProjectionGate {
    state: Mutex<GateState>,
    leaders: Arc<Semaphore>,
    preflight_workers: Arc<Semaphore>,
    ttl: Duration,
    stale_max_age: Duration,
    drain: tokio::sync::Mutex<()>,
    #[cfg(test)]
    stale_deliveries: std::sync::atomic::AtomicU64,
}

impl Default for ProjectionGate {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_LEADERS, DEFAULT_TTL)
    }
}

impl ProjectionGate {
    pub(super) fn new(max_leaders: usize, ttl: Duration) -> Self {
        Self::new_with_stale_max_age(max_leaders, ttl, PROJECTION_STALE_FALLBACK_MAX_AGE)
    }

    fn new_with_stale_max_age(max_leaders: usize, ttl: Duration, stale_max_age: Duration) -> Self {
        Self {
            state: Mutex::new(GateState::default()),
            leaders: Arc::new(Semaphore::new(max_leaders)),
            preflight_workers: Arc::new(Semaphore::new(preflight::MAX_WORKERS)),
            ttl,
            stale_max_age,
            drain: tokio::sync::Mutex::new(()),
            #[cfg(test)]
            stale_deliveries: std::sync::atomic::AtomicU64::new(0),
        }
    }

    #[cfg(test)]
    pub(crate) async fn run<F, Fut>(
        &self,
        key: ProjectionKey,
        build: F,
    ) -> Result<Bytes, ProjectionGateError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = ProjectionResult>,
    {
        enum Decision<'a> {
            Ready(Bytes),
            Wait(Arc<Flight>),
            Lead(LeaderGuard<'a>),
            Reject,
        }

        let decision = {
            let _decision = diagnostics::attribution::PROJECTION_GATE.start();
            let mut state = self.state.lock().expect("projection gate lock poisoned");
            let now = Instant::now();
            match state.entries.get(&key) {
                _ if state.closed => {
                    diagnostics::record_projection_gate_rejected();
                    Decision::Reject
                }
                Some(Entry::Ready { bytes, expires_at }) if *expires_at > now => {
                    diagnostics::record_projection_gate_cache_hit();
                    Decision::Ready(bytes.clone())
                }
                Some(Entry::InFlight { flight, .. }) => {
                    diagnostics::record_projection_gate_cache_miss();
                    diagnostics::record_projection_gate_joined_waiter();
                    Decision::Wait(Arc::clone(flight))
                }
                _ => {
                    state.entries.retain(|_, entry| {
                        !matches!(
                            entry,
                            Entry::Ready { expires_at, .. } if *expires_at <= now
                        )
                    });
                    diagnostics::record_projection_gate_cache_miss();
                    match Arc::clone(&self.leaders).try_acquire_owned() {
                        Ok(permit) => {
                            let (flight_state, _) = watch::channel(FlightState::Pending);
                            let flight = Arc::new(Flight {
                                state: flight_state,
                                scope: None,
                                deadline: None,
                            });
                            state.entries.insert(
                                key.clone(),
                                Entry::InFlight {
                                    flight: Arc::clone(&flight),
                                    waiters: HashMap::new(),
                                },
                            );
                            Decision::Lead(LeaderGuard::new(self, key, flight, permit))
                        }
                        Err(_) => {
                            diagnostics::record_projection_gate_rejected();
                            Decision::Reject
                        }
                    }
                }
            }
        };

        match decision {
            Decision::Ready(bytes) => Ok(bytes),
            Decision::Wait(flight) => {
                let _wait = diagnostics::attribution::PROJECTION_FOLLOWER.start();
                self.record_delivery(wait_for_flight(flight).await)
            }
            Decision::Lead(mut guard) => {
                let _build = diagnostics::attribution::PROJECTION_BUILD.start();
                let result = build().await;
                if result.is_err() {
                    diagnostics::record_projection_gate_failed();
                }
                self.record_delivery(guard.finish(result))
            }
            Decision::Reject => Err(ProjectionGateError::Rejected),
        }
    }

    /// Model controls must not be overwritten by a cached pre-mutation snapshot.
    pub(crate) fn invalidate_agent(&self, agent_id: &str) {
        let affected = |key: &ProjectionKey| match key {
            ProjectionKey::AgentState(id)
            | ProjectionKey::AgentStateEpoch { agent_id: id, .. }
            | ProjectionKey::AgentProjectionSnapshot(id, _) => id == agent_id,
            ProjectionKey::AgentsList(_)
            | ProjectionKey::AgentsRosterSnapshot(_)
            | ProjectionKey::Subagents(_, _)
            | ProjectionKey::RuntimeStatus => true,
        };
        let mut state = self.state.lock().expect("projection gate lock poisoned");
        state.stale.retain(|key, _| !affected(key));
        state.entries.retain(|key, entry| {
            if !affected(key) {
                return true;
            }
            if let Entry::InFlight { flight, .. } = entry {
                let _ = close_flight(flight, Err(ProjectionFailure::leader_cancelled().into()));
            }
            false
        });
    }

    /// Profile-wide ACP model refreshes can update cached choices for any agent
    /// sharing that harness profile, so drop cached projections across agents.
    pub(crate) fn invalidate_all(&self) {
        let mut state = self.state.lock().expect("projection gate lock poisoned");
        state.stale.clear();
        for (_, entry) in state.entries.drain() {
            if let Entry::InFlight { flight, .. } = entry {
                let _ = close_flight(&flight, Err(ProjectionFailure::leader_cancelled().into()));
            }
        }
    }
}

impl GateState {
    fn fresh_stale_bytes(&mut self, key: &ProjectionKey, max_age: Duration) -> Option<Bytes> {
        match self.stale.get(key) {
            Some(entry) if entry.built_at.elapsed() <= max_age => Some(entry.bytes.clone()),
            Some(_) => {
                // Expired fallback entries have no other cleanup path; drop
                // them on access so long-lived processes do not accumulate
                // per-key stale bytes without bound.
                self.stale.remove(key);
                diagnostics::record_projection_gate_stale_expired();
                None
            }
            None => None,
        }
    }
}

struct LeaderGuard<'a> {
    gate: &'a ProjectionGate,
    key: ProjectionKey,
    flight: Arc<Flight>,
    _lease: Arc<BuildLease>,
    finished: bool,
}

impl<'a> LeaderGuard<'a> {
    #[cfg(test)]
    fn new(
        gate: &'a ProjectionGate,
        key: ProjectionKey,
        flight: Arc<Flight>,
        permit: OwnedSemaphorePermit,
    ) -> Self {
        Self::with_lease(gate, key, flight, Arc::new(BuildLease::new(permit)))
    }

    fn with_lease(
        gate: &'a ProjectionGate,
        key: ProjectionKey,
        flight: Arc<Flight>,
        lease: Arc<BuildLease>,
    ) -> Self {
        diagnostics::record_projection_gate_leader_started();
        Self {
            gate,
            key,
            flight,
            _lease: lease,
            finished: false,
        }
    }

    fn finish(&mut self, result: ProjectionResult) -> ProjectionDelivery {
        let mut state = self
            .gate
            .state
            .lock()
            .expect("projection gate lock poisoned");
        if self.flight.scope.is_some()
            && entry_matches_flight(state.entries.get(&self.key), &self.flight)
            && !owned::has_live_waiters(&state, &self.key, &self.flight)
        {
            state.entries.remove(&self.key);
            let failure = match &result {
                Err(failure) if !is_retryable_service_unavailable(failure) => failure.clone(),
                _ if self
                    .flight
                    .deadline
                    .is_some_and(|deadline| deadline <= Instant::now()) =>
                {
                    ProjectionFailure::deadline_exhausted()
                }
                _ => ProjectionFailure::leader_cancelled(),
            };
            let _ = close_flight(&self.flight, Err(failure.into()));
        }
        let delivery = if entry_matches_flight(state.entries.get(&self.key), &self.flight) {
            match result {
                Ok(bytes) => {
                    // Sweep expired entries on insert. Cleanup on access
                    // alone would let never-revisited keys (request-derived
                    // per-agent projections) accumulate stale bytes without
                    // bound in long-lived processes.
                    let built_at = Instant::now();
                    let max_age = self.gate.stale_max_age;
                    let before = state.stale.len();
                    state
                        .stale
                        .retain(|_, entry| entry.built_at.elapsed() <= max_age);
                    diagnostics::record_projection_gate_stale_expired_by(
                        (before - state.stale.len()) as u64,
                    );
                    // State and RuntimeStatus share only in-flight results:
                    // each later healthy request builds a fresh cut while
                    // retaining a bounded stale fallback for transient bursts.
                    if self.key.allows_stale_fallback() {
                        state.stale.insert(
                            self.key.clone(),
                            StaleEntry {
                                bytes: bytes.clone(),
                                built_at,
                            },
                        );
                    }
                    if self.key.caches_ready_entry() {
                        state.entries.insert(
                            self.key.clone(),
                            Entry::Ready {
                                bytes: bytes.clone(),
                                expires_at: Instant::now() + self.gate.ttl,
                            },
                        );
                    } else {
                        state.entries.remove(&self.key);
                    }
                    Ok(bytes)
                }
                Err(failure) => {
                    state.entries.remove(&self.key);
                    // Bind fallback to this terminal decision, never to a
                    // later cache generation observed by an awakened waiter.
                    match self
                        .key
                        .allows_stale_fallback_for(&failure)
                        .then(|| state.fresh_stale_bytes(&self.key, self.gate.stale_max_age))
                        .flatten()
                    {
                        Some(bytes) => Err(ProjectionGateError::StaleServed(bytes)),
                        None => Err(ProjectionGateError::Build(failure)),
                    }
                }
            }
        } else {
            Err(ProjectionFailure::leader_cancelled().into())
        };
        let delivery = close_flight(&self.flight, delivery);
        self.finished = true;
        delivery
    }
}

impl Drop for LeaderGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            let mut state = self
                .gate
                .state
                .lock()
                .expect("projection gate lock poisoned");
            let delivery = if entry_matches_flight(state.entries.get(&self.key), &self.flight) {
                state.entries.remove(&self.key);
                match (self.key.allows_stale_fallback() && self.flight.scope.is_none())
                    .then(|| state.fresh_stale_bytes(&self.key, self.gate.stale_max_age))
                    .flatten()
                {
                    Some(bytes) => Err(ProjectionGateError::StaleServed(bytes)),
                    None => Err(ProjectionFailure::leader_cancelled().into()),
                }
            } else {
                Err(ProjectionFailure::leader_cancelled().into())
            };
            let _ = close_flight(&self.flight, delivery);
            diagnostics::record_projection_gate_cancelled();
        }
        diagnostics::record_projection_gate_leader_finished();
    }
}

fn entry_matches_flight(entry: Option<&Entry>, flight: &Arc<Flight>) -> bool {
    matches!(
        entry,
        Some(Entry::InFlight { flight: current, .. }) if Arc::ptr_eq(current, flight)
    )
}

impl From<ProjectionFailure> for ProjectionGateError {
    fn from(failure: ProjectionFailure) -> Self {
        Self::Build(failure)
    }
}

/// Called only under the gate state lock. Terminal delivery is immutable even
/// when an invalidated worker finishes after a replacement flight has started.
fn close_flight(flight: &Flight, delivery: ProjectionDelivery) -> ProjectionDelivery {
    if let FlightState::Finished(committed) = &*flight.state.borrow() {
        return committed.clone();
    }
    flight
        .state
        .send_replace(FlightState::Finished(delivery.clone()));
    if let Some(scope) = &flight.scope {
        scope.cancel();
    }
    delivery
}

impl ProjectionGate {
    fn record_delivery(&self, delivery: ProjectionDelivery) -> ProjectionDelivery {
        if matches!(&delivery, Err(ProjectionGateError::StaleServed(_))) {
            tracing::warn!(
                "projection assembly failed retryably; serving the last good projection marked stale"
            );
            diagnostics::record_projection_gate_stale_served();
            // Keep per-gate assertions independent of concurrent requests.
            #[cfg(test)]
            self.stale_deliveries
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        delivery
    }
}

async fn wait_for_flight(flight: Arc<Flight>) -> ProjectionDelivery {
    let mut state = flight.state.subscribe();
    loop {
        if let FlightState::Finished(result) = state.borrow().clone() {
            return result;
        }
        if state.changed().await.is_err() {
            return Err(ProjectionFailure::leader_cancelled().into());
        }
    }
}

#[cfg(test)]
mod tests;
