//! `McpServerHost`: event-connection reuse and strict security-boundary
//! isolation for non-exclusive `push` and legacy `stream` MCP subscriptions
//! (`#5582`).
//!
//! Responsibilities owned here:
//! - Reuse a single MCP server process and event connection ONLY for bindings
//!   with an identical [`ServerInstanceKey`] (installation, resolved version,
//!   transport/launch config, credential identity & revision, effective event
//!   authorization, and execution environment).
//! - Single-flight concurrent startup so N concurrent initial subscriptions
//!   launch the server and connect once.
//! - Reference-counted leases with per-stream cancellation and deterministic
//!   idle release when the last binding detaches.
//! - Bounded per-stream isolation: slow consumers never stall peer streams;
//!   buffer overflow fails only the affected stream explicitly and recovers
//!   according to replay capability.
//! - Generation, credential, grant, and config fencing (`StreamFence`) rejecting
//!   late messages from superseded, revoked, or rotated streams before any
//!   `inbox.db` write.
//! - Unified instance crash backoff restart followed by independent per-binding
//!   authorization recheck and independent cursor recovery.
//!
//! Not owned here:
//! - MCP tool session pooling (`crate::mcp::tools` / `McpSessionPool`).
//! - Replayable GitHub `events/poll` coalescing (`replayable_stream.rs`).
//! - Exclusive single-consumer event sources (`source_host.rs`, `#5554`).
//! - Raw stdio framing or second-layer MCP multiplexing (owned by `uxc-mcp`).

mod cursor_expiry;
pub mod keys;
mod recovery_notice;
pub mod uxc_adapter;

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod exclusive_push_tests;
#[cfg(all(test, holon_lib_test_shard = "d"))]
mod real_multiplex_tests;
#[cfg(all(test, holon_lib_test_shard = "d"))]
mod real_open_rejection_tests;
#[cfg(all(test, holon_lib_test_shard = "d"))]
mod slow_discover_stdio_tests;
mod stream_error_message;
#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests;

pub use keys::{ServerInstanceKey, ServerInstanceSpec, DEFAULT_ISOLATION_CONTEXT};
pub use uxc_adapter::UxcEventServerFactory;
pub use uxc_mcp::EventItem;

use super::{
    check_worker_authorization, commit_mcp_items, descriptor_supports_persisted_mode,
    ensure_legacy_consumption_allowed,
    exclusive_identity::{self, ExclusivePushSourceKind, VerifiedExclusivePushIdentity},
    exclusive_lease::{
        ExclusiveCollectorCoordinator, ExclusiveCollectorMode, ExclusiveLeaseCommitGuard,
        ExclusiveLeaseError, ExclusiveLeaseFence, ExclusivePushAdmissionPolicy,
        ExclusivePushLeaseGuard,
    },
    load_current_binding, persist_binding_gap, record_health_degraded, retire_subscription,
    sleep_or_cancel,
    source_host::ExclusiveHostKey,
    CommitError, McpBatchProgress, PollConflictBackoff, PollFence, DEFAULT_POLL_MAX_EVENTS,
    INITIAL_RETRY_BACKOFF, MAX_BURST_POLL_PAGES, MAX_EVENT_CATALOG_PAGES, MAX_RETRY_BACKOFF,
    STREAM_AUTHORIZATION_INTERVAL,
};
use crate::{
    host::RuntimeHost,
    mcp::{
        diagnosis, effective_exclusive_push_admission, load_effective_mcp_config,
        ExclusiveCollectionPath, PersistedMcpSubscriptionConfig,
    },
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use holon_config::{ConnectorInstanceConfigFile, CredentialStoreLock};
use holon_inbox::{BindingStatus, BindingStopReason, InboxError, McpSubscriptionFailureKind};
use serde_json::Value;
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex as StdMutex,
    },
    time::Duration,
};
use thiserror::Error;
use tokio::{
    sync::{mpsc, watch, Notify},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;
use tracing::debug;
use uxc_mcp::{
    EventDescriptor, EventStreamEndReason, EventStreamMessage, ListEventsParams, ListEventsResult,
    PollEventsParams, PollEventsResult, StreamEventsParams,
};

const DEFAULT_STREAM_QUEUE_CAPACITY: usize = 64;
const DEFAULT_STOP_CONFIRM_TIMEOUT: Duration = Duration::from_secs(5);

/// Closed structured scope propagated from `uxc_adapter.rs` to stream recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StructuredStreamErrorScope {
    Host,
    Stream,
    Subscription,
    Protocol,
}

impl StructuredStreamErrorScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Stream => "stream",
            Self::Subscription => "subscription",
            Self::Protocol => "protocol",
        }
    }
}

/// Closed structured error code propagated from `uxc_adapter.rs` to stream
/// recovery without inspecting untrusted error message text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StructuredStreamErrorCode {
    InvalidCursor,
    CursorExpired,
    OutOfWindow,
    GetUpdatesConflict,
    AuthenticationFailed,
    PermissionDenied,
    InvalidArguments,
    IdentityUnavailable,
    UpstreamUnavailable,
    RateLimited,
    UnsupportedContractVersion,
    Unknown,
}

impl StructuredStreamErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidCursor => "INVALID_CURSOR",
            Self::CursorExpired => "CURSOR_EXPIRED",
            Self::OutOfWindow => "OUT_OF_WINDOW",
            Self::GetUpdatesConflict => "GET_UPDATES_CONFLICT",
            Self::AuthenticationFailed => "AUTHENTICATION_FAILED",
            Self::PermissionDenied => "PERMISSION_DENIED",
            Self::InvalidArguments => "INVALID_ARGUMENTS",
            Self::IdentityUnavailable => "IDENTITY_UNAVAILABLE",
            Self::UpstreamUnavailable => "UPSTREAM_UNAVAILABLE",
            Self::RateLimited => "RATE_LIMITED",
            Self::UnsupportedContractVersion => "UNSUPPORTED_CONTRACT_VERSION",
            Self::Unknown => "UNKNOWN",
        }
    }
}

/// Sanitized structured termination metadata extracted strictly from closed
/// JSON-RPC `error.data` fields, plus an optional redacted diagnostic derived
/// from the untrusted `error.message` for structured `events/stream`
/// rejections.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructuredStreamTermination {
    pub json_rpc_code: Option<i64>,
    pub code: StructuredStreamErrorCode,
    pub scope: Option<StructuredStreamErrorScope>,
    pub retryable: bool,
    pub retry_after_ms: Option<u64>,
    /// Bounded single-line snippet of the untrusted server `error.message`,
    /// produced only by [`stream_error_message::sanitize`].
    pub message_snippet: Option<String>,
}

/// Sanitized transport-level errors distinguishing shared connection failure
/// from single-stream rejection or expired resume cursor.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EventTransportError {
    #[error("{summary}")]
    ConnectionLost {
        summary: String,
        kind: Option<McpSubscriptionFailureKind>,
    },
    #[error("{summary}")]
    StreamRejected {
        summary: String,
        kind: Option<McpSubscriptionFailureKind>,
        retryable: bool,
        termination: Option<StructuredStreamTermination>,
    },
    #[error("{summary}")]
    CursorExpired {
        summary: String,
        termination: Option<StructuredStreamTermination>,
    },
}

/// Sanitized read error returned by [`EventStreamReader::next`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StreamReadError {
    #[error("MCP event stream bounded queue overflowed")]
    StreamOverflow,
    #[error("{summary}")]
    StreamFailed {
        summary: String,
        kind: Option<McpSubscriptionFailureKind>,
        retryable: bool,
        cursor_expired: bool,
        termination: Option<StructuredStreamTermination>,
    },
    #[error("{summary}")]
    ConnectionLost {
        summary: String,
        kind: Option<McpSubscriptionFailureKind>,
    },
}

/// Sanitized error returned by [`MultiplexedEventConnection::poll_events`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PollTransportError {
    /// Retryable `GET_UPDATES_CONFLICT` on stdio without tearing down the
    /// shared connection.
    #[error("{summary}")]
    Conflict { summary: String },
    /// Single-poll error that does not break the shared connection for peer
    /// bindings (remote JSON-RPC error, invalid cursor type, auth failure, etc.).
    #[error("{summary}")]
    RequestFailed {
        summary: String,
        kind: Option<McpSubscriptionFailureKind>,
    },
    /// Shared connection / child process failed; triggers unified instance
    /// backoff restart across attached bindings.
    #[error("{summary}")]
    ConnectionLost {
        summary: String,
        kind: Option<McpSubscriptionFailureKind>,
    },
}

/// Independent reader handle for one `events/stream` subscription on a shared
/// [`MultiplexedEventConnection`].
#[async_trait]
pub trait EventStreamReader: Send {
    async fn next(&mut self) -> Result<Option<EventStreamMessage>, StreamReadError>;
    async fn cancel(self: Box<Self>) -> Result<(), EventTransportError>;
}

/// Secret-free server discovery summary required by [`McpServerHost`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventServerDiscovery {
    pub events_capable: bool,
    pub server_name: Option<String>,
    pub server_version: Option<String>,
}

/// One shared MCP server connection hosting zero or more independent
/// `events/poll` callers and `events/stream` subscriptions.
#[async_trait]
pub trait MultiplexedEventConnection: Send + Sync {
    async fn discover(&self) -> Result<EventServerDiscovery, EventTransportError>;
    async fn list_events_page(
        &self,
        params: ListEventsParams,
    ) -> Result<ListEventsResult, EventTransportError>;
    async fn poll_events(
        &self,
        params: PollEventsParams,
    ) -> Result<PollEventsResult, PollTransportError>;
    async fn open_stream(
        &self,
        params: StreamEventsParams,
    ) -> Result<Box<dyn EventStreamReader>, EventTransportError>;
    async fn close(&self) -> Result<(), EventTransportError>;
}

/// Factory establishing shared event connections for [`McpServerHost`].
#[async_trait]
pub trait EventServerFactory: Send + Sync {
    async fn connect(
        &self,
        spec: &ServerInstanceSpec,
    ) -> Result<Box<dyn MultiplexedEventConnection>, EventTransportError>;
}

/// Optional deterministic hook used by tests to pause consumers or inject
/// pre-commit faults without touching production control flow.
#[async_trait]
pub trait StreamDeliveryHook: Send + Sync {
    async fn before_commit(&self, binding_id: &str, item: &EventItem) -> StreamHookDecision;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamHookDecision {
    Proceed,
    /// Abort before the inbox commit transaction (simulating a pre-commit crash)
    /// and trigger a shared connection loss.
    CrashConnectionBeforeCommit,
}

/// Optional deterministic hook used by tests to inject gap-persistence
/// failures and verify that gap recording is never skipped before baseline
/// establishment.
#[async_trait]
pub trait GapPersistHook: Send + Sync {
    async fn before_persist_gap(&self, binding_id: &str, reason: &str) -> Result<(), &'static str>;
}

/// Tuning parameters for [`McpServerHost`].
#[derive(Clone)]
pub struct ServerHostTuning {
    pub stream_queue_capacity: usize,
    pub initial_restart_backoff: Duration,
    pub max_restart_backoff: Duration,
    pub idle_release_delay: Duration,
    pub auth_recheck_interval: Duration,
    pub stop_confirm_timeout: Duration,
    pub isolation_context: String,
    pub exclusive_push_admission: ExclusivePushAdmissionPolicy,
    pub delivery_hook: Option<Arc<dyn StreamDeliveryHook>>,
    pub gap_persist_hook: Option<Arc<dyn GapPersistHook>>,
}

impl Default for ServerHostTuning {
    fn default() -> Self {
        Self {
            stream_queue_capacity: DEFAULT_STREAM_QUEUE_CAPACITY,
            initial_restart_backoff: INITIAL_RETRY_BACKOFF,
            max_restart_backoff: MAX_RETRY_BACKOFF,
            idle_release_delay: Duration::ZERO,
            auth_recheck_interval: STREAM_AUTHORIZATION_INTERVAL,
            stop_confirm_timeout: DEFAULT_STOP_CONFIRM_TIMEOUT,
            isolation_context: DEFAULT_ISOLATION_CONTEXT.to_owned(),
            exclusive_push_admission: ExclusivePushAdmissionPolicy::allow_all(),
            delivery_hook: None,
            gap_persist_hook: None,
        }
    }
}

/// Secret-free snapshot of one managed server instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedInstanceSnapshot {
    pub short_id: String,
    pub connector_id: String,
    pub instance_generation: u64,
    pub ref_count: usize,
    pub conn_epoch: u64,
    pub connected: bool,
}

/// Secret-free diagnostic snapshot of [`McpServerHost`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerHostSnapshot {
    pub active_instances: Vec<ManagedInstanceSnapshot>,
    pub total_connects: u64,
    pub total_closes: u64,
}

/// Host-wide registry managing reusable event-only MCP server instances.
#[derive(Clone)]
pub struct McpServerHost {
    inner: Arc<ServerHostInner>,
}

impl Default for McpServerHost {
    fn default() -> Self {
        Self::new(Arc::new(UxcEventServerFactory), ServerHostTuning::default())
    }
}

struct ServerHostInner {
    recovery_notices: recovery_notice::Outages,
    instances: StdMutex<HashMap<ServerInstanceKey, Arc<ManagedInstance>>>,
    /// Retired instances whose supervisor tasks have not yet confirmed exit.
    /// Entries stay registered here until `SupervisorExitGuard` runs on
    /// confirmed supervisor exit so concurrent callers share the exact same
    /// stop-completion signal and never spawn a duplicate instance prematurely.
    stopping: StdMutex<HashMap<ServerInstanceKey, Vec<Arc<ManagedInstance>>>>,
    exclusive_coordinator: Option<ExclusiveCollectorCoordinator>,
    factory: StdMutex<Arc<dyn EventServerFactory>>,
    tuning: StdMutex<ServerHostTuning>,
    next_instance_generation: AtomicU64,
    total_connects: AtomicU64,
    total_closes: AtomicU64,
}

impl McpServerHost {
    pub fn new(factory: Arc<dyn EventServerFactory>, tuning: ServerHostTuning) -> Self {
        Self::new_inner(factory, tuning, None)
    }

    pub fn with_exclusive_coordinator(
        factory: Arc<dyn EventServerFactory>,
        tuning: ServerHostTuning,
        coordinator: ExclusiveCollectorCoordinator,
    ) -> Self {
        Self::new_inner(factory, tuning, Some(coordinator))
    }

    fn new_inner(
        factory: Arc<dyn EventServerFactory>,
        tuning: ServerHostTuning,
        exclusive_coordinator: Option<ExclusiveCollectorCoordinator>,
    ) -> Self {
        Self {
            inner: Arc::new(ServerHostInner {
                recovery_notices: Default::default(),
                instances: StdMutex::new(HashMap::new()),
                stopping: StdMutex::new(HashMap::new()),
                exclusive_coordinator,
                factory: StdMutex::new(factory),
                tuning: StdMutex::new(tuning),
                next_instance_generation: AtomicU64::new(1),
                total_connects: AtomicU64::new(0),
                total_closes: AtomicU64::new(0),
            }),
        }
    }

    pub fn tuning(&self) -> ServerHostTuning {
        self.inner.tuning.lock().unwrap().clone()
    }

    /// Update the explicit opt-in admission policy for known exclusive Push
    /// sources (defaults to denying all).
    pub fn set_exclusive_push_admission(&self, policy: ExclusivePushAdmissionPolicy) {
        self.inner.tuning.lock().unwrap().exclusive_push_admission = policy;
    }

    /// Update tuning parameters (used for isolated verification & tests).
    pub fn set_tuning(&self, tuning: ServerHostTuning) {
        *self.inner.tuning.lock().unwrap() = tuning;
    }

    /// Replace the factory and tuning (used for isolated verification & fault
    /// injection tests).
    pub fn configure_factory_and_tuning(
        &self,
        factory: Arc<dyn EventServerFactory>,
        tuning: ServerHostTuning,
    ) {
        *self.inner.factory.lock().unwrap() = factory;
        *self.inner.tuning.lock().unwrap() = tuning;
    }

    #[cfg(test)]
    pub(crate) fn configure_for_test(
        &self,
        factory: Arc<dyn EventServerFactory>,
        tuning: ServerHostTuning,
    ) {
        self.configure_factory_and_tuning(factory, tuning);
    }

    #[cfg(test)]
    pub(crate) fn set_isolation_context_for_test(&self, context: impl Into<String>) {
        self.inner.tuning.lock().unwrap().isolation_context = context.into();
    }

    /// Return a secret-free snapshot of active managed server instances.
    pub fn snapshot(&self) -> McpServerHostSnapshot {
        let instances = self.inner.instances.lock().unwrap();
        let mut active_instances: Vec<ManagedInstanceSnapshot> = instances
            .values()
            .map(|inst| {
                let conn_epoch = inst.active_epoch.load(Ordering::Acquire);
                let connected = matches!(*inst.conn_watch.borrow(), ConnSnapshot::Connected(_));
                ManagedInstanceSnapshot {
                    short_id: inst.key.short_id(),
                    connector_id: inst.spec.connector_id.clone(),
                    instance_generation: inst.instance_generation,
                    ref_count: inst.ref_count.load(Ordering::Acquire),
                    conn_epoch,
                    connected,
                }
            })
            .collect();
        active_instances.sort_by_key(|item| item.instance_generation);
        McpServerHostSnapshot {
            active_instances,
            total_connects: self.inner.total_connects.load(Ordering::Acquire),
            total_closes: self.inner.total_closes.load(Ordering::Acquire),
        }
    }

    /// Acquire a reference-counted lease on the managed instance matching
    /// `spec.key`. Concurrent initial acquisitions share a single instance and
    /// single-flight connection startup.
    pub(crate) fn acquire(&self, spec: ServerInstanceSpec) -> InstanceLease {
        self.acquire_inner(spec, false)
            .expect("unchecked acquire never fails")
    }

    /// Atomically acquire a reference-counted lease on `spec.key` ONLY when no
    /// retired tombstone for `spec.key` is still stopping (`instances` ->
    /// `stopping` lock order). Returns `Err(())` if a stopping tombstone is
    /// still active, preventing concurrent duplicate instances.
    pub(crate) fn try_acquire(&self, spec: ServerInstanceSpec) -> Result<InstanceLease, ()> {
        self.acquire_inner(spec, true)
    }

    fn acquire_inner(
        &self,
        spec: ServerInstanceSpec,
        reject_if_stopping: bool,
    ) -> Result<InstanceLease, ()> {
        let mut instances = self.inner.instances.lock().unwrap();
        if reject_if_stopping {
            let mut stopping = self.inner.stopping.lock().unwrap();
            if let Some(entries) = stopping.get_mut(&spec.key) {
                entries.retain(|inst| !inst.is_stopped());
                if !entries.is_empty() {
                    return Err(());
                }
                stopping.remove(&spec.key);
            }
        }

        if let Some(existing) = instances.get(&spec.key) {
            if !existing.retired.load(Ordering::Acquire) {
                existing.ref_count.fetch_add(1, Ordering::AcqRel);
                if let Some(idle_cancel) = existing.idle_release_cancel.lock().unwrap().take() {
                    idle_cancel.cancel();
                }
                return Ok(InstanceLease {
                    host: self.clone(),
                    instance: existing.clone(),
                    released: false,
                });
            }
        }

        let instance_generation = self
            .inner
            .next_instance_generation
            .fetch_add(1, Ordering::AcqRel);
        let (tx, rx) = watch::channel(ConnSnapshot::Starting);
        let (stopped_tx, stopped_rx) = watch::channel(false);
        let stop = CancellationToken::new();
        let instance = Arc::new(ManagedInstance {
            instance_generation,
            key: spec.key.clone(),
            spec,
            ref_count: AtomicUsize::new(1),
            retired: AtomicBool::new(false),
            active_epoch: AtomicU64::new(0),
            healthy_epoch: AtomicU64::new(0),
            stop: stop.clone(),
            conn_tx: tx,
            conn_watch: rx,
            stopped_tx,
            stopped_rx,
            epoch_state: StdMutex::new(ActiveEpochState::default()),
            idle_release_cancel: StdMutex::new(None),
        });

        let supervisor_inner = self.inner.clone();
        let supervisor_inst = instance.clone();
        tokio::spawn(run_instance_supervisor(supervisor_inner, supervisor_inst));

        instances.insert(instance.key.clone(), instance.clone());
        Ok(InstanceLease {
            host: self.clone(),
            instance,
            released: false,
        })
    }

    fn record_stopping(&self, inst: Arc<ManagedInstance>) {
        if inst.is_stopped() {
            return;
        }
        let mut stopping = self.inner.stopping.lock().unwrap();
        let entry = stopping.entry(inst.key.clone()).or_default();
        if !entry.iter().any(|existing| Arc::ptr_eq(existing, &inst)) {
            entry.push(inst);
        }
    }

    /// Return `true` when any retired instance for `key` is still stopping.
    pub(crate) fn has_stopping_instance(&self, key: &ServerInstanceKey) -> bool {
        let mut stopping = self.inner.stopping.lock().unwrap();
        let Some(entries) = stopping.get_mut(key) else {
            return false;
        };
        entries.retain(|inst| !inst.is_stopped());
        if entries.is_empty() {
            stopping.remove(key);
            false
        } else {
            true
        }
    }

    /// Wait up to `timeout` for all stopping tombstones on `key` to confirm
    /// supervisor exit. Returns `true` iff zero stopping instances remain.
    pub(crate) async fn wait_stopping_confirmed(
        &self,
        key: &ServerInstanceKey,
        timeout: Duration,
    ) -> bool {
        let pending: Vec<Arc<ManagedInstance>> = {
            let mut stopping = self.inner.stopping.lock().unwrap();
            let Some(entries) = stopping.get_mut(key) else {
                return true;
            };
            entries.retain(|inst| !inst.is_stopped());
            if entries.is_empty() {
                stopping.remove(key);
                return true;
            }
            entries.clone()
        };
        Self::join_all_confirmed(&pending, timeout).await
    }

    /// Reconcile a `StopUnconfirmed` StandardPush slot in `coordinator` by
    /// checking/awaiting its stopping tombstone(s) up to `timeout`. When all
    /// stopping instances for that slot have exited, clears `StopUnconfirmed`
    /// back to `Vacant` for the matching generation.
    pub(crate) async fn reconcile_exclusive_stop_unconfirmed(
        &self,
        coordinator: &ExclusiveCollectorCoordinator,
        host_key: &ExclusiveHostKey,
        timeout: Duration,
    ) -> bool {
        let Some((expected_gen, mode, maybe_key)) = coordinator.unconfirmed_stop_info(host_key)
        else {
            return !coordinator.is_stop_unconfirmed(host_key);
        };
        if mode != ExclusiveCollectorMode::StandardPush {
            return false;
        }
        let Some(instance_key) = maybe_key else {
            return false;
        };
        let has_active = {
            let instances = self.inner.instances.lock().unwrap();
            instances.contains_key(&instance_key)
        };
        if has_active {
            return false;
        }
        if self.wait_stopping_confirmed(&instance_key, timeout).await {
            let _ = coordinator.confirm_unconfirmed_stop(host_key, expected_gen);
            return !coordinator.is_stop_unconfirmed(host_key);
        }
        false
    }

    /// Wait concurrently for every instance in `pending` to confirm supervisor
    /// exit within a SINGLE shared `timeout` budget (never `N * timeout`).
    async fn join_all_confirmed(pending: &[Arc<ManagedInstance>], timeout: Duration) -> bool {
        if pending.is_empty() {
            return true;
        }
        let deadline = tokio::time::Instant::now() + timeout;
        let futures = pending.iter().map(|inst| async move {
            let mut rx = inst.stopped_rx.clone();
            if *rx.borrow() {
                return true;
            }
            let ok = tokio::time::timeout_at(deadline, rx.wait_for(|&stopped| stopped))
                .await
                .is_ok();
            ok
        });
        let results = futures_util::future::join_all(futures).await;
        results.into_iter().all(|ok| ok)
    }

    /// Evict and cleanly close a specific managed instance by key, bounded by
    /// `timeout`. Retains a stopping tombstone until supervisor exit is
    /// confirmed so concurrent callers share the exact same completion signal
    /// and never observe a false `true`.
    pub(crate) async fn evict_instance_confirmed(
        &self,
        key: &ServerInstanceKey,
        timeout: Duration,
    ) -> bool {
        let pending: Vec<Arc<ManagedInstance>> = {
            let mut instances = self.inner.instances.lock().unwrap();
            let mut stopping = self.inner.stopping.lock().unwrap();
            if let Some(inst) = instances.remove(key) {
                inst.retired.store(true, Ordering::Release);
                if let Some(idle) = inst.idle_release_cancel.lock().unwrap().take() {
                    idle.cancel();
                }
                inst.stop.cancel();
                if !inst.is_stopped() {
                    let entry = stopping.entry(key.clone()).or_default();
                    if !entry.iter().any(|cur| Arc::ptr_eq(cur, &inst)) {
                        entry.push(inst);
                    }
                }
            }
            let Some(entries) = stopping.get_mut(key) else {
                return true;
            };
            entries.retain(|inst| !inst.is_stopped());
            if entries.is_empty() {
                stopping.remove(key);
                return true;
            }
            entries.clone()
        };
        Self::join_all_confirmed(&pending, timeout).await
    }

    /// Evict and cleanly close all managed instances belonging to `connector_id`.
    /// Returns `true` ONLY when every matching active and stopping supervisor
    /// confirmed exit within `stop_confirm_timeout`.
    pub(crate) async fn evict_connector(&self, connector_id: &str) -> bool {
        let timeout = self.tuning().stop_confirm_timeout;
        self.evict_connector_confirmed(connector_id, timeout).await
    }

    /// Evict all managed instances belonging to `connector_id` and confirm
    /// every active and already-stopping supervisor exits within a single
    /// shared `timeout` deadline.
    pub(crate) async fn evict_connector_confirmed(
        &self,
        connector_id: &str,
        timeout: Duration,
    ) -> bool {
        self.evict_connector_confirmed_with_pending(connector_id, timeout)
            .await
            .0
    }

    /// Evict all currently registered instances belonging to `connector_id`
    /// once and wait for them (plus any already-stopping tombstones for
    /// `connector_id`) within a single shared `timeout` deadline.
    ///
    /// Returns `(all_confirmed, unconfirmed_instance_keys)` so callers can wait
    /// solely on the specific unconfirmed stopping tombstones via
    /// [`Self::wait_stopping_keys_confirmed`] without ever evicting newly
    /// started healthy instances on the same connector.
    pub(crate) async fn evict_connector_confirmed_with_pending(
        &self,
        connector_id: &str,
        timeout: Duration,
    ) -> (bool, Vec<ServerInstanceKey>) {
        let pending: Vec<Arc<ManagedInstance>> = {
            let mut instances = self.inner.instances.lock().unwrap();
            let mut stopping = self.inner.stopping.lock().unwrap();
            let keys: Vec<ServerInstanceKey> = instances
                .iter()
                .filter(|(key, _)| key.connector_id == connector_id)
                .map(|(key, _)| key.clone())
                .collect();
            for key in keys {
                if let Some(inst) = instances.remove(&key) {
                    inst.retired.store(true, Ordering::Release);
                    if let Some(idle) = inst.idle_release_cancel.lock().unwrap().take() {
                        idle.cancel();
                    }
                    inst.stop.cancel();
                    if !inst.is_stopped() {
                        let entry = stopping.entry(key).or_default();
                        if !entry.iter().any(|cur| Arc::ptr_eq(cur, &inst)) {
                            entry.push(inst);
                        }
                    }
                }
            }
            let mut all_pending = Vec::new();
            let mut empty_keys = Vec::new();
            for (key, entries) in stopping.iter_mut() {
                entries.retain(|inst| !inst.is_stopped());
                if entries.is_empty() {
                    empty_keys.push(key.clone());
                } else if key.connector_id == connector_id {
                    all_pending.extend(entries.iter().cloned());
                }
            }
            for key in empty_keys {
                stopping.remove(&key);
            }
            all_pending
        };
        let confirmed = Self::join_all_confirmed(&pending, timeout).await;
        if confirmed {
            return (true, Vec::new());
        }
        let mut unconfirmed_keys = Vec::new();
        for inst in &pending {
            if !inst.is_stopped() && !unconfirmed_keys.contains(&inst.key) {
                unconfirmed_keys.push(inst.key.clone());
            }
        }
        (unconfirmed_keys.is_empty(), unconfirmed_keys)
    }

    /// Wait for already-stopping tombstones matching `keys` to finish exiting
    /// within a single shared `timeout` deadline. Never touches active entries
    /// in `self.inner.instances`.
    pub(crate) async fn wait_stopping_keys_confirmed(
        &self,
        keys: &[ServerInstanceKey],
        timeout: Duration,
    ) -> bool {
        if keys.is_empty() {
            return true;
        }
        let pending: Vec<Arc<ManagedInstance>> = {
            let mut stopping = self.inner.stopping.lock().unwrap();
            let mut all_pending = Vec::new();
            for key in keys {
                if let Some(entries) = stopping.get_mut(key) {
                    entries.retain(|inst| !inst.is_stopped());
                    if entries.is_empty() {
                        stopping.remove(key);
                    } else {
                        all_pending.extend(entries.iter().cloned());
                    }
                }
            }
            all_pending
        };
        Self::join_all_confirmed(&pending, timeout).await
    }

    /// Stop and cleanly close every managed instance owned by this host.
    pub(crate) async fn shutdown(&self) {
        self.inner.recovery_notices.drain().await;
        let all: Vec<Arc<ManagedInstance>> = {
            let mut instances = self.inner.instances.lock().unwrap();
            let mut stopping = self.inner.stopping.lock().unwrap();
            for (key, inst) in instances.drain() {
                inst.retired.store(true, Ordering::Release);
                if let Some(idle) = inst.idle_release_cancel.lock().unwrap().take() {
                    idle.cancel();
                }
                inst.stop.cancel();
                if !inst.is_stopped() {
                    let entry = stopping.entry(key).or_default();
                    if !entry.iter().any(|cur| Arc::ptr_eq(cur, &inst)) {
                        entry.push(inst);
                    }
                }
            }
            stopping
                .values()
                .flat_map(|entries| entries.iter().cloned())
                .collect()
        };
        for inst in all {
            inst.join_supervisor().await;
        }
    }
}

#[derive(Default)]
struct ActiveEpochState {
    epoch: u64,
    epoch_cancel: Option<CancellationToken>,
    loss_reason: Option<(String, Option<McpSubscriptionFailureKind>)>,
    min_reconnect_delay: Option<Duration>,
}

#[derive(Clone)]
struct ConnectedInstance {
    conn: Arc<dyn MultiplexedEventConnection>,
    conn_epoch: u64,
    epoch_cancel: CancellationToken,
    discovery: Arc<EventServerDiscovery>,
    descriptors: Arc<Vec<EventDescriptor>>,
}

#[derive(Clone)]
enum ConnSnapshot {
    Starting,
    Connected(ConnectedInstance),
    Disconnected {
        epoch: u64,
        summary: String,
        kind: Option<McpSubscriptionFailureKind>,
    },
    Failed {
        attempt: u64,
        summary: String,
        kind: Option<McpSubscriptionFailureKind>,
    },
    Stopped,
}

struct ManagedInstance {
    instance_generation: u64,
    key: ServerInstanceKey,
    spec: ServerInstanceSpec,
    ref_count: AtomicUsize,
    retired: AtomicBool,
    active_epoch: AtomicU64,
    /// Last connection epoch that reached active stream delivery (used so
    /// supervisor backoff only resets after real stream progress, never on
    /// mere connect+discover followed by immediate host-scope rejection).
    healthy_epoch: AtomicU64,
    stop: CancellationToken,
    conn_tx: watch::Sender<ConnSnapshot>,
    conn_watch: watch::Receiver<ConnSnapshot>,
    stopped_tx: watch::Sender<bool>,
    stopped_rx: watch::Receiver<bool>,
    epoch_state: StdMutex<ActiveEpochState>,
    idle_release_cancel: StdMutex<Option<CancellationToken>>,
}

impl ManagedInstance {
    fn is_stopped(&self) -> bool {
        *self.stopped_rx.borrow()
    }

    async fn join_supervisor(&self) {
        let mut rx = self.stopped_rx.clone();
        if *rx.borrow() {
            return;
        }
        let _ = rx.wait_for(|&stopped| stopped).await;
    }

    async fn join_supervisor_confirmed(&self, timeout: Duration) -> bool {
        let mut rx = self.stopped_rx.clone();
        if *rx.borrow() {
            return true;
        }
        let ok = tokio::time::timeout(timeout, rx.wait_for(|&stopped| stopped))
            .await
            .is_ok();
        ok
    }

    /// Report that the shared connection at `conn_epoch` failed or exited.
    /// Idempotent across concurrent reporters for the same epoch.
    fn report_connection_lost(
        &self,
        conn_epoch: u64,
        summary: &str,
        kind: Option<McpSubscriptionFailureKind>,
    ) {
        self.report_connection_lost_with_delay(conn_epoch, summary, kind, None);
    }

    fn report_connection_lost_with_delay(
        &self,
        conn_epoch: u64,
        summary: &str,
        kind: Option<McpSubscriptionFailureKind>,
        min_reconnect_delay: Option<Duration>,
    ) {
        let to_cancel = {
            let mut state = self.epoch_state.lock().unwrap();
            if state.epoch == conn_epoch {
                if state.loss_reason.is_none() {
                    state.loss_reason = Some((summary.to_owned(), kind));
                }
                if let Some(delay) = min_reconnect_delay {
                    state.min_reconnect_delay = Some(
                        state
                            .min_reconnect_delay
                            .map_or(delay, |prev| prev.max(delay)),
                    );
                }
                state.epoch_cancel.take()
            } else {
                None
            }
        };
        if let Some(token) = to_cancel {
            token.cancel();
        }
    }

    fn mark_epoch_healthy(&self, conn_epoch: u64) {
        if conn_epoch > 0 && self.active_epoch.load(Ordering::Acquire) == conn_epoch {
            self.healthy_epoch.store(conn_epoch, Ordering::Release);
        }
    }
}

/// Lock-free liveness handle checked inside [`StreamFence`] before committing
/// any event or checkpoint to `inbox.db`.
#[derive(Clone)]
pub(crate) struct InstanceLiveness {
    instance: Arc<ManagedInstance>,
}

impl InstanceLiveness {
    fn from_instance(instance: Arc<ManagedInstance>) -> Self {
        Self { instance }
    }

    pub(crate) fn is_live(&self, expected_epoch: u64) -> bool {
        !self.instance.retired.load(Ordering::Acquire)
            && !self.instance.stop.is_cancelled()
            && self.instance.active_epoch.load(Ordering::Acquire) == expected_epoch
    }
}

/// Fencing guard passed into [`commit_mcp_items`] for every hosted stream
/// commit. Verifies cancellation, instance generation/epoch liveness,
/// persisted config, credential revision (under `CredentialStoreLock`),
/// effective grants, resolved version, and execution environment atomically
/// before writing to `inbox.db`.
#[derive(Clone)]
pub(crate) struct StreamFence {
    pub(crate) cancel: CancellationToken,
    pub(crate) config: Value,
    pub(crate) owner_agent_id: String,
    pub(crate) connector_id: String,
    pub(crate) instance_key: ServerInstanceKey,
    pub(crate) conn_epoch: u64,
    pub(crate) liveness: InstanceLiveness,
    pub(crate) exclusive_source: Option<ExclusivePushSourceKind>,
    pub(crate) exclusive_fence: Option<ExclusiveLeaseFence>,
    pub(crate) isolation_context: String,
}

impl StreamFence {
    pub(crate) fn lock_identity(
        &self,
        host: &RuntimeHost,
        installation: &ConnectorInstanceConfigFile,
    ) -> Result<
        (
            Option<CredentialStoreLock>,
            Option<ExclusiveLeaseCommitGuard<'_>>,
        ),
        InboxError,
    > {
        if self.cancel.is_cancelled() {
            return Err(InboxError::Invalid("stream worker cancelled"));
        }
        if !self.liveness.is_live(self.conn_epoch) {
            return Err(InboxError::Invalid("stream identity changed"));
        }
        if let Some(source) = self.exclusive_source {
            let policy = effective_exclusive_push_admission(host);
            if !source.is_admitted(policy) {
                return Err(InboxError::Invalid("stream identity changed"));
            }
        }
        let cfg = load_effective_mcp_config(host)
            .map_err(|_| InboxError::Invalid(super::AUTHORIZATION_UNAVAILABLE))?;
        let cred_guard = keys::verify_instance_key_locked(
            &host.config().home_dir,
            &cfg,
            &self.owner_agent_id,
            &self.connector_id,
            installation,
            &self.instance_key,
            &self.isolation_context,
        )
        .map_err(|mismatch| match mismatch {
            keys::InstanceBoundaryMismatch::Changed => {
                InboxError::Invalid("stream identity changed")
            }
            keys::InstanceBoundaryMismatch::LockUnavailable => {
                InboxError::Invalid(super::AUTHORIZATION_UNAVAILABLE)
            }
        })?;
        // Lock order: persisted config -> credential store lock -> per-host-key
        // exclusive commit fence -> SQLite transaction. Keeping this guard held
        // across `ingest_stream_batch_if_current` linearizes commits against
        // `fence_active_lease`, lease release, and `mark_stop_unconfirmed`.
        let exclusive_guard = match (&self.exclusive_source, &self.exclusive_fence) {
            (_, Some(exclusive_fence)) => Some(
                exclusive_fence
                    .lock_live()
                    .ok_or(InboxError::Invalid("stream identity changed"))?,
            ),
            // Defensive fail-closed: an admitted exclusive Push fence MUST
            // carry its `ExclusiveLeaseFence`.
            (Some(_), None) => return Err(InboxError::Invalid("stream identity changed")),
            (None, None) => None,
        };
        Ok((cred_guard, exclusive_guard))
    }
}

/// Reference-counted lease keeping one [`ManagedInstance`] alive while at least
/// one binding is attached.
pub(crate) struct InstanceLease {
    host: McpServerHost,
    instance: Arc<ManagedInstance>,
    released: bool,
}

impl InstanceLease {
    fn key(&self) -> &ServerInstanceKey {
        &self.instance.key
    }

    fn liveness(&self) -> InstanceLiveness {
        InstanceLiveness::from_instance(self.instance.clone())
    }

    fn watch(&self) -> watch::Receiver<ConnSnapshot> {
        self.instance.conn_watch.clone()
    }

    fn report_connection_lost(
        &self,
        conn_epoch: u64,
        summary: &str,
        kind: Option<McpSubscriptionFailureKind>,
    ) {
        self.instance
            .report_connection_lost(conn_epoch, summary, kind);
    }

    fn report_connection_lost_with_delay(
        &self,
        conn_epoch: u64,
        summary: &str,
        kind: Option<McpSubscriptionFailureKind>,
        min_reconnect_delay: Option<Duration>,
    ) {
        self.instance.report_connection_lost_with_delay(
            conn_epoch,
            summary,
            kind,
            min_reconnect_delay,
        );
    }

    fn mark_epoch_healthy(&self, conn_epoch: u64) {
        self.instance.mark_epoch_healthy(conn_epoch);
    }

    /// Release this lease and, if this was the last reference (and no idle
    /// delay is configured), wait for the instance connection to close cleanly.
    pub(crate) async fn release(mut self) {
        self.released = true;
        let to_close = self.decrement_ref();
        if let Some(inst) = to_close {
            inst.join_supervisor().await;
        }
    }

    /// Release this lease and confirm supervisor exit within `timeout` when
    /// releasing the last reference OR when this instance has already been
    /// retired/evicted (so concurrent holders share the exact same stop
    /// confirmation signal). Returns `false` if stop confirmation timed out.
    pub(crate) async fn release_confirmed(mut self, timeout: Duration) -> bool {
        self.released = true;
        let to_close = self.decrement_ref();
        match to_close {
            Some(inst) => inst.join_supervisor_confirmed(timeout).await,
            None => {
                if self.instance.retired.load(Ordering::Acquire) {
                    self.instance.join_supervisor_confirmed(timeout).await
                } else {
                    true
                }
            }
        }
    }

    fn decrement_ref(&self) -> Option<Arc<ManagedInstance>> {
        let idle_delay = self.host.tuning().idle_release_delay;
        let mut instances = self.host.inner.instances.lock().unwrap();
        let prev = self.instance.ref_count.fetch_sub(1, Ordering::AcqRel);
        if prev != 1 {
            return None;
        }
        let still_registered = instances
            .get(&self.instance.key)
            .is_some_and(|current| Arc::ptr_eq(current, &self.instance));
        if !still_registered {
            self.instance.retired.store(true, Ordering::Release);
            self.instance.stop.cancel();
            drop(instances);
            self.host.record_stopping(self.instance.clone());
            return Some(self.instance.clone());
        }
        if idle_delay.is_zero() {
            instances.remove(&self.instance.key);
            self.instance.retired.store(true, Ordering::Release);
            self.instance.stop.cancel();
            drop(instances);
            self.host.record_stopping(self.instance.clone());
            return Some(self.instance.clone());
        }
        // Schedule a cancellable idle release if still at ref_count == 0.
        let idle_cancel = CancellationToken::new();
        *self.instance.idle_release_cancel.lock().unwrap() = Some(idle_cancel.clone());
        let host = self.host.clone();
        let inst = self.instance.clone();
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::spawn(async move {
                tokio::select! {
                    _ = idle_cancel.cancelled() => return,
                    _ = tokio::time::sleep(idle_delay) => {}
                }
                let removed = {
                    let mut instances = host.inner.instances.lock().unwrap();
                    if inst.ref_count.load(Ordering::Acquire) == 0
                        && instances
                            .get(&inst.key)
                            .is_some_and(|cur| Arc::ptr_eq(cur, &inst))
                    {
                        instances.remove(&inst.key);
                        inst.retired.store(true, Ordering::Release);
                        inst.stop.cancel();
                        true
                    } else {
                        false
                    }
                };
                if removed {
                    host.record_stopping(inst.clone());
                    inst.join_supervisor().await;
                }
            });
        }
        None
    }
}

impl Drop for InstanceLease {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        if let Some(inst) = self.decrement_ref() {
            if tokio::runtime::Handle::try_current().is_ok() {
                tokio::spawn(async move {
                    inst.join_supervisor().await;
                });
            }
        }
    }
}

struct SupervisorExitGuard {
    inner: Arc<ServerHostInner>,
    instance: Arc<ManagedInstance>,
}

impl Drop for SupervisorExitGuard {
    fn drop(&mut self) {
        self.instance.active_epoch.store(0, Ordering::Release);
        let _ = self.instance.conn_tx.send(ConnSnapshot::Stopped);
        let _ = self.instance.stopped_tx.send_replace(true);
        let all_stopped_for_key = {
            let mut stopping = self.inner.stopping.lock().unwrap();
            if let Some(entries) = stopping.get_mut(&self.instance.key) {
                entries.retain(|inst| !Arc::ptr_eq(inst, &self.instance) && !inst.is_stopped());
                if entries.is_empty() {
                    stopping.remove(&self.instance.key);
                    true
                } else {
                    false
                }
            } else {
                true
            }
        };
        if all_stopped_for_key {
            let has_active = {
                let instances = self.inner.instances.lock().unwrap();
                instances.contains_key(&self.instance.key)
            };
            if !has_active {
                if let Some(ref coordinator) = self.inner.exclusive_coordinator {
                    coordinator.confirm_unconfirmed_stop_for_instance(&self.instance.key);
                }
            }
        }
    }
}

async fn run_instance_supervisor(inner: Arc<ServerHostInner>, instance: Arc<ManagedInstance>) {
    let _exit_guard = SupervisorExitGuard {
        inner: inner.clone(),
        instance: instance.clone(),
    };
    let mut backoff = inner.tuning.lock().unwrap().initial_restart_backoff;
    let mut epoch = 0u64;
    let mut failed_attempt = 0u64;

    loop {
        if instance.stop.is_cancelled() {
            break;
        }

        let factory = inner.factory.lock().unwrap().clone();
        let connect_result = tokio::select! {
            biased;
            _ = instance.stop.cancelled() => break,
            res = factory.connect(&instance.spec) => res,
        };

        let conn = match connect_result {
            Ok(conn) => {
                inner.total_connects.fetch_add(1, Ordering::AcqRel);
                conn
            }
            Err(err) => {
                failed_attempt += 1;
                let (summary, kind) = transport_error_summary(&err);
                let _ = instance.conn_tx.send(ConnSnapshot::Failed {
                    attempt: failed_attempt,
                    summary,
                    kind,
                });
                let max_backoff = inner.tuning.lock().unwrap().max_restart_backoff;
                tokio::select! {
                    biased;
                    _ = instance.stop.cancelled() => break,
                    _ = tokio::time::sleep(backoff) => {}
                }
                backoff = (backoff * 2).min(max_backoff);
                continue;
            }
        };

        let discover_and_list = tokio::select! {
            biased;
            _ = instance.stop.cancelled() => {
                let _ = conn.close().await;
                inner.total_closes.fetch_add(1, Ordering::AcqRel);
                break;
            }
            res = discover_and_list_all(conn.as_ref()) => res,
        };

        let (discovery, descriptors) = match discover_and_list {
            Ok(pair) => pair,
            Err(err) => {
                let _ = conn.close().await;
                inner.total_closes.fetch_add(1, Ordering::AcqRel);
                failed_attempt += 1;
                let (summary, kind) = transport_error_summary(&err);
                let _ = instance.conn_tx.send(ConnSnapshot::Failed {
                    attempt: failed_attempt,
                    summary,
                    kind,
                });
                let max_backoff = inner.tuning.lock().unwrap().max_restart_backoff;
                tokio::select! {
                    biased;
                    _ = instance.stop.cancelled() => break,
                    _ = tokio::time::sleep(backoff) => {}
                }
                backoff = (backoff * 2).min(max_backoff);
                continue;
            }
        };

        epoch += 1;
        let epoch_cancel = instance.stop.child_token();
        {
            let mut state = instance.epoch_state.lock().unwrap();
            state.epoch = epoch;
            state.epoch_cancel = Some(epoch_cancel.clone());
            state.loss_reason = None;
            state.min_reconnect_delay = None;
        }
        instance.active_epoch.store(epoch, Ordering::Release);

        let conn_arc: Arc<dyn MultiplexedEventConnection> = Arc::from(conn);
        let snapshot = ConnectedInstance {
            conn: conn_arc.clone(),
            conn_epoch: epoch,
            epoch_cancel: epoch_cancel.clone(),
            discovery: Arc::new(discovery),
            descriptors: Arc::new(descriptors),
        };
        let _ = instance.conn_tx.send(ConnSnapshot::Connected(snapshot));

        // Wait until either the instance shuts down or a stream reports
        // shared connection loss for this epoch.
        tokio::select! {
            biased;
            _ = instance.stop.cancelled() => {}
            _ = epoch_cancel.cancelled() => {}
        }

        // Invalidate this epoch before closing so no late commits slip through.
        instance.active_epoch.store(0, Ordering::Release);
        let (loss_reason, min_reconnect_delay) = {
            let mut state = instance.epoch_state.lock().unwrap();
            state.epoch_cancel.take();
            (state.loss_reason.take(), state.min_reconnect_delay.take())
        };

        let _ = conn_arc.close().await;
        inner.total_closes.fetch_add(1, Ordering::AcqRel);

        if instance.stop.is_cancelled() {
            break;
        }

        let (summary, kind) =
            loss_reason.unwrap_or_else(|| ("MCP event server connection lost".to_owned(), None));
        let _ = instance.conn_tx.send(ConnSnapshot::Disconnected {
            epoch,
            summary,
            kind,
        });

        let (initial_backoff, max_backoff) = {
            let t = inner.tuning.lock().unwrap();
            (t.initial_restart_backoff, t.max_restart_backoff)
        };
        if instance.healthy_epoch.load(Ordering::Acquire) == epoch {
            backoff = initial_backoff;
        }
        let sleep_delay = min_reconnect_delay.map_or(backoff, |d| d.max(backoff));
        tokio::select! {
            biased;
            _ = instance.stop.cancelled() => break,
            _ = tokio::time::sleep(sleep_delay) => {}
        }
        backoff = (backoff * 2).min(max_backoff);
    }

    instance.active_epoch.store(0, Ordering::Release);
    let _ = instance.conn_tx.send(ConnSnapshot::Stopped);
}

async fn discover_and_list_all(
    conn: &dyn MultiplexedEventConnection,
) -> Result<(EventServerDiscovery, Vec<EventDescriptor>), EventTransportError> {
    let discovery = conn.discover().await?;
    if !discovery.events_capable {
        return Ok((discovery, Vec::new()));
    }
    let mut descriptors = Vec::new();
    let mut cursor = None;
    for _ in 0..MAX_EVENT_CATALOG_PAGES {
        let page = conn.list_events_page(ListEventsParams { cursor }).await?;
        descriptors.extend(page.events);
        match page.next_cursor {
            Some(next) if !next.is_empty() => cursor = Some(next),
            _ => break,
        }
    }
    Ok((discovery, descriptors))
}

fn transport_error_summary(
    err: &EventTransportError,
) -> (String, Option<McpSubscriptionFailureKind>) {
    match err {
        EventTransportError::ConnectionLost { summary, kind } => (summary.clone(), *kind),
        EventTransportError::StreamRejected { summary, kind, .. } => (summary.clone(), *kind),
        EventTransportError::CursorExpired { summary, .. } => (
            summary.clone(),
            Some(McpSubscriptionFailureKind::InvalidConfiguration),
        ),
    }
}

enum StreamExitReason {
    Overflow,
    Eof,
    StreamFailed {
        summary: String,
        kind: Option<McpSubscriptionFailureKind>,
        retryable: bool,
        cursor_expired: bool,
        termination: Option<StructuredStreamTermination>,
    },
    ConnectionLost {
        summary: String,
        kind: Option<McpSubscriptionFailureKind>,
    },
}

struct StreamPumpState {
    overflowed: AtomicBool,
    exit: StdMutex<Option<StreamExitReason>>,
    notify: Notify,
}

impl StreamPumpState {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            overflowed: AtomicBool::new(false),
            exit: StdMutex::new(None),
            notify: Notify::new(),
        })
    }

    fn set_exit(&self, reason: StreamExitReason) {
        if matches!(reason, StreamExitReason::Overflow) {
            self.overflowed.store(true, Ordering::Release);
        }
        let mut guard = self.exit.lock().unwrap();
        if guard.is_none() {
            *guard = Some(reason);
        }
        drop(guard);
        self.notify.notify_waiters();
    }

    fn take_exit(&self) -> Option<StreamExitReason> {
        self.exit.lock().unwrap().take()
    }
}

fn spawn_bounded_stream_pump(
    mut reader: Box<dyn EventStreamReader>,
    capacity: usize,
    stream_cancel: CancellationToken,
) -> (
    mpsc::Receiver<EventStreamMessage>,
    Arc<StreamPumpState>,
    JoinHandle<()>,
) {
    let (tx, rx) = mpsc::channel(capacity.max(1));
    let state = StreamPumpState::new();
    let pump_state = state.clone();
    let handle = tokio::spawn(async move {
        loop {
            let next = tokio::select! {
                biased;
                _ = stream_cancel.cancelled() => {
                    let _ = reader.cancel().await;
                    return;
                }
                item = reader.next() => item,
            };
            match next {
                Ok(Some(EventStreamMessage::Ended { reason })) => {
                    let exit = match reason {
                        EventStreamEndReason::Overflow => StreamExitReason::Overflow,
                        EventStreamEndReason::Disconnected => StreamExitReason::ConnectionLost {
                            summary: "MCP event stream disconnected".to_owned(),
                            kind: None,
                        },
                        EventStreamEndReason::Rejected {
                            code,
                            message,
                            data,
                        } => {
                            match uxc_adapter::map_stream_rejected(
                                code,
                                Some(message.as_str()),
                                data.as_ref(),
                            ) {
                                StreamReadError::StreamFailed {
                                    summary,
                                    kind,
                                    retryable,
                                    cursor_expired,
                                    termination,
                                } => StreamExitReason::StreamFailed {
                                    summary,
                                    kind,
                                    retryable,
                                    cursor_expired,
                                    termination,
                                },
                                StreamReadError::StreamOverflow => StreamExitReason::Overflow,
                                StreamReadError::ConnectionLost { summary, kind } => {
                                    StreamExitReason::ConnectionLost { summary, kind }
                                }
                            }
                        }
                        _ => StreamExitReason::Eof,
                    };
                    pump_state.set_exit(exit);
                    let _ = reader.cancel().await;
                    return;
                }
                Ok(Some(msg)) => {
                    let is_terminated = matches!(msg, EventStreamMessage::Terminated);
                    let is_heartbeat = matches!(msg, EventStreamMessage::Heartbeat { .. });
                    match tx.try_send(msg) {
                        Ok(()) => {
                            if is_terminated {
                                let _ = reader.cancel().await;
                                return;
                            }
                        }
                        Err(mpsc::error::TrySendError::Full(_)) if is_terminated => {
                            pump_state.set_exit(StreamExitReason::Eof);
                            let _ = reader.cancel().await;
                            return;
                        }
                        Err(mpsc::error::TrySendError::Full(_)) if is_heartbeat => {
                            // Heartbeats are liveness hints; drop when the bounded
                            // queue is full rather than overflowing the stream.
                            continue;
                        }
                        Err(mpsc::error::TrySendError::Full(_)) => {
                            pump_state.set_exit(StreamExitReason::Overflow);
                            let _ = reader.cancel().await;
                            return;
                        }
                        Err(mpsc::error::TrySendError::Closed(_)) => {
                            let _ = reader.cancel().await;
                            return;
                        }
                    }
                }
                Ok(None) => {
                    pump_state.set_exit(StreamExitReason::Eof);
                    let _ = reader.cancel().await;
                    return;
                }
                Err(StreamReadError::StreamOverflow) => {
                    pump_state.set_exit(StreamExitReason::Overflow);
                    let _ = reader.cancel().await;
                    return;
                }
                Err(StreamReadError::StreamFailed {
                    summary,
                    kind,
                    retryable,
                    cursor_expired,
                    termination,
                }) => {
                    pump_state.set_exit(StreamExitReason::StreamFailed {
                        summary,
                        kind,
                        retryable,
                        cursor_expired,
                        termination,
                    });
                    let _ = reader.cancel().await;
                    return;
                }
                Err(StreamReadError::ConnectionLost { summary, kind }) => {
                    pump_state.set_exit(StreamExitReason::ConnectionLost { summary, kind });
                    let _ = reader.cancel().await;
                    return;
                }
            }
        }
    });
    (rx, state, handle)
}

/// Entrypoint for `push` and legacy `stream` MCP subscriptions (both
/// non-exclusive and explicitly admitted exclusive Push sources), sharing an
/// MCP server process & event connection via [`McpServerHost`] strictly within
/// the same security boundary.
pub(super) async fn run_hosted_stream_worker(
    host: RuntimeHost,
    owner_agent_id: String,
    binding_id: String,
    generation: u64,
    sub_cfg: PersistedMcpSubscriptionConfig,
    cancel: CancellationToken,
) {
    run_hosted_stream_worker_with_baseline(
        host,
        owner_agent_id,
        binding_id,
        generation,
        sub_cfg,
        cancel,
        false,
    )
    .await;
}

/// Same as [`run_hosted_stream_worker`], with an explicit one-shot
/// `reestablish_baseline` flag that may ONLY be set after a sanitized gap has
/// been durably persisted in `inbox.db`.
pub(super) async fn run_hosted_stream_worker_with_baseline(
    host: RuntimeHost,
    owner_agent_id: String,
    binding_id: String,
    generation: u64,
    sub_cfg: PersistedMcpSubscriptionConfig,
    cancel: CancellationToken,
    mut reestablish_baseline: bool,
) {
    let server_host = host.inner.mcp_host.server_host.clone();
    let tuning = server_host.tuning();
    let mut outer_backoff = tuning.initial_restart_backoff;
    // A single /active or heartbeat is not evidence that epoch churn has stopped.
    let mut expiry_backoff = tuning.initial_restart_backoff;
    let recovery = recovery_notice::Key::new(&owner_agent_id, &binding_id, generation);
    let outages = &server_host.inner.recovery_notices;
    let mut was_ever_active = false;
    let mut saw_replay_cursor = false;
    let mut pending_non_replayable_gap = false;

    'host_loop: loop {
        if cancel.is_cancelled() {
            break;
        }
        if let Some(expires_at) = sub_cfg.expires_at {
            if Utc::now() >= expires_at {
                retire_subscription(
                    &host,
                    &owner_agent_id,
                    &binding_id,
                    generation,
                    Some(BindingStopReason::Expired),
                    None,
                )
                .await;
                break;
            }
        }

        let current =
            match load_current_binding(&host, &owner_agent_id, &binding_id, generation).await {
                Some(binding) => binding,
                None => break,
            };
        if current.spec.status == BindingStatus::Active {
            was_ever_active = true;
        }
        if current.remote_checkpoint.is_some() {
            saw_replay_cursor = true;
        }

        let installation = match check_worker_authorization(
            &host,
            &owner_agent_id,
            &binding_id,
            generation,
            &sub_cfg,
        )
        .await
        {
            Ok(installation) => installation,
            Err(CommitError::StopWorker) => break,
            Err(CommitError::Retryable | CommitError::IdentityChanged) => {
                if sleep_or_cancel(outer_backoff, sub_cfg.expires_at, &cancel).await {
                    break;
                }
                outer_backoff = (outer_backoff * 2).min(tuning.max_restart_backoff);
                continue;
            }
        };
        let transport_kind = installation.transport.kind_str().to_string();

        let connector_cfg = match load_effective_mcp_config(&host) {
            Ok(cfg) => cfg,
            Err(_) => {
                record_health_degraded(
                    &host,
                    &owner_agent_id,
                    &binding_id,
                    generation,
                    super::AUTHORIZATION_UNAVAILABLE,
                    None,
                )
                .await;
                if sleep_or_cancel(outer_backoff, sub_cfg.expires_at, &cancel).await {
                    break;
                }
                outer_backoff = (outer_backoff * 2).min(tuning.max_restart_backoff);
                continue;
            }
        };

        let tuning = server_host.tuning();
        let trusted_provider = super::source_host::derive_trusted_provider_id(&installation);
        let exclusive_push_source: Option<ExclusivePushSourceKind> =
            match exclusive_identity::classify_exclusive_push_source(
                trusted_provider.as_deref(),
                &sub_cfg.event_name,
            ) {
                Ok(source) => source,
                Err(err) => {
                    record_health_degraded(
                        &host,
                        &owner_agent_id,
                        &binding_id,
                        generation,
                        &err.to_string(),
                        Some(err.failure_kind()),
                    )
                    .await;
                    break 'host_loop;
                }
            };

        // Fail closed if a known exclusive source reached `server_host` without
        // explicit standard-push persistence and opt-in admission, OR if any
        // binding carries exclusive subscription metadata for an unknown/
        // non-exclusive source.
        let effective_admission = effective_exclusive_push_admission(&host);
        let is_admitted_exclusive_push = match (
            exclusive_push_source,
            sub_cfg.exclusive_collection_path(),
        ) {
            (Some(source), Some(ExclusiveCollectionPath::StandardPush)) => {
                if !source.is_admitted(effective_admission) {
                    record_health_degraded(
                        &host,
                        &owner_agent_id,
                        &binding_id,
                        generation,
                        "standard push admission is disabled for this exclusive source",
                        Some(McpSubscriptionFailureKind::InvalidConfiguration),
                    )
                    .await;
                    break 'host_loop;
                }
                Some(source)
            }
            (Some(_), _) => {
                record_health_degraded(
                    &host,
                    &owner_agent_id,
                    &binding_id,
                    generation,
                    super::LEGACY_EXCLUSIVE_MIGRATION_REQUIRED,
                    Some(McpSubscriptionFailureKind::InvalidConfiguration),
                )
                .await;
                break 'host_loop;
            }
            (None, Some(_)) => {
                record_health_degraded(
                        &host,
                        &owner_agent_id,
                        &binding_id,
                        generation,
                        "exclusive subscription metadata is not permitted on unknown or non-exclusive push source",
                        Some(McpSubscriptionFailureKind::InvalidConfiguration),
                    )
                    .await;
                break 'host_loop;
            }
            (None, None) => None,
        };

        // For admitted exclusive Push sources, perform side-effect-free host
        // identity verification (getMe / bot/v3/info) BEFORE acquiring any
        // exclusive lease or opening any MCP stream.
        let verified_exclusive: Option<VerifiedExclusivePushIdentity> = if let Some(source) =
            is_admitted_exclusive_push
        {
            let verified = match exclusive_identity::verify_exclusive_push_identity(
                &host.config().home_dir,
                &sub_cfg.connector_id,
                &installation,
                host.inner.mcp_host.credential_lock.clone(),
                source,
                effective_admission,
            )
            .await
            {
                Ok(v) => v,
                Err(err) => {
                    let retryable = matches!(
                        err,
                        exclusive_identity::ExclusiveIdentityError::UpstreamUnavailable(_)
                    );
                    record_health_degraded(
                        &host,
                        &owner_agent_id,
                        &binding_id,
                        generation,
                        &err.to_string(),
                        Some(err.failure_kind()),
                    )
                    .await;
                    if !retryable {
                        break 'host_loop;
                    }
                    if sleep_or_cancel(outer_backoff, sub_cfg.expires_at, &cancel).await {
                        break 'host_loop;
                    }
                    outer_backoff = (outer_backoff * 2).min(tuning.max_restart_backoff);
                    continue 'host_loop;
                }
            };
            if let Some(expected_host_key) = sub_cfg
                .exclusive
                .as_ref()
                .map(|meta| meta.exclusive_host_key.as_str())
            {
                if verified.exclusive_host_key.as_str() != expected_host_key {
                    record_health_degraded(
                            &host,
                            &owner_agent_id,
                            &binding_id,
                            generation,
                            "verified upstream exclusive identity does not match persisted subscription host key",
                            Some(McpSubscriptionFailureKind::InvalidConfiguration),
                        )
                        .await;
                    break 'host_loop;
                }
            }
            Some(verified)
        } else {
            None
        };

        let spec = match keys::derive_server_instance_spec(
            &host.config().home_dir,
            &connector_cfg,
            &owner_agent_id,
            &sub_cfg.connector_id,
            &installation,
            host.inner.mcp_host.credential_lock.clone(),
            &tuning.isolation_context,
        )
        .await
        {
            Ok(spec) => spec,
            Err(err) => {
                record_health_degraded(
                    &host,
                    &owner_agent_id,
                    &binding_id,
                    generation,
                    &err.to_string(),
                    diagnosis::host_failure(&err, &transport_kind),
                )
                .await;
                if sleep_or_cancel(outer_backoff, sub_cfg.expires_at, &cancel).await {
                    break;
                }
                outer_backoff = (outer_backoff * 2).min(tuning.max_restart_backoff);
                continue;
            }
        };

        // Ensure credentials did not rotate between upstream identity
        // verification and instance spec derivation.
        if let Some(ref verified) = verified_exclusive {
            if verified.credential_revision != spec.credential_revision {
                if sleep_or_cancel(outer_backoff, sub_cfg.expires_at, &cancel).await {
                    break 'host_loop;
                }
                continue 'host_loop;
            }
        }

        // Before acquiring a new exclusive Push lease or McpServerHost instance,
        // wait for any stopping tombstone on `spec.key` and reconcile any
        // recoverable `StopUnconfirmed` slot whose supervisor has now exited.
        if let Some(ref verified) = verified_exclusive {
            if host
                .inner
                .mcp_host
                .exclusive_coordinator
                .is_stop_unconfirmed(&verified.exclusive_host_key)
            {
                let _ = server_host
                    .reconcile_exclusive_stop_unconfirmed(
                        &host.inner.mcp_host.exclusive_coordinator,
                        &verified.exclusive_host_key,
                        tuning.stop_confirm_timeout,
                    )
                    .await;
            }
            if server_host.has_stopping_instance(&spec.key)
                && !server_host
                    .wait_stopping_confirmed(&spec.key, tuning.stop_confirm_timeout)
                    .await
            {
                record_health_degraded(
                    &host,
                    &owner_agent_id,
                    &binding_id,
                    generation,
                    "previous exclusive push instance stop is unconfirmed; refusing to open duplicate instance",
                    Some(McpSubscriptionFailureKind::UpstreamConflict),
                )
                .await;
                if sleep_or_cancel(outer_backoff, sub_cfg.expires_at, &cancel).await {
                    break 'host_loop;
                }
                outer_backoff = (outer_backoff * 2).min(tuning.max_restart_backoff);
                continue 'host_loop;
            }
        }

        // Acquire exclusive collector lease BEFORE acquiring McpServerHost
        // instance or opening any stream (`先取独占权，再开流`).
        let exclusive_lease: Option<ExclusivePushLeaseGuard> = if let Some(ref verified) =
            verified_exclusive
        {
            match host
                .inner
                .mcp_host
                .exclusive_coordinator
                .acquire_standard_push(&verified.exclusive_host_key, &spec.key)
            {
                Ok(guard) => Some(guard),
                Err(ExclusiveLeaseError::StopUnconfirmed) => {
                    record_health_degraded(
                            &host,
                            &owner_agent_id,
                            &binding_id,
                            generation,
                            "previous exclusive collector stop is unconfirmed; refusing to open push stream",
                            Some(McpSubscriptionFailureKind::UpstreamConflict),
                        )
                        .await;
                    if sleep_or_cancel(outer_backoff, sub_cfg.expires_at, &cancel).await {
                        break 'host_loop;
                    }
                    outer_backoff = (outer_backoff * 2).min(tuning.max_restart_backoff);
                    continue 'host_loop;
                }
                Err(ExclusiveLeaseError::Conflict(reason)) => {
                    record_health_degraded(
                        &host,
                        &owner_agent_id,
                        &binding_id,
                        generation,
                        reason,
                        Some(McpSubscriptionFailureKind::UpstreamConflict),
                    )
                    .await;
                    if sleep_or_cancel(outer_backoff, sub_cfg.expires_at, &cancel).await {
                        break 'host_loop;
                    }
                    outer_backoff = (outer_backoff * 2).min(tuning.max_restart_backoff);
                    continue 'host_loop;
                }
            }
        } else {
            None
        };

        let lease = if verified_exclusive.is_some() {
            match server_host.try_acquire(spec) {
                Ok(lease) => lease,
                Err(()) => {
                    // Stopping tombstone still active: release newly acquired
                    // exclusive lease (no instance was created) and retry.
                    if let Some(ex_lease) = exclusive_lease {
                        ex_lease.release_confirmed();
                    }
                    record_health_degraded(
                        &host,
                        &owner_agent_id,
                        &binding_id,
                        generation,
                        "previous exclusive push instance stop is unconfirmed; refusing to open duplicate instance",
                        Some(McpSubscriptionFailureKind::UpstreamConflict),
                    )
                    .await;
                    if sleep_or_cancel(outer_backoff, sub_cfg.expires_at, &cancel).await {
                        break 'host_loop;
                    }
                    outer_backoff = (outer_backoff * 2).min(tuning.max_restart_backoff);
                    continue 'host_loop;
                }
            }
        } else {
            server_host.acquire(spec)
        };
        outer_backoff = tuning.initial_restart_backoff;
        let mut conn_watch = lease.watch();
        let mut last_failed_attempt = 0u64;
        let mut last_disconnected_epoch = 0u64;
        let mut stream_backoff = tuning.initial_restart_backoff;

        let exit_reason_host_loop = 'instance_loop: loop {
            if cancel.is_cancelled() {
                break 'instance_loop HostLoopAction::Stop;
            }

            // Wait until the shared managed instance is Connected, while
            // remaining responsive to cancel, TTL, and authorization/identity checks.
            let connected = match wait_for_connected_instance(
                &host,
                &owner_agent_id,
                &binding_id,
                generation,
                &sub_cfg,
                &lease,
                &tuning,
                &mut conn_watch,
                &mut last_failed_attempt,
                &mut last_disconnected_epoch,
                &cancel,
            )
            .await
            {
                WaitConnectedOutcome::Connected(conn) => conn,
                WaitConnectedOutcome::Stop => {
                    break 'instance_loop HostLoopAction::Stop;
                }
                WaitConnectedOutcome::Rebind => {
                    break 'instance_loop HostLoopAction::Rebind;
                }
            };

            // Verify server capabilities, exclusive-source guardrail, and
            // persisted delivery mode compatibility BEFORE opening any stream.
            if let Err(reason) = verify_hosted_descriptor(
                &connected.discovery,
                &connected.descriptors,
                &installation,
                &sub_cfg,
                is_admitted_exclusive_push.is_some(),
            ) {
                record_health_degraded(
                    &host,
                    &owner_agent_id,
                    &binding_id,
                    generation,
                    &reason,
                    Some(McpSubscriptionFailureKind::InvalidConfiguration),
                )
                .await;
                break 'instance_loop HostLoopAction::Stop;
            }

            // Re-check authorization, identity boundary, and reload THIS
            // binding's own committed cursor before opening the stream.
            let current =
                match load_current_binding(&host, &owner_agent_id, &binding_id, generation).await {
                    Some(binding) => binding,
                    None => {
                        break 'instance_loop HostLoopAction::Stop;
                    }
                };
            if current.spec.status == BindingStatus::Active {
                was_ever_active = true;
            }
            if current.remote_checkpoint.is_some() {
                saw_replay_cursor = true;
            }

            if let Some(ref ex_lease) = exclusive_lease {
                if !ex_lease.fence().is_live() {
                    break 'instance_loop HostLoopAction::Rebind;
                }
            }

            match check_live_boundary(
                &host,
                &owner_agent_id,
                &binding_id,
                generation,
                &sub_cfg,
                lease.key(),
                &tuning.isolation_context,
            )
            .await
            {
                BoundaryCheck::Matches => {}
                BoundaryCheck::Stop => {
                    break 'instance_loop HostLoopAction::Stop;
                }
                BoundaryCheck::Rebind => {
                    break 'instance_loop HostLoopAction::Rebind;
                }
                BoundaryCheck::Retryable => {
                    if sleep_or_cancel(stream_backoff, sub_cfg.expires_at, &cancel).await {
                        break 'instance_loop HostLoopAction::Stop;
                    }
                    stream_backoff = (stream_backoff * 2).min(tuning.max_restart_backoff);
                    continue 'instance_loop;
                }
            }

            let mut stream_params = StreamEventsParams::new(sub_cfg.event_name.clone())
                .with_buffer_capacity(tuning.stream_queue_capacity.max(1));
            stream_params.arguments = sub_cfg.arguments.clone();
            if reestablish_baseline {
                // Invariant: explicit new baseline is ONLY permitted after a
                // sanitized gap has been durably persisted in `inbox.db`.
                if !current.gap_detected {
                    record_health_degraded(
                        &host,
                        &owner_agent_id,
                        &binding_id,
                        generation,
                        "refusing to establish new stream baseline before gap is durably persisted",
                        Some(McpSubscriptionFailureKind::InvalidConfiguration),
                    )
                    .await;
                    break 'instance_loop HostLoopAction::Stop;
                }
                stream_params.cursor = None;
            } else {
                stream_params.cursor = current.remote_checkpoint.clone();
            }

            let make_fence = || StreamFence {
                cancel: cancel.clone(),
                config: current.spec.config.clone(),
                owner_agent_id: owner_agent_id.clone(),
                connector_id: sub_cfg.connector_id.clone(),
                instance_key: lease.key().clone(),
                conn_epoch: connected.conn_epoch,
                liveness: lease.liveness(),
                exclusive_source: is_admitted_exclusive_push,
                exclusive_fence: exclusive_lease.as_ref().map(|g| g.fence()),
                isolation_context: tuning.isolation_context.clone(),
            };

            let mut expiry = cursor_expiry::Expiry {
                host: &host,
                tuning: &tuning,
                binding_id: &binding_id,
                generation,
                subscription: &sub_cfg,
                fence: make_fence(),
                checkpoint: current.remote_checkpoint.clone(),
            };
            let resumed = stream_params.cursor.is_some();
            if !resumed
                && current.gap_detected
                && current.spec.status == BindingStatus::Degraded
                && is_admitted_exclusive_push == Some(ExclusivePushSourceKind::Telegram)
                && recovery_notice::resume(&expiry).await.is_err()
            {
                if sleep_or_cancel(stream_backoff, sub_cfg.expires_at, &cancel).await {
                    break 'instance_loop HostLoopAction::Stop;
                }
                stream_backoff = (stream_backoff * 2).min(tuning.max_restart_backoff);
                continue 'instance_loop;
            }
            let mut active_since = None;
            let open_res = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    break 'instance_loop HostLoopAction::Stop;
                }
                _ = connected.epoch_cancel.cancelled() => {
                    continue 'instance_loop;
                }
                res = connected.conn.open_stream(stream_params) => res,
            };

            let reader = match open_res {
                Ok(reader) => reader,
                Err(EventTransportError::ConnectionLost { summary, kind }) => {
                    if was_ever_active && !saw_replay_cursor {
                        pending_non_replayable_gap = true;
                        if persist_stream_gap(
                            &host,
                            &tuning,
                            &owner_agent_id,
                            &binding_id,
                            generation,
                            &summary,
                            kind,
                        )
                        .await
                        .is_err()
                        {
                            // Gap persistence failed: NEVER skip gap recording
                            // or establish a fresh baseline without durable gap.
                            lease.report_connection_lost(connected.conn_epoch, &summary, kind);
                            break 'instance_loop HostLoopAction::Stop;
                        }
                    } else {
                        record_health_degraded(
                            &host,
                            &owner_agent_id,
                            &binding_id,
                            generation,
                            &summary,
                            kind,
                        )
                        .await;
                    }
                    lease.report_connection_lost(connected.conn_epoch, &summary, kind);
                    continue 'instance_loop;
                }
                Err(EventTransportError::CursorExpired { termination, .. })
                | Err(EventTransportError::StreamRejected {
                    termination:
                        termination @ Some(StructuredStreamTermination {
                            code:
                                StructuredStreamErrorCode::CursorExpired
                                | StructuredStreamErrorCode::OutOfWindow,
                            ..
                        }),
                    ..
                }) => {
                    if expiry
                        .recover(termination.as_ref(), resumed, &mut expiry_backoff)
                        .await
                    {
                        continue 'instance_loop;
                    }
                    break 'instance_loop HostLoopAction::Stop;
                }
                Err(EventTransportError::StreamRejected {
                    summary,
                    kind,
                    retryable,
                    termination,
                }) => {
                    // Branch strictly on structured termination metadata
                    // (`code`, `scope`, `retryable`, `retry_after_ms`) — never
                    // on untrusted error message text.
                    let is_invalid_cursor = termination
                        .as_ref()
                        .is_some_and(|t| t.code == StructuredStreamErrorCode::InvalidCursor);
                    let is_host_scope = termination
                        .as_ref()
                        .is_some_and(|t| t.scope == Some(StructuredStreamErrorScope::Host));
                    record_health_degraded(
                        &host,
                        &owner_agent_id,
                        &binding_id,
                        generation,
                        &summary,
                        kind,
                    )
                    .await;
                    let retry_after = termination
                        .as_ref()
                        .and_then(|t| t.retry_after_ms)
                        .map(Duration::from_millis);
                    if is_host_scope {
                        lease.report_connection_lost_with_delay(
                            connected.conn_epoch,
                            &summary,
                            kind,
                            retry_after,
                        );
                    }
                    if is_invalid_cursor || !retryable {
                        break 'instance_loop HostLoopAction::Stop;
                    }
                    if is_host_scope {
                        continue 'instance_loop;
                    }
                    let delay = retry_after
                        .map(|d| d.max(stream_backoff))
                        .unwrap_or(stream_backoff);
                    if sleep_or_cancel(delay, sub_cfg.expires_at, &cancel).await {
                        break 'instance_loop HostLoopAction::Stop;
                    }
                    stream_backoff = (stream_backoff * 2).min(tuning.max_restart_backoff);
                    continue 'instance_loop;
                }
            };

            // Spawn bounded per-stream pump task isolated from all peer streams.
            let stream_cancel = connected.epoch_cancel.child_token();
            let (mut rx, pump_state, pump_handle) = spawn_bounded_stream_pump(
                reader,
                server_host.tuning().stream_queue_capacity,
                stream_cancel.clone(),
            );

            let mut recheck = tokio::time::interval_at(
                tokio::time::Instant::now() + tuning.auth_recheck_interval,
                tuning.auth_recheck_interval,
            );
            recheck.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

            let stream_outcome = 'messages: loop {
                if pump_state.overflowed.load(Ordering::Acquire) {
                    break 'messages StreamLoopOutcome::Overflow;
                }

                let ttl_sleep = sleep_until_expiry(sub_cfg.expires_at);
                tokio::pin!(ttl_sleep);

                let maybe_msg = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        break 'messages StreamLoopOutcome::Stop;
                    }
                    _ = connected.epoch_cancel.cancelled() => {
                        break 'messages StreamLoopOutcome::EpochLost;
                    }
                    _ = &mut ttl_sleep => {
                        retire_subscription(
                            &host,
                            &owner_agent_id,
                            &binding_id,
                            generation,
                            Some(BindingStopReason::Expired),
                            None,
                        )
                        .await;
                        break 'messages StreamLoopOutcome::Stop;
                    }
                    _ = pump_state.notify.notified(), if pump_state.overflowed.load(Ordering::Acquire) => {
                        break 'messages StreamLoopOutcome::Overflow;
                    }
                    _ = recheck.tick() => {
                        match check_live_boundary(
                            &host,
                            &owner_agent_id,
                            &binding_id,
                            generation,
                            &sub_cfg,
                            lease.key(),
                            &tuning.isolation_context,
                        )
                        .await
                        {
                            BoundaryCheck::Matches => continue 'messages,
                            BoundaryCheck::Stop => break 'messages StreamLoopOutcome::Stop,
                            BoundaryCheck::Rebind => break 'messages StreamLoopOutcome::Rebind,
                            BoundaryCheck::Retryable => break 'messages StreamLoopOutcome::RetryStream,
                        }
                    }
                    msg = rx.recv() => msg,
                };

                if pump_state.overflowed.load(Ordering::Acquire) {
                    break 'messages StreamLoopOutcome::Overflow;
                }

                match maybe_msg {
                    Some(EventStreamMessage::Active {
                        cursor, truncated, ..
                    }) => {
                        let cursor = cursor.filter(|c| !c.is_empty());
                        if cursor.is_some() {
                            saw_replay_cursor = true;
                        }
                        let gap = (truncated || pending_non_replayable_gap).then_some(true);
                        match commit_mcp_items(
                            &host,
                            &owner_agent_id,
                            &binding_id,
                            generation,
                            &sub_cfg,
                            &transport_kind,
                            &[],
                            McpBatchProgress::Stream {
                                checkpoint: cursor.clone(),
                                gap_detected: gap,
                                activate_opening: true,
                                fence: Some(make_fence()),
                            },
                        )
                        .await
                        {
                            Ok(_) => {
                                was_ever_active = true;
                                pending_non_replayable_gap = false;
                                expiry.checkpoint = cursor.or(expiry.checkpoint);
                                active_since = Some(tokio::time::Instant::now());
                                outages.online(&recovery);
                                reestablish_baseline = false;
                                stream_backoff = tuning.initial_restart_backoff;
                                lease.mark_epoch_healthy(connected.conn_epoch);
                            }
                            Err(CommitError::StopWorker) => {
                                break 'messages StreamLoopOutcome::Stop;
                            }
                            Err(CommitError::IdentityChanged) => {
                                break 'messages StreamLoopOutcome::Rebind;
                            }
                            Err(CommitError::Retryable) => {
                                break 'messages StreamLoopOutcome::RetryStream;
                            }
                        }
                    }
                    Some(EventStreamMessage::Event(item)) => {
                        if active_since.is_none()
                            && (reestablish_baseline
                                || (!resumed
                                    && expiry
                                        .fence
                                        .exclusive_source
                                        .is_some_and(ExclusivePushSourceKind::is_live_only)))
                        {
                            break 'messages StreamLoopOutcome::RetryStream;
                        }
                        if let Some(hook) = &tuning.delivery_hook {
                            match hook.before_commit(&binding_id, &item).await {
                                StreamHookDecision::Proceed => {}
                                StreamHookDecision::CrashConnectionBeforeCommit => {
                                    break 'messages StreamLoopOutcome::ConnectionLost {
                                        summary: "injected pre-commit connection crash".to_owned(),
                                        kind: None,
                                    };
                                }
                            }
                        }
                        if pump_state.overflowed.load(Ordering::Acquire) {
                            break 'messages StreamLoopOutcome::Overflow;
                        }
                        let cursor = item.cursor.clone().filter(|c| !c.is_empty());
                        if cursor.is_some() {
                            saw_replay_cursor = true;
                        }
                        let gap = pending_non_replayable_gap.then_some(true);
                        match commit_mcp_items(
                            &host,
                            &owner_agent_id,
                            &binding_id,
                            generation,
                            &sub_cfg,
                            &transport_kind,
                            &[item],
                            McpBatchProgress::Stream {
                                checkpoint: cursor.clone(),
                                gap_detected: gap,
                                activate_opening: !was_ever_active,
                                fence: Some(make_fence()),
                            },
                        )
                        .await
                        {
                            Ok(outcome) => {
                                was_ever_active = true;
                                pending_non_replayable_gap = false;
                                stream_backoff = tuning.initial_restart_backoff;
                                lease.mark_epoch_healthy(connected.conn_epoch);
                                if outcome.inserted > 0
                                    || (cursor.is_some() && cursor != expiry.checkpoint)
                                {
                                    expiry_backoff = tuning.initial_restart_backoff;
                                    outages.progress(&recovery);
                                }
                                expiry.checkpoint = cursor.or(expiry.checkpoint);
                                if outcome.inserted > 0 {
                                    host.notify_inbox_wake();
                                }
                                if sub_cfg.retire_on_terminal && outcome.saw_terminal {
                                    retire_subscription(
                                        &host,
                                        &owner_agent_id,
                                        &binding_id,
                                        generation,
                                        Some(BindingStopReason::RetiredOnTerminal),
                                        None,
                                    )
                                    .await;
                                    break 'messages StreamLoopOutcome::Stop;
                                }
                            }
                            Err(CommitError::StopWorker) => {
                                break 'messages StreamLoopOutcome::Stop;
                            }
                            Err(CommitError::IdentityChanged) => {
                                break 'messages StreamLoopOutcome::Rebind;
                            }
                            Err(CommitError::Retryable) => {
                                break 'messages StreamLoopOutcome::RetryStream;
                            }
                        }
                    }
                    Some(EventStreamMessage::Heartbeat { cursor }) => {
                        if active_since.is_some() {
                            if let Some(cursor) = cursor.filter(|c| !c.is_empty()) {
                                saw_replay_cursor = true;
                                match commit_mcp_items(
                                    &host,
                                    &owner_agent_id,
                                    &binding_id,
                                    generation,
                                    &sub_cfg,
                                    &transport_kind,
                                    &[],
                                    McpBatchProgress::Stream {
                                        checkpoint: Some(cursor.clone()),
                                        gap_detected: None,
                                        activate_opening: false,
                                        fence: Some(make_fence()),
                                    },
                                )
                                .await
                                {
                                    Ok(_) => {
                                        expiry.checkpoint = Some(cursor);
                                        stream_backoff = tuning.initial_restart_backoff;
                                    }
                                    Err(CommitError::StopWorker) => {
                                        break 'messages StreamLoopOutcome::Stop;
                                    }
                                    Err(CommitError::IdentityChanged) => {
                                        break 'messages StreamLoopOutcome::Rebind;
                                    }
                                    Err(CommitError::Retryable) => {
                                        break 'messages StreamLoopOutcome::RetryStream;
                                    }
                                }
                            }
                        }
                    }
                    Some(EventStreamMessage::Error { code, .. }) => {
                        let msg = format!("MCP stream occurrence error (code: {code})");
                        record_health_degraded(
                            &host,
                            &owner_agent_id,
                            &binding_id,
                            generation,
                            &msg,
                            None,
                        )
                        .await;
                    }
                    Some(EventStreamMessage::Terminated) => {
                        break 'messages StreamLoopOutcome::StreamEnded;
                    }
                    Some(_) => {}
                    None => match pump_state.take_exit() {
                        Some(StreamExitReason::Overflow) => {
                            break 'messages StreamLoopOutcome::Overflow;
                        }
                        Some(StreamExitReason::ConnectionLost { summary, kind }) => {
                            break 'messages StreamLoopOutcome::ConnectionLost { summary, kind };
                        }
                        Some(StreamExitReason::StreamFailed {
                            summary,
                            kind,
                            retryable,
                            cursor_expired,
                            termination,
                        }) => {
                            break 'messages StreamLoopOutcome::StreamFailed {
                                summary,
                                kind,
                                retryable,
                                cursor_expired,
                                termination,
                            };
                        }
                        Some(StreamExitReason::Eof) | None => {
                            break 'messages StreamLoopOutcome::StreamEnded;
                        }
                    },
                }
            };

            // Stop the pump and wait for reader.cancel() to finish cleanly
            // before re-opening or releasing the instance lease.
            let flapping = outages.disconnected(&recovery, tuning.max_restart_backoff);
            stream_cancel.cancel();
            drop(rx);
            let _ = pump_handle.await;

            // Replayable streams normally just resume after an EOF/epoch
            // change. During a short-lived recovery, don't leave the last
            // /active looking healthy while the worker is offline.
            if flapping
                && matches!(
                    stream_outcome,
                    StreamLoopOutcome::StreamEnded
                        | StreamLoopOutcome::EpochLost
                        | StreamLoopOutcome::RetryStream
                        | StreamLoopOutcome::Rebind
                )
            {
                recovery_notice::mark_disconnected(&expiry).await;
            }
            if flapping {
                outages.recheck(&recovery);
            }
            match stream_outcome {
                StreamLoopOutcome::Stop => {
                    break 'instance_loop HostLoopAction::Stop;
                }
                StreamLoopOutcome::Rebind => {
                    break 'instance_loop HostLoopAction::Rebind;
                }
                StreamLoopOutcome::EpochLost => {
                    if was_ever_active && !saw_replay_cursor {
                        pending_non_replayable_gap = true;
                        if persist_stream_gap(
                            &host,
                            &tuning,
                            &owner_agent_id,
                            &binding_id,
                            generation,
                            "MCP event server connection lost on non-replayable stream",
                            None,
                        )
                        .await
                        .is_err()
                        {
                            break 'instance_loop HostLoopAction::Stop;
                        }
                    }
                    continue 'instance_loop;
                }
                StreamLoopOutcome::ConnectionLost { summary, kind } => {
                    if was_ever_active && !saw_replay_cursor {
                        pending_non_replayable_gap = true;
                        if persist_stream_gap(
                            &host,
                            &tuning,
                            &owner_agent_id,
                            &binding_id,
                            generation,
                            &summary,
                            kind,
                        )
                        .await
                        .is_err()
                        {
                            lease.report_connection_lost(connected.conn_epoch, &summary, kind);
                            break 'instance_loop HostLoopAction::Stop;
                        }
                    } else {
                        record_health_degraded(
                            &host,
                            &owner_agent_id,
                            &binding_id,
                            generation,
                            &summary,
                            kind,
                        )
                        .await;
                    }
                    lease.report_connection_lost(connected.conn_epoch, &summary, kind);
                    continue 'instance_loop;
                }
                StreamLoopOutcome::Overflow => {
                    let non_replayable = !saw_replay_cursor;
                    if non_replayable {
                        pending_non_replayable_gap = true;
                    }
                    let summary = if non_replayable {
                        "MCP event stream bounded queue overflowed on non-replayable stream"
                    } else {
                        "MCP event stream bounded queue overflowed; recovering from committed cursor"
                    };
                    if non_replayable {
                        if persist_stream_gap(
                            &host,
                            &tuning,
                            &owner_agent_id,
                            &binding_id,
                            generation,
                            summary,
                            None,
                        )
                        .await
                        .is_err()
                        {
                            break 'instance_loop HostLoopAction::Stop;
                        }
                    } else {
                        record_health_degraded(
                            &host,
                            &owner_agent_id,
                            &binding_id,
                            generation,
                            summary,
                            None,
                        )
                        .await;
                    }
                    if sleep_or_cancel(stream_backoff, sub_cfg.expires_at, &cancel).await {
                        break 'instance_loop HostLoopAction::Stop;
                    }
                    stream_backoff = (stream_backoff * 2).min(tuning.max_restart_backoff);
                    continue 'instance_loop;
                }
                StreamLoopOutcome::StreamFailed {
                    summary,
                    kind,
                    retryable,
                    cursor_expired,
                    termination,
                } => {
                    let is_invalid_cursor = termination
                        .as_ref()
                        .is_some_and(|t| t.code == StructuredStreamErrorCode::InvalidCursor);
                    let is_cursor_expired = cursor_expired
                        || termination.as_ref().is_some_and(|t| {
                            matches!(
                                t.code,
                                StructuredStreamErrorCode::CursorExpired
                                    | StructuredStreamErrorCode::OutOfWindow
                            )
                        });
                    let is_host_scope = termination
                        .as_ref()
                        .is_some_and(|t| t.scope == Some(StructuredStreamErrorScope::Host));
                    if is_cursor_expired {
                        if active_since.is_some_and(|start: tokio::time::Instant| {
                            start.elapsed() >= tuning.max_restart_backoff
                        }) {
                            expiry_backoff = tuning.initial_restart_backoff;
                        }
                        if expiry
                            .recover(
                                termination.as_ref(),
                                resumed || active_since.is_some(),
                                &mut expiry_backoff,
                            )
                            .await
                        {
                            continue 'instance_loop;
                        }
                        break 'instance_loop HostLoopAction::Stop;
                    }
                    record_health_degraded(
                        &host,
                        &owner_agent_id,
                        &binding_id,
                        generation,
                        &summary,
                        kind,
                    )
                    .await;
                    let retry_after = termination
                        .as_ref()
                        .and_then(|t| t.retry_after_ms)
                        .map(Duration::from_millis);
                    if is_host_scope {
                        lease.report_connection_lost_with_delay(
                            connected.conn_epoch,
                            &summary,
                            kind,
                            retry_after,
                        );
                    }
                    if is_invalid_cursor || !retryable {
                        break 'instance_loop HostLoopAction::Stop;
                    }
                    if is_host_scope {
                        continue 'instance_loop;
                    }
                    let delay = retry_after
                        .map(|d| d.max(stream_backoff))
                        .unwrap_or(stream_backoff);
                    if sleep_or_cancel(delay, sub_cfg.expires_at, &cancel).await {
                        break 'instance_loop HostLoopAction::Stop;
                    }
                    stream_backoff = (stream_backoff * 2).min(tuning.max_restart_backoff);
                    continue 'instance_loop;
                }
                StreamLoopOutcome::StreamEnded | StreamLoopOutcome::RetryStream => {
                    if was_ever_active && !saw_replay_cursor {
                        pending_non_replayable_gap = true;
                        if persist_stream_gap(
                            &host,
                            &tuning,
                            &owner_agent_id,
                            &binding_id,
                            generation,
                            "MCP event stream ended on non-replayable stream",
                            None,
                        )
                        .await
                        .is_err()
                        {
                            break 'instance_loop HostLoopAction::Stop;
                        }
                    }
                    if sleep_or_cancel(stream_backoff, sub_cfg.expires_at, &cancel).await {
                        break 'instance_loop HostLoopAction::Stop;
                    }
                    stream_backoff = (stream_backoff * 2).min(tuning.max_restart_backoff);
                    continue 'instance_loop;
                }
            }
        };

        // On exclusive Push rebind (e.g. credential rotation / config change),
        // fence this generation and evict the stale instance immediately so
        // sibling streams exit cleanly before the new generation acquires.
        let stop_timeout = tuning.stop_confirm_timeout;
        let stop_confirmed = if matches!(exit_reason_host_loop, HostLoopAction::Rebind)
            && exclusive_lease.is_some()
        {
            if let Some(ref ex_lease) = exclusive_lease {
                ex_lease.fence_now();
            }
            let evicted_ok = server_host
                .evict_instance_confirmed(lease.key(), stop_timeout)
                .await;
            let lease_ok = lease.release_confirmed(stop_timeout).await;
            evicted_ok && lease_ok
        } else {
            lease.release_confirmed(stop_timeout).await
        };

        if let Some(ex_lease) = exclusive_lease {
            if stop_confirmed {
                ex_lease.release_confirmed();
            } else {
                ex_lease.mark_stop_unconfirmed();
                break 'host_loop;
            }
        }

        match exit_reason_host_loop {
            HostLoopAction::Stop => break 'host_loop,
            HostLoopAction::Rebind => continue 'host_loop,
        }
    }

    debug!(binding_id = %binding_id, generation, "MCP hosted stream worker exited");
}

async fn persist_stream_gap(
    host: &RuntimeHost,
    tuning: &ServerHostTuning,
    owner_agent_id: &str,
    binding_id: &str,
    generation: u64,
    summary: &str,
    kind: Option<McpSubscriptionFailureKind>,
) -> Result<(), ()> {
    if let Some(hook) = &tuning.gap_persist_hook {
        if hook.before_persist_gap(binding_id, summary).await.is_err() {
            return Err(());
        }
    }
    persist_binding_gap(host, owner_agent_id, binding_id, generation, summary, kind)
        .await
        .map_err(|_| ())
}

enum HostLoopAction {
    Stop,
    Rebind,
}

enum StreamLoopOutcome {
    Stop,
    Rebind,
    EpochLost,
    Overflow,
    RetryStream,
    StreamEnded,
    StreamFailed {
        summary: String,
        kind: Option<McpSubscriptionFailureKind>,
        retryable: bool,
        cursor_expired: bool,
        termination: Option<StructuredStreamTermination>,
    },
    ConnectionLost {
        summary: String,
        kind: Option<McpSubscriptionFailureKind>,
    },
}

enum WaitConnectedOutcome {
    Connected(ConnectedInstance),
    Stop,
    Rebind,
}

#[allow(clippy::too_many_arguments)]
async fn wait_for_connected_instance(
    host: &RuntimeHost,
    owner_agent_id: &str,
    binding_id: &str,
    generation: u64,
    sub_cfg: &PersistedMcpSubscriptionConfig,
    lease: &InstanceLease,
    tuning: &ServerHostTuning,
    conn_watch: &mut watch::Receiver<ConnSnapshot>,
    last_failed_attempt: &mut u64,
    last_disconnected_epoch: &mut u64,
    cancel: &CancellationToken,
) -> WaitConnectedOutcome {
    let mut recheck = tokio::time::interval_at(
        tokio::time::Instant::now() + tuning.auth_recheck_interval,
        tuning.auth_recheck_interval,
    );
    recheck.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        let current = conn_watch.borrow_and_update().clone();
        match current {
            ConnSnapshot::Connected(conn) if !conn.epoch_cancel.is_cancelled() => {
                return WaitConnectedOutcome::Connected(conn);
            }
            ConnSnapshot::Failed {
                attempt,
                summary,
                kind,
            } => {
                if attempt > *last_failed_attempt {
                    *last_failed_attempt = attempt;
                    record_health_degraded(
                        host,
                        owner_agent_id,
                        binding_id,
                        generation,
                        &summary,
                        kind,
                    )
                    .await;
                }
            }
            ConnSnapshot::Disconnected {
                epoch,
                summary,
                kind,
            } => {
                if epoch > *last_disconnected_epoch {
                    *last_disconnected_epoch = epoch;
                    record_health_degraded(
                        host,
                        owner_agent_id,
                        binding_id,
                        generation,
                        &summary,
                        kind,
                    )
                    .await;
                }
            }
            ConnSnapshot::Stopped => {
                return WaitConnectedOutcome::Rebind;
            }
            ConnSnapshot::Starting | ConnSnapshot::Connected(_) => {}
        }

        let ttl_sleep = sleep_until_expiry(sub_cfg.expires_at);
        tokio::pin!(ttl_sleep);

        tokio::select! {
            biased;
            _ = cancel.cancelled() => return WaitConnectedOutcome::Stop,
            _ = &mut ttl_sleep => {
                retire_subscription(
                    host,
                    owner_agent_id,
                    binding_id,
                    generation,
                    Some(BindingStopReason::Expired),
                    None,
                )
                .await;
                return WaitConnectedOutcome::Stop;
            }
            _ = recheck.tick() => {
                match check_live_boundary(
                    host,
                    owner_agent_id,
                    binding_id,
                    generation,
                    sub_cfg,
                    lease.key(),
                    &tuning.isolation_context,
                )
                .await
                {
                    BoundaryCheck::Matches | BoundaryCheck::Retryable => {}
                    BoundaryCheck::Stop => return WaitConnectedOutcome::Stop,
                    BoundaryCheck::Rebind => return WaitConnectedOutcome::Rebind,
                }
            }
            changed = conn_watch.changed() => {
                if changed.is_err() {
                    return WaitConnectedOutcome::Rebind;
                }
            }
        }
    }
}

enum BoundaryCheck {
    Matches,
    Rebind,
    Stop,
    Retryable,
}

async fn check_live_boundary(
    host: &RuntimeHost,
    owner_agent_id: &str,
    binding_id: &str,
    generation: u64,
    sub_cfg: &PersistedMcpSubscriptionConfig,
    expected_key: &ServerInstanceKey,
    isolation_context: &str,
) -> BoundaryCheck {
    let installation =
        match check_worker_authorization(host, owner_agent_id, binding_id, generation, sub_cfg)
            .await
        {
            Ok(installation) => installation,
            Err(CommitError::StopWorker) => return BoundaryCheck::Stop,
            Err(CommitError::IdentityChanged) => return BoundaryCheck::Rebind,
            Err(CommitError::Retryable) => return BoundaryCheck::Retryable,
        };
    if sub_cfg.is_exclusive_push() {
        let trusted_provider = super::source_host::derive_trusted_provider_id(&installation);
        let policy = effective_exclusive_push_admission(host);
        let admitted = exclusive_identity::classify_exclusive_push_source(
            trusted_provider.as_deref(),
            &sub_cfg.event_name,
        )
        .ok()
        .flatten()
        .is_some_and(|source| source.is_admitted(policy));
        if !admitted {
            return BoundaryCheck::Rebind;
        }
    }
    let home_dir = host.config().home_dir.clone();
    let auth_host = host.clone();
    let owner = owner_agent_id.to_owned();
    let connector_id = sub_cfg.connector_id.clone();
    let expected = expected_key.clone();
    let isolation = isolation_context.to_owned();

    let result = tokio::task::spawn_blocking(move || {
        let config_path = holon_config::persisted_config_path(&home_dir);
        holon_config::with_persisted_config_read_lock(&config_path, || {
            let Ok(cfg) = load_effective_mcp_config(&auth_host) else {
                return Err(keys::InstanceBoundaryMismatch::LockUnavailable);
            };
            keys::verify_instance_key_locked(
                &home_dir,
                &cfg,
                &owner,
                &connector_id,
                &installation,
                &expected,
                &isolation,
            )
            .map(|_guard| ())
        })
        .unwrap_or(Err(keys::InstanceBoundaryMismatch::LockUnavailable))
    })
    .await;

    match result {
        Ok(Ok(())) => BoundaryCheck::Matches,
        Ok(Err(keys::InstanceBoundaryMismatch::Changed)) => BoundaryCheck::Rebind,
        Ok(Err(keys::InstanceBoundaryMismatch::LockUnavailable)) | Err(_) => {
            BoundaryCheck::Retryable
        }
    }
}

fn verify_hosted_descriptor(
    discovery: &EventServerDiscovery,
    descriptors: &[EventDescriptor],
    installation: &ConnectorInstanceConfigFile,
    sub_cfg: &PersistedMcpSubscriptionConfig,
    admitted_exclusive_push: bool,
) -> Result<(), String> {
    if !discovery.events_capable {
        return Err(format!(
            "MCP installation '{}' does not advertise io.modelcontextprotocol/events",
            sub_cfg.connector_id
        ));
    }
    let Some(descriptor) = descriptors.iter().find(|d| d.name == sub_cfg.event_name) else {
        return Err(format!(
            "event '{}' is not advertised by the MCP server",
            sub_cfg.event_name
        ));
    };
    if admitted_exclusive_push {
        // Admitted standard Push for known exclusive sources MUST NOT declare
        // legacy `exclusive_single_consumer` (that belongs to old Collect) and
        // MUST advertise push/stream delivery.
        if descriptor.consumption_declaration().is_err() {
            return Err(format!(
                "exclusive push event '{}' has malformed consumption metadata",
                sub_cfg.event_name
            ));
        }
        if let Ok(Some(decl)) = descriptor.consumption_declaration() {
            return Err(format!(
                "exclusive push event '{}' declared removed legacy mode ({:?}); upgrade to a standard Push plugin and run explicit migration",
                sub_cfg.event_name, decl.mode
            ));
        }
        if !descriptor_supports_persisted_mode(&descriptor.delivery, "push") {
            return Err(format!(
                "exclusive push event '{}' does not advertise push delivery (advertised={:?})",
                sub_cfg.event_name, descriptor.delivery
            ));
        }
    } else {
        ensure_legacy_consumption_allowed(installation, descriptor, &sub_cfg.event_name)?;
    }
    if !descriptor_supports_persisted_mode(&descriptor.delivery, &sub_cfg.delivery_mode) {
        return Err(format!(
            "persisted delivery mode '{}' for event '{}' is no longer advertised by the MCP server (advertised={:?})",
            sub_cfg.delivery_mode, sub_cfg.event_name, descriptor.delivery
        ));
    }
    Ok(())
}

/// Fencing guard passed into [`commit_mcp_items`] for every hosted poll page
/// commit. Verifies cancellation, instance generation/epoch liveness, expected
/// checkpoint & config, credential revision (under `CredentialStoreLock`),
/// effective grants, resolved version, and execution environment atomically
/// before writing to `inbox.db`.
pub(crate) struct HostedPollFence {
    pub(crate) cancel: CancellationToken,
    pub(crate) checkpoint: Option<String>,
    pub(crate) config: Value,
    pub(crate) owner_agent_id: String,
    pub(crate) connector_id: String,
    pub(crate) instance_key: ServerInstanceKey,
    pub(crate) conn_epoch: u64,
    pub(crate) liveness: InstanceLiveness,
    pub(crate) isolation_context: String,
}

impl HostedPollFence {
    pub(crate) fn lock_identity(
        &self,
        host: &RuntimeHost,
        installation: &ConnectorInstanceConfigFile,
    ) -> Result<Option<CredentialStoreLock>, InboxError> {
        if self.cancel.is_cancelled() {
            return Err(InboxError::Invalid("stream worker cancelled"));
        }
        if !self.liveness.is_live(self.conn_epoch) {
            return Err(InboxError::Invalid("poll identity changed"));
        }
        let cfg = load_effective_mcp_config(host)
            .map_err(|_| InboxError::Invalid(super::AUTHORIZATION_UNAVAILABLE))?;
        keys::verify_instance_key_locked(
            &host.config().home_dir,
            &cfg,
            &self.owner_agent_id,
            &self.connector_id,
            installation,
            &self.instance_key,
            &self.isolation_context,
        )
        .map_err(|mismatch| match mismatch {
            keys::InstanceBoundaryMismatch::Changed => InboxError::Invalid("poll identity changed"),
            keys::InstanceBoundaryMismatch::LockUnavailable => {
                InboxError::Invalid(super::AUTHORIZATION_UNAVAILABLE)
            }
        })
    }
}

/// Entrypoint for all non-exclusive, non-`shared_poll` `poll` MCP
/// subscriptions, sharing an MCP server process & event connection via
/// [`McpServerHost`] strictly within the same security boundary while keeping
/// per-binding scheduling, pagination, rate limiting, cursor, and commit
/// isolation.
pub(super) async fn run_hosted_poll_worker(
    host: RuntimeHost,
    owner_agent_id: String,
    binding_id: String,
    generation: u64,
    sub_cfg: PersistedMcpSubscriptionConfig,
    cancel: CancellationToken,
) {
    let server_host = host.inner.mcp_host.server_host.clone();
    let mut outer_backoff = server_host.tuning().initial_restart_backoff;
    let mut conflict_backoff = PollConflictBackoff::default();

    'host_loop: loop {
        if cancel.is_cancelled() {
            break;
        }
        if let Some(expires_at) = sub_cfg.expires_at {
            if Utc::now() >= expires_at {
                retire_subscription(
                    &host,
                    &owner_agent_id,
                    &binding_id,
                    generation,
                    Some(BindingStopReason::Expired),
                    None,
                )
                .await;
                break;
            }
        }

        if load_current_binding(&host, &owner_agent_id, &binding_id, generation)
            .await
            .is_none()
        {
            break;
        }

        let tuning = server_host.tuning();
        let installation = match check_worker_authorization(
            &host,
            &owner_agent_id,
            &binding_id,
            generation,
            &sub_cfg,
        )
        .await
        {
            Ok(installation) => installation,
            Err(CommitError::StopWorker) => break,
            Err(CommitError::Retryable | CommitError::IdentityChanged) => {
                if sleep_or_cancel(outer_backoff, sub_cfg.expires_at, &cancel).await {
                    break;
                }
                outer_backoff = (outer_backoff * 2).min(tuning.max_restart_backoff);
                continue;
            }
        };
        let transport_kind = installation.transport.kind_str().to_string();
        let min_poll_ms = installation.min_poll_interval_ms();

        // Fail closed before connecting or launching any plugin subprocess if a
        // persisted legacy exclusive binding or known exclusive provider ever
        // reaches the hosted poll worker.
        let trusted_provider = super::source_host::derive_trusted_provider_id(&installation);
        if sub_cfg.exclusive.is_some()
            || super::source_host::is_known_exclusive_provider(trusted_provider.as_deref())
        {
            record_health_degraded(
                &host,
                &owner_agent_id,
                &binding_id,
                generation,
                super::LEGACY_EXCLUSIVE_MIGRATION_REQUIRED,
                Some(McpSubscriptionFailureKind::InvalidConfiguration),
            )
            .await;
            break 'host_loop;
        }

        let connector_cfg = match load_effective_mcp_config(&host) {
            Ok(cfg) => cfg,
            Err(_) => {
                record_health_degraded(
                    &host,
                    &owner_agent_id,
                    &binding_id,
                    generation,
                    super::AUTHORIZATION_UNAVAILABLE,
                    None,
                )
                .await;
                if sleep_or_cancel(outer_backoff, sub_cfg.expires_at, &cancel).await {
                    break;
                }
                outer_backoff = (outer_backoff * 2).min(tuning.max_restart_backoff);
                continue;
            }
        };

        let spec = match keys::derive_server_instance_spec(
            &host.config().home_dir,
            &connector_cfg,
            &owner_agent_id,
            &sub_cfg.connector_id,
            &installation,
            host.inner.mcp_host.credential_lock.clone(),
            &tuning.isolation_context,
        )
        .await
        {
            Ok(spec) => spec,
            Err(err) => {
                let summary = if transport_kind == "stdio" {
                    "MCP stdio connection configuration failed".to_owned()
                } else {
                    err.to_string()
                };
                record_health_degraded(
                    &host,
                    &owner_agent_id,
                    &binding_id,
                    generation,
                    &summary,
                    diagnosis::host_failure(&err, &transport_kind),
                )
                .await;
                if sleep_or_cancel(outer_backoff, sub_cfg.expires_at, &cancel).await {
                    break;
                }
                outer_backoff = (outer_backoff * 2).min(tuning.max_restart_backoff);
                continue;
            }
        };

        let lease = server_host.acquire(spec);
        outer_backoff = tuning.initial_restart_backoff;
        let mut conn_watch = lease.watch();
        let mut last_failed_attempt = 0u64;
        let mut last_disconnected_epoch = 0u64;
        let mut poll_backoff = tuning.initial_restart_backoff;

        let exit_action = 'instance_loop: loop {
            if cancel.is_cancelled() {
                break 'instance_loop HostLoopAction::Stop;
            }

            let connected = match wait_for_connected_instance(
                &host,
                &owner_agent_id,
                &binding_id,
                generation,
                &sub_cfg,
                &lease,
                &tuning,
                &mut conn_watch,
                &mut last_failed_attempt,
                &mut last_disconnected_epoch,
                &cancel,
            )
            .await
            {
                WaitConnectedOutcome::Connected(conn) => conn,
                WaitConnectedOutcome::Stop => break 'instance_loop HostLoopAction::Stop,
                WaitConnectedOutcome::Rebind => break 'instance_loop HostLoopAction::Rebind,
            };

            if let Err(reason) = verify_hosted_descriptor(
                &connected.discovery,
                &connected.descriptors,
                &installation,
                &sub_cfg,
                false,
            ) {
                record_health_degraded(
                    &host,
                    &owner_agent_id,
                    &binding_id,
                    generation,
                    &reason,
                    Some(McpSubscriptionFailureKind::InvalidConfiguration),
                )
                .await;
                break 'instance_loop HostLoopAction::Stop;
            }

            'poll_loop: loop {
                if cancel.is_cancelled() {
                    break 'instance_loop HostLoopAction::Stop;
                }
                if connected.epoch_cancel.is_cancelled() {
                    continue 'instance_loop;
                }
                if let Some(expires_at) = sub_cfg.expires_at {
                    if Utc::now() >= expires_at {
                        retire_subscription(
                            &host,
                            &owner_agent_id,
                            &binding_id,
                            generation,
                            Some(BindingStopReason::Expired),
                            None,
                        )
                        .await;
                        break 'instance_loop HostLoopAction::Stop;
                    }
                }

                let current =
                    match load_current_binding(&host, &owner_agent_id, &binding_id, generation)
                        .await
                    {
                        Some(binding) => binding,
                        None => break 'instance_loop HostLoopAction::Stop,
                    };

                let mut cursor = current.remote_checkpoint.clone();
                let mut next_delay = Duration::from_millis(min_poll_ms);

                for _ in 0..MAX_BURST_POLL_PAGES {
                    if cancel.is_cancelled() {
                        break 'instance_loop HostLoopAction::Stop;
                    }
                    if connected.epoch_cancel.is_cancelled() {
                        continue 'instance_loop;
                    }

                    match check_live_boundary(
                        &host,
                        &owner_agent_id,
                        &binding_id,
                        generation,
                        &sub_cfg,
                        lease.key(),
                        &tuning.isolation_context,
                    )
                    .await
                    {
                        BoundaryCheck::Matches => {}
                        BoundaryCheck::Stop => break 'instance_loop HostLoopAction::Stop,
                        BoundaryCheck::Rebind => break 'instance_loop HostLoopAction::Rebind,
                        BoundaryCheck::Retryable => {
                            next_delay = poll_backoff;
                            poll_backoff = (poll_backoff * 2).min(tuning.max_restart_backoff);
                            break;
                        }
                    }

                    let mut params = PollEventsParams::new(sub_cfg.event_name.clone());
                    params.arguments = sub_cfg.arguments.clone();
                    params.cursor = cursor.clone();
                    params.max_events = Some(DEFAULT_POLL_MAX_EVENTS);

                    let poll_res = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => {
                            break 'instance_loop HostLoopAction::Stop;
                        }
                        _ = connected.epoch_cancel.cancelled() => {
                            continue 'instance_loop;
                        }
                        res = connected.conn.poll_events(params) => res,
                    };

                    match poll_res {
                        Ok(page) => {
                            let fence = HostedPollFence {
                                cancel: cancel.clone(),
                                checkpoint: cursor.clone(),
                                config: current.spec.config.clone(),
                                owner_agent_id: owner_agent_id.clone(),
                                connector_id: sub_cfg.connector_id.clone(),
                                instance_key: lease.key().clone(),
                                conn_epoch: connected.conn_epoch,
                                liveness: lease.liveness(),
                                isolation_context: tuning.isolation_context.clone(),
                            };
                            match commit_mcp_items(
                                &host,
                                &owner_agent_id,
                                &binding_id,
                                generation,
                                &sub_cfg,
                                &transport_kind,
                                &page.events,
                                McpBatchProgress::Poll {
                                    cursor: page.cursor.clone(),
                                    truncated: page.truncated,
                                    fence: Some(PollFence::Hosted(fence)),
                                },
                            )
                            .await
                            {
                                Ok(outcome) => {
                                    poll_backoff = tuning.initial_restart_backoff;
                                    conflict_backoff = PollConflictBackoff::default();
                                    lease.mark_epoch_healthy(connected.conn_epoch);
                                    if page.cursor.as_deref() != Some("") {
                                        cursor = page.cursor;
                                    }
                                    if outcome.inserted > 0 {
                                        host.notify_inbox_wake();
                                    }
                                    if sub_cfg.retire_on_terminal && outcome.saw_terminal {
                                        retire_subscription(
                                            &host,
                                            &owner_agent_id,
                                            &binding_id,
                                            generation,
                                            Some(BindingStopReason::RetiredOnTerminal),
                                            None,
                                        )
                                        .await;
                                        break 'instance_loop HostLoopAction::Stop;
                                    }
                                    let suggested = page.next_poll_ms.unwrap_or(min_poll_ms);
                                    next_delay = Duration::from_millis(suggested.max(min_poll_ms));
                                    if !page.has_more {
                                        break;
                                    }
                                }
                                Err(CommitError::StopWorker) => {
                                    break 'instance_loop HostLoopAction::Stop;
                                }
                                Err(CommitError::IdentityChanged) => {
                                    break 'instance_loop HostLoopAction::Rebind;
                                }
                                Err(CommitError::Retryable) => {
                                    next_delay = poll_backoff;
                                    poll_backoff =
                                        (poll_backoff * 2).min(tuning.max_restart_backoff);
                                    break;
                                }
                            }
                        }
                        Err(PollTransportError::Conflict { summary }) => {
                            record_health_degraded(
                                &host,
                                &owner_agent_id,
                                &binding_id,
                                generation,
                                &summary,
                                Some(McpSubscriptionFailureKind::UpstreamConflict),
                            )
                            .await;
                            next_delay = conflict_backoff
                                .next_delay(min_poll_ms, uuid::Uuid::new_v4().as_u128() as u32);
                            break;
                        }
                        Err(PollTransportError::ConnectionLost { summary, kind }) => {
                            conflict_backoff = PollConflictBackoff::default();
                            record_health_degraded(
                                &host,
                                &owner_agent_id,
                                &binding_id,
                                generation,
                                &summary,
                                kind,
                            )
                            .await;
                            lease.report_connection_lost(connected.conn_epoch, &summary, kind);
                            continue 'instance_loop;
                        }
                        Err(PollTransportError::RequestFailed { summary, kind }) => {
                            conflict_backoff = PollConflictBackoff::default();
                            record_health_degraded(
                                &host,
                                &owner_agent_id,
                                &binding_id,
                                generation,
                                &summary,
                                kind,
                            )
                            .await;
                            next_delay = poll_backoff;
                            poll_backoff = (poll_backoff * 2).min(tuning.max_restart_backoff);
                            break;
                        }
                    }
                }

                // Wait for next poll interval while staying interruptible by
                // binding cancellation, TTL expiry, or shared connection loss.
                let effective_delay = match sub_cfg.expires_at {
                    Some(deadline) => {
                        let until_expiry =
                            (deadline - Utc::now()).to_std().unwrap_or(Duration::ZERO);
                        next_delay.min(until_expiry)
                    }
                    None => next_delay,
                };
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        break 'instance_loop HostLoopAction::Stop;
                    }
                    _ = connected.epoch_cancel.cancelled() => {
                        continue 'instance_loop;
                    }
                    _ = tokio::time::sleep(effective_delay) => {}
                }
                continue 'poll_loop;
            }
        };

        lease.release().await;

        match exit_action {
            HostLoopAction::Stop => break 'host_loop,
            HostLoopAction::Rebind => continue 'host_loop,
        }
    }

    debug!(binding_id = %binding_id, generation, "MCP hosted poll worker exited");
}

async fn sleep_until_expiry(expires_at: Option<DateTime<Utc>>) {
    match expires_at {
        Some(deadline) => {
            let remaining = (deadline - Utc::now()).to_std().unwrap_or(Duration::ZERO);
            tokio::time::sleep(remaining).await;
        }
        None => std::future::pending::<()>().await,
    }
}
