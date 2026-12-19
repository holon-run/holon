//! Daemon-local Exclusive Source Host manager and testable ingestion lifecycle
//! (`#5471` / `#5475`).
//!
//! Responsibilities owned here:
//! - Side-effect-free resolution (`events/resolve`) and fail-closed validation
//!   before acquiring any lease or starting any consumer.
//! - Serialized daemon-local lease acquisition keyed strictly by
//!   `host:v1:<trusted_provider_id>:<environment>:<principal_kind>:<principal_id>`
//!   (never by connector alias, credential profile, chat, descriptor, or creator).
//! - Managing the active subscription set, independent per-`StreamKey` intake
//!   loops, monotonic `stream_generation` / `lease_token` fencing, and confirmed
//!   stop-before-replace handovers while plugins own underlying connections.
//! - Injectable [`StreamProgressStore`] for durable cursor reads/commits without
//!   premature upstream confirmation on failure.
//!
//! Not owned here:
//! - Production `holon-inbox` fan-out wiring and CLI/HTTP diagnostics (`#5476`).
//! - Replayable Source Stream coalescing (`replayable_stream.rs`).
//! - `per_agent` MCP tool session pooling (`tools.rs`).
//! - Cross-daemon leader election.

mod keys;
pub mod uxc_adapter;

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests;

pub use keys::{
    classify_consumption_declaration, derive_exclusive_provider_id, derive_trusted_provider_id,
    encode_key_segment, installation_compatibility_digest, is_known_exclusive_provider,
    is_known_exclusive_source, validate_and_derive_source, validate_identity_segment,
    validate_intake_arguments, validate_resolve_params, ConsumptionPath, ExclusiveHostKey,
    StreamKey, ValidatedExclusiveSource,
};

use super::exclusive_lease::{
    ExclusiveCollectLeaseGuard, ExclusiveCollectorCoordinator, ExclusiveLeaseError,
};
use super::PollConflictBackoff;
use async_trait::async_trait;
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex as StdMutex,
    },
    time::Duration,
};
use thiserror::Error;
use tokio::{sync::Mutex as AsyncMutex, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use uxc_mcp::{
    CollectEventsParams, CollectEventsResult, EventRecoveryMode, ResolveEventParams,
    ResolveEventResult, RoutePredicate,
};

/// Allowlisted v1 structured remote error codes from the RFC.
pub const ALLOWED_STRUCTURED_ERROR_CODES: &[&str] = &[
    "GET_UPDATES_CONFLICT",
    "AUTHENTICATION_FAILED",
    "PERMISSION_DENIED",
    "INVALID_ARGUMENTS",
    "INVALID_CURSOR",
    "CURSOR_EXPIRED",
    "UNSUPPORTED_CONTRACT_VERSION",
    "IDENTITY_UNAVAILABLE",
    "UPSTREAM_UNAVAILABLE",
    "RATE_LIMITED",
];

const DEFAULT_MAX_EVENTS_PER_BATCH: u64 = 100;
const DEFAULT_MAX_BURST_PAGES: usize = 8;
const DEFAULT_INITIAL_RETRY_BACKOFF: Duration = Duration::from_secs(1);
const DEFAULT_MAX_RETRY_BACKOFF: Duration = Duration::from_secs(60);
const DEFAULT_BACKPRESSURE_BACKOFF: Duration = Duration::from_secs(1);
const DEFAULT_STOP_CONFIRM_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_RECENT_DIAGNOSTICS: usize = 256;

/// Runtime tuning parameters for [`ExclusiveSourceHostManager`].
#[derive(Debug, Clone)]
pub struct SourceHostConfig {
    pub max_events_per_batch: u64,
    pub max_age_ms: Option<u64>,
    pub max_burst_pages: usize,
    pub initial_retry_backoff: Duration,
    pub max_retry_backoff: Duration,
    pub backpressure_backoff: Duration,
    pub stop_confirm_timeout: Duration,
    /// Minimum floor (ms) used for `GET_UPDATES_CONFLICT` jittered backoff.
    pub conflict_min_backoff_ms: u64,
}

impl Default for SourceHostConfig {
    fn default() -> Self {
        Self {
            max_events_per_batch: DEFAULT_MAX_EVENTS_PER_BATCH,
            max_age_ms: None,
            max_burst_pages: DEFAULT_MAX_BURST_PAGES,
            initial_retry_backoff: DEFAULT_INITIAL_RETRY_BACKOFF,
            max_retry_backoff: DEFAULT_MAX_RETRY_BACKOFF,
            backpressure_backoff: DEFAULT_BACKPRESSURE_BACKOFF,
            stop_confirm_timeout: DEFAULT_STOP_CONFIRM_TIMEOUT,
            conflict_min_backoff_ms: 1_000,
        }
    }
}

/// Sanitized, secret-free errors surfaced by [`ExclusiveSourceHostManager`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SourceHostError {
    #[error("subscription authorization denied: {reason}")]
    AuthorizationDenied { reason: &'static str },
    #[error("subscription authorization check unavailable")]
    AuthorizationUnavailable,
    #[error("known exclusive source '{event_name}' is missing _meta['io.holon.consumption']")]
    MissingConsumptionDeclaration { event_name: String },
    #[error("unsupported exclusive event contract version: {version}")]
    UnsupportedContractVersion { version: i64 },
    #[error("invalid consumption declaration: {0}")]
    InvalidConsumptionDeclaration(&'static str),
    #[error("event '{event_name}' is not declared as an exclusive single-consumer source")]
    NotExclusiveSource { event_name: String },
    #[error("event descriptor '{event_name}' was not advertised by the plugin")]
    DescriptorNotFound { event_name: String },
    #[error("unsupported exclusive source capability: {0}")]
    UnsupportedCapability(&'static str),
    #[error("invalid events/resolve request: {0}")]
    InvalidResolveRequest(&'static str),
    #[error("invalid verified upstream identity field '{field}'")]
    InvalidVerifiedIdentity { field: &'static str },
    #[error("invalid stream intakeArguments: {detail}")]
    InvalidIntakeArguments { detail: &'static str },
    #[error("verified upstream identity unavailable ({code})")]
    IdentityUnavailable { code: &'static str },
    #[error("events/resolve failed ({code})")]
    ResolveFailed {
        code: &'static str,
        json_rpc_code: Option<i64>,
    },
    #[error("exclusive source conflict: {reason}")]
    SourceConflict { reason: &'static str },
    #[error("stale binding generation: existing={existing}, supplied={supplied}")]
    StaleBindingGeneration { existing: u64, supplied: u64 },
    #[error("failed to confirm prior source host stop before replacement")]
    StopConfirmationFailed,
    #[error("progress store error: {0}")]
    ProgressStore(#[from] StreamProgressError),
    #[error("source host '{host_key}' is not active")]
    HostNotFound { host_key: String },
    #[error("operation cancelled")]
    Cancelled,
    #[error("source host manager is shutting down")]
    ShuttingDown,
}

impl SourceHostError {
    /// Stable, secret-free diagnostic code suitable for operator diagnostics.
    pub fn diagnostic_code(&self) -> &'static str {
        match self {
            Self::AuthorizationDenied { .. } => "authorization_denied",
            Self::AuthorizationUnavailable => "authorization_unavailable",
            Self::MissingConsumptionDeclaration { .. } => "missing_consumption_declaration",
            Self::UnsupportedContractVersion { .. } => "unsupported_contract_version",
            Self::InvalidConsumptionDeclaration(_) => "invalid_consumption_declaration",
            Self::NotExclusiveSource { .. } => "not_exclusive_source",
            Self::DescriptorNotFound { .. } => "descriptor_not_found",
            Self::UnsupportedCapability(_) => "unsupported_capability",
            Self::InvalidResolveRequest(_) => "invalid_resolve_request",
            Self::InvalidVerifiedIdentity { .. } => "invalid_verified_identity",
            Self::InvalidIntakeArguments { .. } => "invalid_intake_arguments",
            Self::IdentityUnavailable { .. } => "identity_unavailable",
            Self::ResolveFailed { .. } => "resolve_failed",
            Self::SourceConflict { .. } => "source_conflict",
            Self::StaleBindingGeneration { .. } => "stale_binding_generation",
            Self::StopConfirmationFailed => "stop_confirmation_failed",
            Self::ProgressStore(_) => "progress_store_error",
            Self::HostNotFound { .. } => "host_not_found",
            Self::Cancelled => "cancelled",
            Self::ShuttingDown => "shutting_down",
        }
    }
}

/// Sanitized error returned by [`ExclusiveSourceConnection::collect`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SourceCollectError {
    #[error("upstream conflict (GET_UPDATES_CONFLICT)")]
    Conflict {
        retry_after_ms: Option<u64>,
        json_rpc_code: Option<i64>,
    },
    #[error("retryable collect error ({code})")]
    Retryable {
        code: &'static str,
        retry_after_ms: Option<u64>,
        json_rpc_code: Option<i64>,
    },
    #[error("non-retryable collect error ({code})")]
    NonRetryable {
        code: &'static str,
        json_rpc_code: Option<i64>,
    },
    #[error("collect cancelled")]
    Cancelled,
    #[error("connection already stopped")]
    Stopped,
}

/// Error returned when a plugin connection fails to confirm termination.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("source stop failed: {reason}")]
pub struct SourceStopError {
    pub reason: &'static str,
}

impl SourceStopError {
    pub fn new(reason: &'static str) -> Self {
        Self { reason }
    }
}

/// Input to side-effect-free [`ExclusiveSourceConnector::resolve`].
#[derive(Debug, Clone)]
pub struct ResolveSubscriptionRequest {
    /// Connector alias used solely to locate local transport/credentials.
    /// Never forwarded in `events/resolve` parameters or host/stream keys.
    pub connector_id: String,
    pub trusted_provider_id: String,
    pub event_name: String,
    pub arguments: Map<String, Value>,
    pub installation_scope: Map<String, Value>,
    pub known_exclusive_source: bool,
}

/// Output of side-effect-free [`ExclusiveSourceConnector::resolve`].
#[derive(Debug, Clone)]
pub struct ResolvedSourceSubscription {
    /// Recovery mode declared on `EventDescriptor._meta["io.holon.consumption"]`,
    /// when discovered alongside resolve.
    pub declared_recovery: Option<EventRecoveryMode>,
    pub resolved: ResolveEventResult,
}

/// Connection specification passed to [`ExclusiveSourceConnector::open_connection`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceHostConnectionSpec {
    pub exclusive_host_key: ExclusiveHostKey,
    pub trusted_provider_id: String,
    /// Connector alias providing transport & credentials for this host incarnation.
    pub connector_id: String,
    pub installation_compatibility: String,
}

/// Plugin-owned exclusive source connection.
///
/// The plugin owns the underlying upstream connection and reconnection mechanics;
/// Holon owns the exclusive lease, per-stream intake loops, generation fencing,
/// and confirmed stop-before-replace.
#[async_trait]
pub trait ExclusiveSourceConnection: Send + Sync {
    async fn collect(
        &self,
        params: CollectEventsParams,
        cancel: CancellationToken,
    ) -> Result<CollectEventsResult, SourceCollectError>;

    /// Stop and confirm termination of the upstream consumer connection.
    /// Returning `Err` or timing out leaves stop unconfirmed so the host
    /// manager will refuse to open a concurrent replacement.
    async fn stop(&self) -> Result<(), SourceStopError>;
}

/// Factory for side-effect-free resolution and plugin-owned exclusive connections.
#[async_trait]
pub trait ExclusiveSourceConnector: Send + Sync {
    /// Perform side-effect-free discovery + `events/resolve`.
    /// Must NOT start any upstream event consumption or live receivers.
    async fn resolve(
        &self,
        request: &ResolveSubscriptionRequest,
    ) -> Result<ResolvedSourceSubscription, SourceHostError>;

    /// Open the plugin-owned connection for an acquired Source Host lease.
    async fn open_connection(
        &self,
        spec: &SourceHostConnectionSpec,
    ) -> Result<Arc<dyn ExclusiveSourceConnection>, SourceHostError>;
}

/// Authorization decision checked before resolution and lease attachment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthorizationDecision {
    Authorized {
        /// Secret-free digest of this subscription's grant scope.
        grant_digest: String,
    },
    Denied {
        reason: &'static str,
    },
    Unavailable,
}

/// Per-subscription authorization gate. Shared Source Hosts NEVER merge agent
/// grants across subscriptions.
#[async_trait]
pub trait SubscriptionAuthorizer: Send + Sync {
    async fn check_authorization(
        &self,
        binding_id: &str,
        owner_agent_id: &str,
        connector_id: &str,
        event_name: &str,
        delivery_mode: &str,
    ) -> AuthorizationDecision;
}

/// Permissive authorizer for unit tests that focus on lease mechanics.
#[derive(Debug, Default)]
pub struct AllowAllAuthorizer;

#[async_trait]
impl SubscriptionAuthorizer for AllowAllAuthorizer {
    async fn check_authorization(
        &self,
        _binding_id: &str,
        owner_agent_id: &str,
        connector_id: &str,
        event_name: &str,
        delivery_mode: &str,
    ) -> AuthorizationDecision {
        AuthorizationDecision::Authorized {
            grant_digest: format!("{owner_agent_id}:{connector_id}:{event_name}:{delivery_mode}"),
        }
    }
}

/// Stream specification passed to [`StreamProgressStore::acquire_stream_lease`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamLeaseSpec {
    pub stream_key: StreamKey,
    pub exclusive_host_key: ExclusiveHostKey,
    pub trusted_provider_id: String,
    pub recovery_mode: EventRecoveryMode,
    pub intake_scope_digest: String,
}

/// Durable lease fence and committed cursor snapshot for one independent stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamLeaseState {
    pub stream_key: StreamKey,
    pub exclusive_host_key: ExclusiveHostKey,
    pub trusted_provider_id: String,
    pub recovery_mode: EventRecoveryMode,
    pub intake_scope_digest: String,
    pub stream_generation: u64,
    pub lease_token: String,
    pub committed_cursor: Option<String>,
}

/// Exact wire cursor transition preserved for atomic batch commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamCursorTransition {
    /// Wire `""`: leave existing `committed_cursor` unchanged.
    Unchanged,
    /// Wire `null` or omitted: clear `committed_cursor` to `None`.
    Clear,
    /// Wire non-empty string: replace `committed_cursor`.
    Set(String),
}

impl StreamCursorTransition {
    pub fn from_wire(cursor: Option<String>) -> Self {
        match cursor {
            Some(value) if value.is_empty() => Self::Unchanged,
            None => Self::Clear,
            Some(value) => Self::Set(value),
        }
    }
}

/// Frozen snapshot of one active subscription captured at a batch cut point.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveSubscriptionSnapshot {
    pub binding_id: String,
    pub binding_generation: u64,
    pub owner_agent_id: String,
    pub connector_id: String,
    pub event_name: String,
    pub delivery_mode: String,
    pub grant_digest: String,
    pub route: RoutePredicate,
}

/// One collected batch submitted to [`StreamProgressStore::commit_batch`].
#[derive(Debug, Clone)]
pub struct StreamBatchCommitRequest {
    pub stream_key: StreamKey,
    pub stream_generation: u64,
    pub lease_token: String,
    /// Cursor sent on `events/collect` for this batch.
    pub request_cursor: Option<String>,
    /// Active subscriptions frozen at the batch cut point.
    pub participants: Vec<ActiveSubscriptionSnapshot>,
    pub batch: CollectEventsResult,
    pub cursor_transition: StreamCursorTransition,
}

/// Outcome of [`StreamProgressStore::commit_batch`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamCommitOutcome {
    /// Batch committed durably; `committed_cursor` becomes the next collect cursor.
    Committed { committed_cursor: Option<String> },
    /// Offset stream hit staging capacity backpressure; `committed_cursor` did
    /// NOT advance and the loop should pause before retrying the same cursor.
    BackpressurePause { retry_after: Option<Duration> },
    /// All frozen batch participants changed generation or left while the batch
    /// was in flight; `committed_cursor` did NOT advance and the loop should
    /// re-snapshot active subscribers without halting or marking a fault.
    RetryParticipantsChanged { retry_after: Option<Duration> },
}

/// Errors returned by [`StreamProgressStore`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StreamProgressError {
    #[error("stream metadata conflict: {0}")]
    Conflict(String),
    #[error("stale stream generation: expected {expected}, supplied {supplied}")]
    StaleGeneration { expected: u64, supplied: u64 },
    #[error("stale stream lease token")]
    StaleLeaseToken,
    #[error("transient progress store failure: {0}")]
    Transient(String),
    #[error("fatal progress store failure: {0}")]
    Fatal(String),
}

/// Injectable progress read/commit store for exclusive streams.
///
/// Implementations (such as `holon-inbox` in `#5476` or in-memory test doubles
/// in `#5475`) own durable cursor persistence and `(stream_generation, lease_token)`
/// fencing so failed commits never prematurely advance upstream confirmation.
#[async_trait]
pub trait StreamProgressStore: Send + Sync {
    /// Create or re-acquire a stream lease, incrementing `stream_generation`
    /// (`g -> g + 1`) and rotating `lease_token`, while returning the last
    /// durably committed cursor.
    async fn acquire_stream_lease(
        &self,
        spec: &StreamLeaseSpec,
    ) -> Result<StreamLeaseState, StreamProgressError>;

    /// Fence an active stream generation (e.g., when stop confirmation fails)
    /// so late batches from `expected_generation` are rejected immediately.
    async fn fence_stream(
        &self,
        stream_key: &StreamKey,
        expected_generation: u64,
    ) -> Result<u64, StreamProgressError>;

    /// Read the current durably committed cursor without bumping generation.
    async fn read_committed_cursor(
        &self,
        stream_key: &StreamKey,
    ) -> Result<Option<String>, StreamProgressError>;

    /// Atomically commit a collected batch and apply `cursor_transition` under
    /// `(stream_generation, lease_token)` fencing.
    async fn commit_batch(
        &self,
        request: StreamBatchCommitRequest,
    ) -> Result<StreamCommitOutcome, StreamProgressError>;
}

/// Request to attach one active subscription to an exclusive Source Host.
#[derive(Debug, Clone)]
pub struct AttachSubscriptionRequest {
    pub binding_id: String,
    pub binding_generation: u64,
    pub owner_agent_id: String,
    pub connector_id: String,
    pub trusted_provider_id: String,
    pub event_name: String,
    pub delivery_mode: String,
    pub arguments: Map<String, Value>,
    pub installation_scope: Map<String, Value>,
    /// Compatibility digest of transport endpoint/binary and installation scope
    /// (excluding connector alias and credential profile names).
    pub installation_compatibility: String,
    pub known_exclusive_source: bool,
    pub min_poll_interval_ms: u64,
}

/// Outcome of a successful [`ExclusiveSourceHostManager::attach_subscription`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachOutcome {
    pub exclusive_host_key: ExclusiveHostKey,
    pub stream_key: StreamKey,
    pub stream_generation: u64,
    pub reused_host: bool,
    pub reused_stream: bool,
    pub active_stream_subscribers: usize,
}

/// Outcome of detaching/pausing/removing one subscription.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetachOutcome {
    pub detached: bool,
    pub exclusive_host_key: Option<ExclusiveHostKey>,
    pub stream_key: Option<StreamKey>,
    pub stream_stopped: bool,
    pub host_released: bool,
    pub stop_unconfirmed: bool,
}

/// Summary of daemon startup recovery across persisted active subscriptions.
#[derive(Debug, Clone, Default)]
pub struct RecoveryReport {
    pub attached: Vec<(String, AttachOutcome)>,
    pub failed: Vec<(String, SourceHostError)>,
}

/// Summary of connector hot-reload / reconfiguration handling.
#[derive(Debug, Clone, Default)]
pub struct ConnectorReloadReport {
    pub detached_bindings: Vec<String>,
    pub replaced_hosts: Vec<ExclusiveHostKey>,
    pub attached: Vec<(String, AttachOutcome)>,
    pub failed: Vec<(String, SourceHostError)>,
}

/// Lifecycle state of one host slot in diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostLifecycleState {
    Active,
    StopUnconfirmed,
}

/// Sanitized stream diagnostics (no secrets, raw errors, or other agents' data).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamDiagnosticsSnapshot {
    pub stream_key: StreamKey,
    pub stream_id: String,
    pub recovery_mode: EventRecoveryMode,
    pub stream_generation: u64,
    pub active_subscribers: usize,
    pub committed_batches: u64,
    pub commit_failures: u64,
    pub conflict_count: u64,
    pub backpressure_pauses: u64,
    pub discarded_late_batches: u64,
    pub fenced_batches: u64,
    pub backoff_active: bool,
    pub halted: bool,
    pub last_error_code: Option<&'static str>,
}

/// Sanitized host diagnostics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostDiagnosticsSnapshot {
    pub exclusive_host_key: ExclusiveHostKey,
    pub trusted_provider_id: String,
    pub state: HostLifecycleState,
    pub connection_connector_id: String,
    /// True when stop confirmation failed and fencing the prior generation in
    /// [`StreamProgressStore`] also reported an error.
    pub fence_failed: bool,
    pub streams: Vec<StreamDiagnosticsSnapshot>,
}

/// Sanitized record of a rejected subscription resolution/attachment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingDiagnosticRecord {
    pub binding_id: String,
    pub error_code: &'static str,
}

/// Full sanitized diagnostics snapshot of [`ExclusiveSourceHostManager`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceHostDiagnosticsSnapshot {
    pub hosts: Vec<HostDiagnosticsSnapshot>,
    pub recent_binding_errors: Vec<BindingDiagnosticRecord>,
}

#[derive(Debug, Default)]
struct StreamDiagnostics {
    committed_batches: u64,
    commit_failures: u64,
    conflict_count: u64,
    backpressure_pauses: u64,
    discarded_late_batches: u64,
    fenced_batches: u64,
    backoff_active: bool,
    halted: bool,
    last_error_code: Option<&'static str>,
}

#[derive(Debug, Clone)]
struct ActiveSubscription {
    binding_id: String,
    binding_generation: u64,
    owner_agent_id: String,
    connector_id: String,
    event_name: String,
    delivery_mode: String,
    grant_digest: String,
    route: RoutePredicate,
    installation_compatibility: String,
    min_poll_interval_ms: u64,
}

impl ActiveSubscription {
    fn snapshot(&self) -> ActiveSubscriptionSnapshot {
        ActiveSubscriptionSnapshot {
            binding_id: self.binding_id.clone(),
            binding_generation: self.binding_generation,
            owner_agent_id: self.owner_agent_id.clone(),
            connector_id: self.connector_id.clone(),
            event_name: self.event_name.clone(),
            delivery_mode: self.delivery_mode.clone(),
            grant_digest: self.grant_digest.clone(),
            route: self.route.clone(),
        }
    }
}

struct ActiveStream {
    stream_key: StreamKey,
    stream_id: String,
    recovery_mode: EventRecoveryMode,
    intake_scope_digest: String,
    intake_arguments: Map<String, Value>,
    canonical_intake_arguments: String,
    min_poll_interval_ms: u64,
    stream_generation: u64,
    lease_token: String,
    subscribers: Arc<StdMutex<BTreeMap<String, ActiveSubscription>>>,
    loop_cancel: CancellationToken,
    loop_handle: JoinHandle<()>,
    diagnostics: Arc<StdMutex<StreamDiagnostics>>,
}

struct ActiveSourceHost {
    exclusive_host_key: ExclusiveHostKey,
    trusted_provider_id: String,
    /// Connector alias used to open `connection`; used only for hot-reload handover,
    /// never as lease identity.
    connection_connector_id: String,
    installation_compatibility: String,
    connection: Arc<dyn ExclusiveSourceConnection>,
    streams: HashMap<StreamKey, ActiveStream>,
    collect_lease: ExclusiveCollectLeaseGuard,
}

struct UnconfirmedHostStop {
    exclusive_host_key: ExclusiveHostKey,
    trusted_provider_id: String,
    connection_connector_id: String,
    lease_generation: u64,
    /// True once `connection.stop()` has returned `Ok(())` (so recovery only
    /// needs any remaining `pending_loops` to exit).
    connection_stop_confirmed: bool,
    /// Retained connection handle so `reconcile_unconfirmed_stop` can retry
    /// `connection.stop()` after a transient stop error instead of staying
    /// permanently wedged until daemon restart.
    connection: Option<Arc<dyn ExclusiveSourceConnection>>,
    /// Background stop confirmation task when stop timed out or was cancelled
    /// mid-await.
    pending_stop: Option<JoinHandle<Result<(), SourceStopError>>>,
    /// Stream loop handles that did not exit before `stop_confirm_timeout`,
    /// retained so `reconcile_unconfirmed_stop` can observe their exit and
    /// recover once all loops and connection stop complete.
    pending_loops: Vec<JoinHandle<()>>,
    /// Whether fencing the prior stream generation(s) in `StreamProgressStore` failed.
    fence_failed: bool,
}

/// Cancel/panic guard for `HostSlot` open and teardown transitions.
/// Ensures that if an async transition is cancelled or unwinds before either
/// installing `HostSlot::Active` or handing off to `stop_connection_in_slot`,
/// every remaining stream loop is cancelled, any opened connection is stopped
/// in the background, and `StopUnconfirmed` is reconciled once all loops and
/// the connection confirm exit.
struct CancelOpenLeaseGuard {
    coordinator: ExclusiveCollectorCoordinator,
    host_key: ExclusiveHostKey,
    lease_generation: u64,
    lease: Option<ExclusiveCollectLeaseGuard>,
    open_task: Option<JoinHandle<Result<Arc<dyn ExclusiveSourceConnection>, SourceHostError>>>,
    opened_conn: Option<Arc<dyn ExclusiveSourceConnection>>,
    streams: HashMap<StreamKey, ActiveStream>,
    pending_loops: Vec<JoinHandle<()>>,
}

impl CancelOpenLeaseGuard {
    fn new(
        coordinator: ExclusiveCollectorCoordinator,
        host_key: ExclusiveHostKey,
        lease: ExclusiveCollectLeaseGuard,
    ) -> Self {
        let lease_generation = lease.generation();
        Self {
            coordinator,
            host_key,
            lease_generation,
            lease: Some(lease),
            open_task: None,
            opened_conn: None,
            streams: HashMap::new(),
            pending_loops: Vec::new(),
        }
    }

    fn for_teardown(
        coordinator: ExclusiveCollectorCoordinator,
        host_key: ExclusiveHostKey,
        lease: ExclusiveCollectLeaseGuard,
        connection: Arc<dyn ExclusiveSourceConnection>,
        streams: HashMap<StreamKey, ActiveStream>,
    ) -> Self {
        let lease_generation = lease.generation();
        Self {
            coordinator,
            host_key,
            lease_generation,
            lease: Some(lease),
            open_task: None,
            opened_conn: Some(connection),
            streams,
            pending_loops: Vec::new(),
        }
    }

    fn disarm(mut self) -> ExclusiveCollectLeaseGuard {
        self.open_task = None;
        self.opened_conn = None;
        self.streams.clear();
        self.pending_loops.clear();
        self.lease.take().expect("lease not yet disarmed")
    }

    fn disarm_with_streams(
        mut self,
    ) -> (ExclusiveCollectLeaseGuard, HashMap<StreamKey, ActiveStream>) {
        self.open_task = None;
        self.opened_conn = None;
        self.pending_loops.clear();
        let streams = std::mem::take(&mut self.streams);
        let lease = self.lease.take().expect("lease not yet disarmed");
        (lease, streams)
    }

    fn disarm_for_stop(
        mut self,
    ) -> (
        ExclusiveCollectLeaseGuard,
        Arc<dyn ExclusiveSourceConnection>,
        Vec<JoinHandle<()>>,
    ) {
        self.open_task = None;
        self.streams.clear();
        let conn = self.opened_conn.take().expect("connection present");
        let pending_loops = std::mem::take(&mut self.pending_loops);
        let lease = self.lease.take().expect("lease not yet disarmed");
        (lease, conn, pending_loops)
    }
}

impl Drop for CancelOpenLeaseGuard {
    fn drop(&mut self) {
        let Some(lease) = self.lease.take() else {
            return;
        };
        let mut loop_handles = std::mem::take(&mut self.pending_loops);
        for (_, stream) in self.streams.drain() {
            stream.loop_cancel.cancel();
            loop_handles.push(stream.loop_handle);
        }
        // Mark StopUnconfirmed immediately (fail-closed) while background task
        // stops any opened connection and awaits all loops before reconciling.
        lease.mark_stop_unconfirmed();
        let coordinator = self.coordinator.clone();
        let host_key = self.host_key.clone();
        let lease_generation = self.lease_generation;
        let open_task = self.open_task.take();
        let opened_conn = self.opened_conn.take();
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::spawn(async move {
                let conn_to_stop = if let Some(conn) = opened_conn {
                    Some(conn)
                } else if let Some(task) = open_task {
                    match task.await {
                        Ok(Ok(conn)) => Some(conn),
                        _ => None,
                    }
                } else {
                    None
                };
                let stop_ok = match conn_to_stop {
                    Some(conn) => conn.stop().await.is_ok(),
                    None => true,
                };
                for handle in loop_handles {
                    let _ = handle.await;
                }
                if stop_ok {
                    let _ = coordinator.confirm_unconfirmed_stop(&host_key, lease_generation);
                }
            });
        } else {
            tracing::warn!(
                host_key = %host_key,
                lease_generation,
                "CancelOpenLeaseGuard dropped outside a tokio runtime; slot remains fail-closed StopUnconfirmed"
            );
        }
    }
}

enum HostSlot {
    Empty,
    Active(ActiveSourceHost),
    StopUnconfirmed(UnconfirmedHostStop),
}

#[derive(Debug, Clone)]
struct BindingLocation {
    host_key: ExclusiveHostKey,
    binding_generation: u64,
}

/// Daemon-local manager enforcing a single active consumer per verified
/// upstream Source Host (`ExclusiveHostKey`) across concurrent subscriptions,
/// aliases, descriptors, owner exits, hot reloads, and daemon restarts.
pub struct ExclusiveSourceHostManager {
    connector: Arc<dyn ExclusiveSourceConnector>,
    progress_store: Arc<dyn StreamProgressStore>,
    authorizer: Arc<dyn SubscriptionAuthorizer>,
    coordinator: ExclusiveCollectorCoordinator,
    config: SourceHostConfig,
    shutdown_token: CancellationToken,
    /// Per-`binding_id` serialization locks. Always acquired BEFORE any per-host
    /// lock in `hosts` to preserve a strict lock order (`binding_locks -> hosts`).
    binding_locks: StdMutex<HashMap<String, Arc<AsyncMutex<()>>>>,
    hosts: StdMutex<HashMap<ExclusiveHostKey, Arc<AsyncMutex<HostSlot>>>>,
    binding_index: StdMutex<HashMap<String, BindingLocation>>,
    recent_errors: StdMutex<Vec<BindingDiagnosticRecord>>,
    jitter_seed: AtomicU64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GenerationFence {
    Exact(u64),
    AtMost(u64),
}

impl GenerationFence {
    fn matches(self, generation: u64) -> bool {
        match self {
            Self::Exact(expected) => generation == expected,
            Self::AtMost(max_generation) => generation <= max_generation,
        }
    }
}

impl ExclusiveSourceHostManager {
    pub fn new(
        connector: Arc<dyn ExclusiveSourceConnector>,
        progress_store: Arc<dyn StreamProgressStore>,
        authorizer: Arc<dyn SubscriptionAuthorizer>,
        config: SourceHostConfig,
    ) -> Self {
        Self::with_coordinator(
            connector,
            progress_store,
            authorizer,
            ExclusiveCollectorCoordinator::new(),
            config,
        )
    }

    pub fn with_coordinator(
        connector: Arc<dyn ExclusiveSourceConnector>,
        progress_store: Arc<dyn StreamProgressStore>,
        authorizer: Arc<dyn SubscriptionAuthorizer>,
        coordinator: ExclusiveCollectorCoordinator,
        config: SourceHostConfig,
    ) -> Self {
        Self {
            connector,
            progress_store,
            authorizer,
            coordinator,
            config,
            shutdown_token: CancellationToken::new(),
            binding_locks: StdMutex::new(HashMap::new()),
            hosts: StdMutex::new(HashMap::new()),
            binding_index: StdMutex::new(HashMap::new()),
            recent_errors: StdMutex::new(Vec::new()),
            jitter_seed: AtomicU64::new(0x9e37_79b9_7f4a_7c15),
        }
    }

    /// Return true when `binding_id` is currently attached to a live legacy
    /// Collect Source Host stream.
    pub fn has_attached_binding(&self, binding_id: &str) -> bool {
        self.binding_index.lock().unwrap().contains_key(binding_id)
    }

    /// Return any connector IDs (other than `exclude_connector_id`) currently
    /// attached on `host_key` in this legacy Source Host manager.
    pub async fn peer_connectors_for_host_key(
        &self,
        host_key: &ExclusiveHostKey,
        exclude_connector_id: &str,
    ) -> Vec<String> {
        let Some(host_arc) = self.get_host_slot(host_key) else {
            return Vec::new();
        };
        let slot = host_arc.lock().await;
        let HostSlot::Active(host) = &*slot else {
            return Vec::new();
        };
        let mut peers = std::collections::BTreeSet::new();
        for stream in host.streams.values() {
            let subs = stream.subscribers.lock().unwrap();
            for sub in subs.values() {
                if sub.connector_id != exclude_connector_id {
                    peers.insert(sub.connector_id.clone());
                }
            }
        }
        peers.into_iter().collect()
    }

    /// Non-destructively reconcile any previously unconfirmed legacy Collect
    /// stop on `host_key` without disturbing an active host slot.
    pub async fn reconcile_host_stop(&self, host_key: &ExclusiveHostKey) {
        let Some(host_arc) = self.get_host_slot(host_key) else {
            return;
        };
        let mut slot = host_arc.lock().await;
        self.reconcile_unconfirmed_stop(&mut slot).await;
        if matches!(*slot, HostSlot::Empty) {
            drop(slot);
            self.prune_if_unused(host_key, &host_arc);
        }
    }

    /// Explicitly stop and confirm exit of an active legacy Collect Source Host
    /// (for example during an isolated Collect -> Push migration), releasing
    /// the shared exclusive lease only when stop is confirmed.
    pub async fn stop_host_confirmed(
        &self,
        host_key: &ExclusiveHostKey,
    ) -> Result<bool, SourceHostError> {
        let Some(host_arc) = self.get_host_slot(host_key) else {
            return if self.coordinator.is_stop_unconfirmed(host_key) {
                Err(SourceHostError::StopConfirmationFailed)
            } else {
                Ok(false)
            };
        };
        let mut slot = host_arc.lock().await;
        self.reconcile_unconfirmed_stop(&mut slot).await;
        let previous = std::mem::replace(&mut *slot, HostSlot::Empty);
        match previous {
            HostSlot::Empty => {
                drop(slot);
                self.prune_if_unused(host_key, &host_arc);
                if self.coordinator.is_stop_unconfirmed(host_key) {
                    Err(SourceHostError::StopConfirmationFailed)
                } else {
                    Ok(false)
                }
            }
            HostSlot::StopUnconfirmed(unconfirmed) => {
                *slot = HostSlot::StopUnconfirmed(unconfirmed);
                Err(SourceHostError::StopConfirmationFailed)
            }
            HostSlot::Active(host) => {
                let lease_generation = host.collect_lease.generation();
                let binding_ids = host.all_binding_ids();
                {
                    let mut index = self.binding_index.lock().unwrap();
                    for id in binding_ids {
                        index.remove(&id);
                    }
                }
                let exclusive_host_key = host.exclusive_host_key;
                let trusted_provider_id = host.trusted_provider_id;
                let connection_connector_id = host.connection_connector_id;
                let mut stop_guard = CancelOpenLeaseGuard::for_teardown(
                    self.coordinator.clone(),
                    exclusive_host_key.clone(),
                    host.collect_lease,
                    host.connection,
                    host.streams,
                );
                let mut fence_failed = false;
                let stream_keys: Vec<StreamKey> = stop_guard.streams.keys().cloned().collect();
                for sk in stream_keys {
                    if let Some(stream) = stop_guard.streams.remove(&sk) {
                        let res = self.stop_stream_loop(stream).await;
                        if let Some(loop_handle) = res.pending_loop {
                            stop_guard.pending_loops.push(loop_handle);
                        }
                        if res.fence_failed {
                            fence_failed = true;
                        }
                    }
                }
                let (collect_lease, connection, pending_loops) = stop_guard.disarm_for_stop();
                let confirmed = self
                    .stop_connection_in_slot(
                        &mut slot,
                        connection,
                        exclusive_host_key,
                        trusted_provider_id,
                        connection_connector_id,
                        lease_generation,
                        pending_loops,
                        fence_failed,
                    )
                    .await;
                if !confirmed {
                    collect_lease.mark_stop_unconfirmed();
                    return Err(SourceHostError::StopConfirmationFailed);
                }
                collect_lease.release_confirmed();
                drop(slot);
                self.prune_if_unused(host_key, &host_arc);
                Ok(true)
            }
        }
    }

    /// Resolve a subscription side-effect-free, validate its exclusive contract
    /// & verified upstream identity, acquire/share the daemon-local Source Host
    /// lease serially per `ExclusiveHostKey`, and attach the subscription.
    pub async fn attach_subscription(
        &self,
        request: AttachSubscriptionRequest,
        cancel: CancellationToken,
    ) -> Result<AttachOutcome, SourceHostError> {
        let outcome = self
            .attach_subscription_inner(request.clone(), cancel)
            .await;
        if let Err(err) = &outcome {
            self.record_binding_error(&request.binding_id, err.diagnostic_code());
        }
        outcome
    }

    async fn attach_subscription_inner(
        &self,
        request: AttachSubscriptionRequest,
        cancel: CancellationToken,
    ) -> Result<AttachOutcome, SourceHostError> {
        if self.shutdown_token.is_cancelled() {
            return Err(SourceHostError::ShuttingDown);
        }
        if cancel.is_cancelled() {
            return Err(SourceHostError::Cancelled);
        }

        // 1. Check per-subscription authorization BEFORE any plugin RPC.
        let _ = self.check_subscription_authorization(&request).await?;

        // 2. Validate events/resolve request hygiene before crossing transport.
        let mut resolve_params = ResolveEventParams::new(request.event_name.clone());
        resolve_params.arguments = request.arguments.clone();
        if !request.installation_scope.is_empty() {
            resolve_params.installation_scope = Some(request.installation_scope.clone());
        }
        validate_resolve_params(&resolve_params)?;

        // 3. Side-effect-free identity & route resolution (runs outside per-host lock
        //    so independent sources resolve concurrently without blocking each other).
        let resolve_req = ResolveSubscriptionRequest {
            connector_id: request.connector_id.clone(),
            trusted_provider_id: request.trusted_provider_id.clone(),
            event_name: request.event_name.clone(),
            arguments: request.arguments.clone(),
            installation_scope: request.installation_scope.clone(),
            known_exclusive_source: request.known_exclusive_source,
        };
        let resolved_sub = tokio::select! {
            biased;
            _ = self.shutdown_token.cancelled() => return Err(SourceHostError::ShuttingDown),
            _ = cancel.cancelled() => return Err(SourceHostError::Cancelled),
            res = self.connector.resolve(&resolve_req) => res?,
        };

        // 4. Validate verified upstream identity, recovery mode, intakeArguments,
        //    and derive deterministic ExclusiveHostKey + StreamKey.
        let validated = validate_and_derive_source(
            &request.trusted_provider_id,
            resolved_sub.declared_recovery,
            &resolved_sub.resolved,
        )?;
        let compiled_route = resolved_sub.resolved.route;

        if self.shutdown_token.is_cancelled() {
            return Err(SourceHostError::ShuttingDown);
        }
        if cancel.is_cancelled() {
            return Err(SourceHostError::Cancelled);
        }

        // 5. Serialize all mutations for this `binding_id` (prevents concurrent
        //    cross-host attach races and monotonic binding_generation regressions).
        let binding_arc = self.get_or_create_binding_lock(&request.binding_id);
        let _binding_guard = tokio::select! {
            biased;
            _ = self.shutdown_token.cancelled() => {
                self.prune_binding_lock_if_unused(&request.binding_id, &binding_arc);
                return Err(SourceHostError::ShuttingDown);
            }
            _ = cancel.cancelled() => {
                self.prune_binding_lock_if_unused(&request.binding_id, &binding_arc);
                return Err(SourceHostError::Cancelled);
            }
            guard = binding_arc.lock() => guard,
        };
        let outcome = self
            .attach_with_binding_lock(&request, &validated, compiled_route, &cancel)
            .await;
        drop(_binding_guard);
        self.prune_binding_lock_if_unused(&request.binding_id, &binding_arc);
        outcome
    }

    async fn attach_with_binding_lock(
        &self,
        request: &AttachSubscriptionRequest,
        validated: &ValidatedExclusiveSource,
        compiled_route: RoutePredicate,
        cancel: &CancellationToken,
    ) -> Result<AttachOutcome, SourceHostError> {
        if self.shutdown_token.is_cancelled() {
            return Err(SourceHostError::ShuttingDown);
        }
        if cancel.is_cancelled() {
            return Err(SourceHostError::Cancelled);
        }

        // If this binding_id currently lives on a DIFFERENT host, verify
        // generation monotonicity AND pre-check target host compatibility/auth
        // BEFORE detaching from the old host so a rejected move never drops a
        // healthy existing subscription.
        let existing_loc = self
            .binding_index
            .lock()
            .unwrap()
            .get(&request.binding_id)
            .cloned();
        if let Some(loc) = existing_loc {
            if loc.binding_generation > request.binding_generation {
                return Err(SourceHostError::StaleBindingGeneration {
                    existing: loc.binding_generation,
                    supplied: request.binding_generation,
                });
            }
            if loc.host_key != validated.exclusive_host_key {
                // Pre-check authorization and target host compatibility before detaching old host.
                self.check_subscription_authorization(request).await?;
                if let Some(target_arc) = self.get_host_slot(&validated.exclusive_host_key) {
                    let mut target_slot = tokio::select! {
                        biased;
                        _ = self.shutdown_token.cancelled() => return Err(SourceHostError::ShuttingDown),
                        _ = cancel.cancelled() => return Err(SourceHostError::Cancelled),
                        guard = target_arc.lock() => guard,
                    };
                    self.reconcile_unconfirmed_stop(&mut target_slot).await;
                    validate_target_slot_compatibility(&target_slot, request, validated)?;
                }
                let detach = self
                    .detach_subscription_locked(&request.binding_id, None)
                    .await;
                if detach.stop_unconfirmed {
                    return Err(SourceHostError::StopConfirmationFailed);
                }
            }
        }

        // 6. Acquire the per-ExclusiveHostKey serialized lease lock.
        let host_arc = self.get_or_create_host_slot(&validated.exclusive_host_key);
        let mut slot = tokio::select! {
            biased;
            _ = self.shutdown_token.cancelled() => {
                self.prune_if_unused(&validated.exclusive_host_key, &host_arc);
                return Err(SourceHostError::ShuttingDown);
            }
            _ = cancel.cancelled() => {
                self.prune_if_unused(&validated.exclusive_host_key, &host_arc);
                return Err(SourceHostError::Cancelled);
            }
            guard = host_arc.lock() => guard,
        };

        // Re-check cancellation, shutdown, and authorization under the host lock.
        if self.shutdown_token.is_cancelled() {
            drop(slot);
            self.prune_if_unused(&validated.exclusive_host_key, &host_arc);
            return Err(SourceHostError::ShuttingDown);
        }
        if cancel.is_cancelled() {
            drop(slot);
            self.prune_if_unused(&validated.exclusive_host_key, &host_arc);
            return Err(SourceHostError::Cancelled);
        }
        let grant_digest = match self.check_subscription_authorization(request).await {
            Ok(grant) => grant,
            Err(err) => {
                drop(slot);
                self.prune_if_unused(&validated.exclusive_host_key, &host_arc);
                return Err(err);
            }
        };

        // Re-check if a previous unconfirmed stop has since finished cleanly.
        self.reconcile_unconfirmed_stop(&mut slot).await;

        let new_sub = ActiveSubscription {
            binding_id: request.binding_id.clone(),
            binding_generation: request.binding_generation,
            owner_agent_id: request.owner_agent_id.clone(),
            connector_id: request.connector_id.clone(),
            event_name: request.event_name.clone(),
            delivery_mode: request.delivery_mode.clone(),
            grant_digest,
            route: compiled_route,
            installation_compatibility: request.installation_compatibility.clone(),
            min_poll_interval_ms: request.min_poll_interval_ms.max(10),
        };

        match &mut *slot {
            HostSlot::StopUnconfirmed(_) => Err(SourceHostError::StopConfirmationFailed),
            HostSlot::Active(host) => {
                validate_active_host_compatibility(host, request, validated)?;

                // If binding already exists on this host, check generation/conflict semantics.
                if let Some(existing_stream_key) = host.find_binding_stream(&request.binding_id) {
                    let existing = host.streams.get(&existing_stream_key).and_then(|s| {
                        s.subscribers
                            .lock()
                            .unwrap()
                            .get(&request.binding_id)
                            .cloned()
                    });
                    if let Some(existing) = existing {
                        if existing.binding_generation > new_sub.binding_generation {
                            return Err(SourceHostError::StaleBindingGeneration {
                                existing: existing.binding_generation,
                                supplied: new_sub.binding_generation,
                            });
                        }
                        if existing.binding_generation == new_sub.binding_generation {
                            if existing_stream_key == validated.stream_key
                                && existing.owner_agent_id == new_sub.owner_agent_id
                                && existing.connector_id == new_sub.connector_id
                                && existing.event_name == new_sub.event_name
                                && existing.delivery_mode == new_sub.delivery_mode
                                && existing.route == new_sub.route
                                && existing.grant_digest == new_sub.grant_digest
                            {
                                let stream = host.streams.get(&existing_stream_key).unwrap();
                                let is_live = !stream.loop_handle.is_finished()
                                    && !stream.diagnostics.lock().unwrap().halted;
                                if is_live {
                                    let count = stream.subscribers.lock().unwrap().len();
                                    return Ok(AttachOutcome {
                                        exclusive_host_key: validated.exclusive_host_key.clone(),
                                        stream_key: validated.stream_key.clone(),
                                        stream_generation: stream.stream_generation,
                                        reused_host: true,
                                        reused_stream: true,
                                        active_stream_subscribers: count,
                                    });
                                }
                                // Stream loop already exited/halted: fall through to
                                // dead-stream replacement below instead of reusing it.
                            } else {
                                return Err(SourceHostError::SourceConflict {
                                    reason: "binding conflict at same generation",
                                });
                            }
                        }
                        // Higher generation: remove old subscription entry before attaching.
                        if existing_stream_key != validated.stream_key {
                            if let Some(old_stream) = host.streams.get_mut(&existing_stream_key) {
                                old_stream
                                    .subscribers
                                    .lock()
                                    .unwrap()
                                    .remove(&request.binding_id);
                            }
                            let old_empty = host
                                .streams
                                .get(&existing_stream_key)
                                .is_some_and(|s| s.subscribers.lock().unwrap().is_empty());
                            if old_empty {
                                if let Some(old_stream) = host.streams.remove(&existing_stream_key)
                                {
                                    let stop_res = self.stop_stream_loop(old_stream).await;
                                    if !stop_res.stopped {
                                        self.remove_binding_location_if_host(
                                            &request.binding_id,
                                            &validated.exclusive_host_key,
                                        );
                                        if host.streams.is_empty() {
                                            let HostSlot::Active(old_host) =
                                                std::mem::replace(&mut *slot, HostSlot::Empty)
                                            else {
                                                unreachable!();
                                            };
                                            let lease_generation =
                                                old_host.collect_lease.generation();
                                            let pending_loops =
                                                stop_res.pending_loop.into_iter().collect();
                                            let confirmed = self
                                                .stop_connection_in_slot(
                                                    &mut slot,
                                                    old_host.connection,
                                                    old_host.exclusive_host_key,
                                                    old_host.trusted_provider_id,
                                                    old_host.connection_connector_id,
                                                    lease_generation,
                                                    pending_loops,
                                                    stop_res.fence_failed,
                                                )
                                                .await;
                                            if !confirmed {
                                                old_host.collect_lease.mark_stop_unconfirmed();
                                            } else {
                                                old_host.collect_lease.release_confirmed();
                                            }
                                        }
                                        return Err(SourceHostError::StopConfirmationFailed);
                                    }
                                }
                            }
                        }
                    }
                }

                let existing_stream_live =
                    host.streams.get(&validated.stream_key).is_some_and(|s| {
                        !s.loop_handle.is_finished() && !s.diagnostics.lock().unwrap().halted
                    });
                if existing_stream_live {
                    let stream = host
                        .streams
                        .get_mut(&validated.stream_key)
                        .expect("stream checked live above");
                    let count = {
                        let mut subs = stream.subscribers.lock().unwrap();
                        subs.insert(new_sub.binding_id.clone(), new_sub.clone());
                        subs.len()
                    };
                    self.record_binding_location(validated, &new_sub);
                    Ok(AttachOutcome {
                        exclusive_host_key: validated.exclusive_host_key.clone(),
                        stream_key: validated.stream_key.clone(),
                        stream_generation: stream.stream_generation,
                        reused_host: true,
                        reused_stream: true,
                        active_stream_subscribers: count,
                    })
                } else {
                    // Replace a finished/halted stream (carrying over any existing
                    // subscribers) or start a new independent stream on the active
                    // Source Host connection. Keep the dead stream entry intact on
                    // restart failure so carried-over subscribers remain visible as
                    // halted rather than silently orphaned.
                    let mut carry_over_subs: BTreeMap<String, ActiveSubscription> = BTreeMap::new();
                    if let Some(dead_stream) = host.streams.get(&validated.stream_key) {
                        carry_over_subs = dead_stream.subscribers.lock().unwrap().clone();
                        dead_stream.loop_cancel.cancel();
                        let _ = self
                            .progress_store
                            .fence_stream(&dead_stream.stream_key, dead_stream.stream_generation)
                            .await;
                    }
                    carry_over_subs.insert(new_sub.binding_id.clone(), new_sub.clone());
                    let count = carry_over_subs.len();
                    let active_stream = match self
                        .start_stream_with_subscribers(
                            host.connection.clone(),
                            validated,
                            carry_over_subs.into_values().collect(),
                        )
                        .await
                    {
                        Ok(stream) => stream,
                        Err(err) => {
                            if let Some(dead_stream) = host.streams.get(&validated.stream_key) {
                                let mut diag = dead_stream.diagnostics.lock().unwrap();
                                diag.halted = true;
                                diag.backoff_active = false;
                                diag.last_error_code = Some(err.diagnostic_code());
                            }
                            return Err(err);
                        }
                    };
                    let stream_generation = active_stream.stream_generation;
                    if let Some(old_dead) = host
                        .streams
                        .insert(validated.stream_key.clone(), active_stream)
                    {
                        let _ = self.stop_stream_loop(old_dead).await;
                    }
                    self.record_binding_location(validated, &new_sub);
                    Ok(AttachOutcome {
                        exclusive_host_key: validated.exclusive_host_key.clone(),
                        stream_key: validated.stream_key.clone(),
                        stream_generation,
                        reused_host: true,
                        reused_stream: false,
                        active_stream_subscribers: count,
                    })
                }
            }
            HostSlot::Empty => {
                let collect_lease = match self
                    .coordinator
                    .acquire_legacy_collect(&validated.exclusive_host_key)
                {
                    Ok(lease) => lease,
                    Err(ExclusiveLeaseError::Conflict(reason)) => {
                        drop(slot);
                        self.prune_if_unused(&validated.exclusive_host_key, &host_arc);
                        return Err(SourceHostError::SourceConflict { reason });
                    }
                    Err(ExclusiveLeaseError::StopUnconfirmed) => {
                        drop(slot);
                        self.prune_if_unused(&validated.exclusive_host_key, &host_arc);
                        return Err(SourceHostError::StopConfirmationFailed);
                    }
                };
                let mut open_guard = CancelOpenLeaseGuard::new(
                    self.coordinator.clone(),
                    validated.exclusive_host_key.clone(),
                    collect_lease,
                );
                let conn_spec = SourceHostConnectionSpec {
                    exclusive_host_key: validated.exclusive_host_key.clone(),
                    trusted_provider_id: validated.trusted_provider_id.clone(),
                    connector_id: request.connector_id.clone(),
                    installation_compatibility: request.installation_compatibility.clone(),
                };
                let connector = self.connector.clone();
                open_guard.open_task = Some(tokio::spawn(async move {
                    connector.open_connection(&conn_spec).await
                }));
                let open_res = open_guard
                    .open_task
                    .as_mut()
                    .expect("open_task just spawned")
                    .await;
                open_guard.open_task = None;
                let connection = match open_res {
                    Ok(Ok(conn)) => {
                        open_guard.opened_conn = Some(conn.clone());
                        conn
                    }
                    Ok(Err(err)) => {
                        let collect_lease = open_guard.disarm();
                        collect_lease.release_confirmed();
                        drop(slot);
                        self.prune_if_unused(&validated.exclusive_host_key, &host_arc);
                        return Err(err);
                    }
                    Err(_) => {
                        let collect_lease = open_guard.disarm();
                        collect_lease.release_confirmed();
                        drop(slot);
                        self.prune_if_unused(&validated.exclusive_host_key, &host_arc);
                        return Err(SourceHostError::IdentityUnavailable {
                            code: "open_connection_panicked",
                        });
                    }
                };

                // If caller cancelled or manager began shutting down while open_connection
                // was in flight, we MUST stop & confirm the just-opened connection instead
                // of leaking an orphan active consumer.
                if cancel.is_cancelled() || self.shutdown_token.is_cancelled() {
                    let err = if self.shutdown_token.is_cancelled() {
                        SourceHostError::ShuttingDown
                    } else {
                        SourceHostError::Cancelled
                    };
                    let collect_lease = open_guard.disarm();
                    let lease_generation = collect_lease.generation();
                    let confirmed = self
                        .stop_connection_in_slot(
                            &mut slot,
                            connection,
                            validated.exclusive_host_key.clone(),
                            validated.trusted_provider_id.clone(),
                            request.connector_id.clone(),
                            lease_generation,
                            Vec::new(),
                            false,
                        )
                        .await;
                    if !confirmed {
                        collect_lease.mark_stop_unconfirmed();
                        return Err(SourceHostError::StopConfirmationFailed);
                    }
                    collect_lease.release_confirmed();
                    drop(slot);
                    self.prune_if_unused(&validated.exclusive_host_key, &host_arc);
                    return Err(err);
                }

                let active_stream = match self
                    .start_stream_on_connection(connection.clone(), validated, new_sub.clone())
                    .await
                {
                    Ok(stream) => stream,
                    Err(err) => {
                        let collect_lease = open_guard.disarm();
                        let lease_generation = collect_lease.generation();
                        let confirmed = self
                            .stop_connection_in_slot(
                                &mut slot,
                                connection,
                                validated.exclusive_host_key.clone(),
                                validated.trusted_provider_id.clone(),
                                request.connector_id.clone(),
                                lease_generation,
                                Vec::new(),
                                false,
                            )
                            .await;
                        if !confirmed {
                            collect_lease.mark_stop_unconfirmed();
                            return Err(SourceHostError::StopConfirmationFailed);
                        }
                        collect_lease.release_confirmed();
                        drop(slot);
                        self.prune_if_unused(&validated.exclusive_host_key, &host_arc);
                        return Err(err);
                    }
                };

                let collect_lease = open_guard.disarm();

                let stream_generation = active_stream.stream_generation;
                let mut streams = HashMap::new();
                streams.insert(validated.stream_key.clone(), active_stream);
                *slot = HostSlot::Active(ActiveSourceHost {
                    exclusive_host_key: validated.exclusive_host_key.clone(),
                    trusted_provider_id: validated.trusted_provider_id.clone(),
                    connection_connector_id: request.connector_id.clone(),
                    installation_compatibility: request.installation_compatibility.clone(),
                    connection,
                    streams,
                    collect_lease,
                });
                self.record_binding_location(validated, &new_sub);
                Ok(AttachOutcome {
                    exclusive_host_key: validated.exclusive_host_key.clone(),
                    stream_key: validated.stream_key.clone(),
                    stream_generation,
                    reused_host: false,
                    reused_stream: false,
                    active_stream_subscribers: 1,
                })
            }
        }
    }

    /// Pause one active subscription. If pausing leaves zero active subscribers
    /// on the stream/host, stops the collector and releases the exclusive lease.
    pub async fn pause_subscription(&self, binding_id: &str) -> DetachOutcome {
        self.detach_subscription(binding_id, None).await
    }

    /// Remove/revoke one active subscription. Deleting the first creator does
    /// NOT stop the host while other active subscriptions remain; releasing the
    /// last active subscription stops the collector and releases the lease.
    pub async fn remove_subscription(&self, binding_id: &str) -> DetachOutcome {
        self.detach_subscription(binding_id, None).await
    }

    /// Detach `binding_id` only if its currently attached generation matches
    /// `expected_generation`. Prevents a stale in-flight batch from detaching
    /// an already-upgraded binding generation.
    pub async fn remove_subscription_if_generation(
        &self,
        binding_id: &str,
        expected_generation: u64,
    ) -> DetachOutcome {
        self.detach_subscription(
            binding_id,
            Some(GenerationFence::Exact(expected_generation)),
        )
        .await
    }

    /// Detach `binding_id` only if its currently attached generation is less
    /// than or equal to `max_generation`. Prevents an in-flight pause, revoke,
    /// or route switch from detaching a concurrent newer binding generation.
    pub async fn remove_subscription_if_generation_at_most(
        &self,
        binding_id: &str,
        max_generation: u64,
    ) -> DetachOutcome {
        self.detach_subscription(binding_id, Some(GenerationFence::AtMost(max_generation)))
            .await
    }

    async fn detach_subscription(
        &self,
        binding_id: &str,
        fence: Option<GenerationFence>,
    ) -> DetachOutcome {
        let binding_arc = self.get_or_create_binding_lock(binding_id);
        let _binding_guard = binding_arc.lock().await;
        let outcome = self.detach_subscription_locked(binding_id, fence).await;
        drop(_binding_guard);
        self.prune_binding_lock_if_unused(binding_id, &binding_arc);
        outcome
    }

    async fn detach_subscription_locked(
        &self,
        binding_id: &str,
        fence: Option<GenerationFence>,
    ) -> DetachOutcome {
        loop {
            let Some(loc) = self.binding_index.lock().unwrap().get(binding_id).cloned() else {
                return DetachOutcome {
                    detached: false,
                    exclusive_host_key: None,
                    stream_key: None,
                    stream_stopped: false,
                    host_released: false,
                    stop_unconfirmed: false,
                };
            };
            if fence.is_some_and(|f| !f.matches(loc.binding_generation)) {
                return DetachOutcome {
                    detached: false,
                    exclusive_host_key: None,
                    stream_key: None,
                    stream_stopped: false,
                    host_released: false,
                    stop_unconfirmed: false,
                };
            }
            let Some(host_arc) = self.get_host_slot(&loc.host_key) else {
                self.remove_binding_location_if_host(binding_id, &loc.host_key);
                continue;
            };
            let mut slot = host_arc.lock().await;
            // Verify the binding has not migrated to a different host or newer generation while we waited.
            let still_matches = self
                .binding_index
                .lock()
                .unwrap()
                .get(binding_id)
                .is_some_and(|cur| {
                    cur.host_key == loc.host_key
                        && fence.is_none_or(|f| f.matches(cur.binding_generation))
                });
            if !still_matches {
                drop(slot);
                continue;
            }
            let outcome = self.detach_from_locked_slot(&mut slot, binding_id).await;
            if outcome.host_released {
                drop(slot);
                self.prune_if_unused(&loc.host_key, &host_arc);
            }
            return outcome;
        }
    }

    /// Detach all active subscriptions owned by `owner_agent_id` (for example on
    /// agent stop or deletion). Other agents sharing the same Source Host
    /// continue collecting uninterrupted.
    pub async fn cancel_agent_subscriptions(&self, owner_agent_id: &str) -> Vec<DetachOutcome> {
        // Scan all known hosts in deterministic sorted order and resolve the
        // owner's active bindings directly under each host lock so concurrent
        // same-host stream migrations can never cause a silent miss.
        let host_keys: BTreeSet<ExclusiveHostKey> = {
            let hosts = self.hosts.lock().unwrap();
            hosts.keys().cloned().collect()
        };

        let mut outcomes = Vec::new();
        for host_key in host_keys {
            let Some(host_arc) = self.get_host_slot(&host_key) else {
                continue;
            };
            let mut slot = host_arc.lock().await;
            let binding_ids: Vec<String> = match &*slot {
                HostSlot::Active(host) => host
                    .streams
                    .values()
                    .flat_map(|stream| {
                        stream
                            .subscribers
                            .lock()
                            .unwrap()
                            .values()
                            .filter(|s| s.owner_agent_id == owner_agent_id)
                            .map(|s| s.binding_id.clone())
                            .collect::<Vec<_>>()
                    })
                    .collect(),
                _ => Vec::new(),
            };
            if binding_ids.is_empty() {
                continue;
            }
            let mut released = false;
            for binding_id in binding_ids {
                let outcome = self.detach_from_locked_slot(&mut slot, &binding_id).await;
                if outcome.host_released {
                    released = true;
                }
                if outcome.detached {
                    outcomes.push(outcome);
                }
            }
            if released {
                drop(slot);
                self.prune_if_unused(&host_key, &host_arc);
            }
        }
        outcomes
    }

    /// Perform confirmed stop-before-replace on an active Source Host, bumping
    /// `stream_generation` and rotating `lease_token` on every active stream so
    /// late results from the old incarnation are fenced and isolated.
    ///
    /// If stopping the old consumer cannot be confirmed, refuses to open a
    /// replacement and marks the host `StopUnconfirmed`.
    pub async fn replace_host(
        &self,
        host_key: &ExclusiveHostKey,
        new_connector_id: Option<String>,
        new_installation_compatibility: Option<String>,
    ) -> Result<Vec<(StreamKey, u64)>, SourceHostError> {
        if self.shutdown_token.is_cancelled() {
            return Err(SourceHostError::ShuttingDown);
        }
        let Some(host_arc) = self.get_host_slot(host_key) else {
            return Err(SourceHostError::HostNotFound {
                host_key: host_key.as_str().to_owned(),
            });
        };
        let mut slot = host_arc.lock().await;
        self.reconcile_unconfirmed_stop(&mut slot).await;
        self.replace_locked_host(
            host_key,
            &mut slot,
            new_connector_id,
            new_installation_compatibility,
        )
        .await
    }

    /// Hot-reload or disable one connector alias (`connector_id`).
    ///
    /// - When `connector_enabled == false`: detaches subscriptions bound to
    ///   `connector_id`; if the host's active connection was opened via
    ///   `connector_id` while other enabled aliases still hold active
    ///   subscriptions on that same host, performs confirmed stop-before-replace
    ///   handover onto a surviving compatible alias.
    /// - When `connector_enabled == true`: detaches stale subscriptions for
    ///   `connector_id` not present in `replacement_requests`, performs
    ///   confirmed stop-before-replace on hosts whose connection used
    ///   `connector_id`, and attaches updated `replacement_requests`.
    pub async fn reload_connector(
        &self,
        connector_id: &str,
        connector_enabled: bool,
        replacement_requests: Vec<AttachSubscriptionRequest>,
    ) -> ConnectorReloadReport {
        let mut report = ConnectorReloadReport::default();

        // Snapshot all hosts that either have subscriptions on `connector_id`
        // or opened their active connection via `connector_id`.
        let candidate_hosts: BTreeSet<ExclusiveHostKey> = {
            let hosts = self.hosts.lock().unwrap();
            hosts.keys().cloned().collect()
        };

        for host_key in candidate_hosts {
            let Some(host_arc) = self.get_host_slot(&host_key) else {
                continue;
            };
            let mut slot = host_arc.lock().await;
            let mut should_prune = false;
            if let HostSlot::Active(host) = &*slot {
                let bound_here: Vec<String> = host
                    .streams
                    .values()
                    .flat_map(|stream| {
                        stream
                            .subscribers
                            .lock()
                            .unwrap()
                            .values()
                            .filter(|s| s.connector_id == connector_id)
                            .map(|s| s.binding_id.clone())
                            .collect::<Vec<_>>()
                    })
                    .collect();
                let connection_uses_connector = host.connection_connector_id == connector_id;
                if bound_here.is_empty() && !connection_uses_connector {
                    continue;
                }

                // Detach all subscriptions currently using the reloaded/disabled connector.
                for binding_id in bound_here {
                    let detach = self.detach_from_locked_slot(&mut slot, &binding_id).await;
                    if detach.detached {
                        report.detached_bindings.push(binding_id);
                    }
                    if detach.host_released {
                        should_prune = true;
                    }
                    if detach.stop_unconfirmed {
                        report.failed.push((
                            host_key.as_str().to_owned(),
                            SourceHostError::StopConfirmationFailed,
                        ));
                    }
                }

                // If surviving subscriptions from OTHER aliases remain on this host
                // while its underlying connection belonged to the reloaded/disabled alias,
                // hand over the connection via confirmed stop-before-replace.
                if let HostSlot::Active(host) = &*slot {
                    if host.connection_connector_id == connector_id {
                        let fallback = host.first_subscriber_connector();
                        if let Some((fallback_connector, fallback_compat)) = fallback {
                            match self
                                .replace_locked_host(
                                    &host_key,
                                    &mut slot,
                                    Some(fallback_connector),
                                    Some(fallback_compat),
                                )
                                .await
                            {
                                Ok(_) => report.replaced_hosts.push(host_key.clone()),
                                Err(err) => report.failed.push((host_key.as_str().to_owned(), err)),
                            }
                        }
                    }
                }
            }
            if should_prune {
                drop(slot);
                self.prune_if_unused(&host_key, &host_arc);
            }
        }

        if connector_enabled && !self.shutdown_token.is_cancelled() {
            for req in replacement_requests {
                let binding_id = req.binding_id.clone();
                match self
                    .attach_subscription(req, self.shutdown_token.child_token())
                    .await
                {
                    Ok(outcome) => report.attached.push((binding_id, outcome)),
                    Err(err) => report.failed.push((binding_id, err)),
                }
            }
        }

        report
    }

    /// Daemon startup recovery: resolves all persisted active subscriptions
    /// first, then registers every compatible subscription sharing a stream
    /// BEFORE starting that stream's intake loop so the first post-restart
    /// batch never races ahead with a partial subscriber set.
    pub async fn recover_persisted_subscriptions(
        &self,
        requests: Vec<AttachSubscriptionRequest>,
    ) -> RecoveryReport {
        let mut report = RecoveryReport::default();
        if self.shutdown_token.is_cancelled() {
            for req in requests {
                report
                    .failed
                    .push((req.binding_id, SourceHostError::ShuttingDown));
            }
            return report;
        }

        struct ResolvedRecoveryItem {
            request: AttachSubscriptionRequest,
            validated: ValidatedExclusiveSource,
            route: RoutePredicate,
            grant_digest: String,
        }

        let mut grouped: BTreeMap<ExclusiveHostKey, Vec<ResolvedRecoveryItem>> = BTreeMap::new();
        for req in requests {
            let binding_id = req.binding_id.clone();
            let grant_digest = match self.check_subscription_authorization(&req).await {
                Ok(grant) => grant,
                Err(err) => {
                    self.record_binding_error(&binding_id, err.diagnostic_code());
                    report.failed.push((binding_id, err));
                    continue;
                }
            };
            let mut resolve_params = ResolveEventParams::new(req.event_name.clone());
            resolve_params.arguments = req.arguments.clone();
            if !req.installation_scope.is_empty() {
                resolve_params.installation_scope = Some(req.installation_scope.clone());
            }
            if let Err(err) = validate_resolve_params(&resolve_params) {
                self.record_binding_error(&binding_id, err.diagnostic_code());
                report.failed.push((binding_id, err));
                continue;
            }
            let resolve_req = ResolveSubscriptionRequest {
                connector_id: req.connector_id.clone(),
                trusted_provider_id: req.trusted_provider_id.clone(),
                event_name: req.event_name.clone(),
                arguments: req.arguments.clone(),
                installation_scope: req.installation_scope.clone(),
                known_exclusive_source: req.known_exclusive_source,
            };
            let resolved_sub = match self.connector.resolve(&resolve_req).await {
                Ok(res) => res,
                Err(err) => {
                    self.record_binding_error(&binding_id, err.diagnostic_code());
                    report.failed.push((binding_id, err));
                    continue;
                }
            };
            let validated = match validate_and_derive_source(
                &req.trusted_provider_id,
                resolved_sub.declared_recovery,
                &resolved_sub.resolved,
            ) {
                Ok(v) => v,
                Err(err) => {
                    self.record_binding_error(&binding_id, err.diagnostic_code());
                    report.failed.push((binding_id, err));
                    continue;
                }
            };
            grouped
                .entry(validated.exclusive_host_key.clone())
                .or_default()
                .push(ResolvedRecoveryItem {
                    request: req,
                    validated,
                    route: resolved_sub.resolved.route,
                    grant_digest,
                });
        }

        for (host_key, items) in grouped {
            let host_arc = self.get_or_create_host_slot(&host_key);
            let mut slot = host_arc.lock().await;
            self.reconcile_unconfirmed_stop(&mut slot).await;
            if matches!(*slot, HostSlot::Empty) {
                let Some(first) = items.first() else {
                    drop(slot);
                    self.prune_if_unused(&host_key, &host_arc);
                    continue;
                };
                let collect_lease = match self.coordinator.acquire_legacy_collect(&host_key) {
                    Ok(lease) => lease,
                    Err(lease_err) => {
                        let err = match lease_err {
                            ExclusiveLeaseError::Conflict(reason) => {
                                SourceHostError::SourceConflict { reason }
                            }
                            ExclusiveLeaseError::StopUnconfirmed => {
                                SourceHostError::StopConfirmationFailed
                            }
                        };
                        for item in items {
                            self.record_binding_error(
                                &item.request.binding_id,
                                err.diagnostic_code(),
                            );
                            report.failed.push((item.request.binding_id, err.clone()));
                        }
                        drop(slot);
                        self.prune_if_unused(&host_key, &host_arc);
                        continue;
                    }
                };
                let mut open_guard = CancelOpenLeaseGuard::new(
                    self.coordinator.clone(),
                    host_key.clone(),
                    collect_lease,
                );
                let conn_spec = SourceHostConnectionSpec {
                    exclusive_host_key: host_key.clone(),
                    trusted_provider_id: first.validated.trusted_provider_id.clone(),
                    connector_id: first.request.connector_id.clone(),
                    installation_compatibility: first.request.installation_compatibility.clone(),
                };
                let connector = self.connector.clone();
                open_guard.open_task = Some(tokio::spawn(async move {
                    connector.open_connection(&conn_spec).await
                }));
                let open_res = open_guard
                    .open_task
                    .as_mut()
                    .expect("open_task just spawned")
                    .await;
                open_guard.open_task = None;
                let connection = match open_res {
                    Ok(Ok(conn)) => {
                        open_guard.opened_conn = Some(conn.clone());
                        conn
                    }
                    Ok(Err(err)) => {
                        let collect_lease = open_guard.disarm();
                        collect_lease.release_confirmed();
                        for item in items {
                            self.record_binding_error(
                                &item.request.binding_id,
                                err.diagnostic_code(),
                            );
                            report.failed.push((item.request.binding_id, err.clone()));
                        }
                        drop(slot);
                        self.prune_if_unused(&host_key, &host_arc);
                        continue;
                    }
                    Err(_) => {
                        let collect_lease = open_guard.disarm();
                        collect_lease.release_confirmed();
                        let err = SourceHostError::IdentityUnavailable {
                            code: "open_connection_panicked",
                        };
                        for item in items {
                            self.record_binding_error(
                                &item.request.binding_id,
                                err.diagnostic_code(),
                            );
                            report.failed.push((item.request.binding_id, err.clone()));
                        }
                        drop(slot);
                        self.prune_if_unused(&host_key, &host_arc);
                        continue;
                    }
                };

                let host_compat = first.request.installation_compatibility.clone();
                let host_provider = first.validated.trusted_provider_id.clone();
                let host_connector = first.request.connector_id.clone();

                let mut by_stream: BTreeMap<StreamKey, Vec<ResolvedRecoveryItem>> = BTreeMap::new();
                for item in items {
                    if item.request.installation_compatibility != host_compat {
                        let err = SourceHostError::SourceConflict {
                            reason: "installation configuration conflicts with active source host",
                        };
                        self.record_binding_error(&item.request.binding_id, err.diagnostic_code());
                        report.failed.push((item.request.binding_id, err));
                        continue;
                    }
                    by_stream
                        .entry(item.validated.stream_key.clone())
                        .or_default()
                        .push(item);
                }

                let mut host_reused_for_first = false;
                for (stream_key, stream_items) in by_stream {
                    let first_validated = stream_items[0].validated.clone();
                    let mut compatible_subs = Vec::new();
                    let mut compatible_items = Vec::new();
                    for item in stream_items {
                        if item.validated.recovery_mode != first_validated.recovery_mode
                            || item.validated.intake_scope_digest
                                != first_validated.intake_scope_digest
                            || item.validated.canonical_intake_arguments
                                != first_validated.canonical_intake_arguments
                        {
                            let err = SourceHostError::SourceConflict {
                                reason: "stream metadata conflicts with active stream",
                            };
                            self.record_binding_error(
                                &item.request.binding_id,
                                err.diagnostic_code(),
                            );
                            report.failed.push((item.request.binding_id, err));
                            continue;
                        }
                        compatible_subs.push(ActiveSubscription {
                            binding_id: item.request.binding_id.clone(),
                            binding_generation: item.request.binding_generation,
                            owner_agent_id: item.request.owner_agent_id.clone(),
                            connector_id: item.request.connector_id.clone(),
                            event_name: item.request.event_name.clone(),
                            delivery_mode: item.request.delivery_mode.clone(),
                            grant_digest: item.grant_digest.clone(),
                            route: item.route.clone(),
                            installation_compatibility: item
                                .request
                                .installation_compatibility
                                .clone(),
                            min_poll_interval_ms: item.request.min_poll_interval_ms.max(10),
                        });
                        compatible_items.push(item);
                    }
                    if compatible_subs.is_empty() {
                        continue;
                    }
                    match self
                        .start_stream_with_subscribers(
                            connection.clone(),
                            &first_validated,
                            compatible_subs.clone(),
                        )
                        .await
                    {
                        Ok(active_stream) => {
                            let stream_gen = active_stream.stream_generation;
                            let total = compatible_subs.len();
                            for (idx, (item, sub)) in compatible_items
                                .into_iter()
                                .zip(compatible_subs.into_iter())
                                .enumerate()
                            {
                                self.record_binding_location(&item.validated, &sub);
                                report.attached.push((
                                    item.request.binding_id,
                                    AttachOutcome {
                                        exclusive_host_key: host_key.clone(),
                                        stream_key: stream_key.clone(),
                                        stream_generation: stream_gen,
                                        reused_host: host_reused_for_first || idx > 0,
                                        reused_stream: idx > 0,
                                        active_stream_subscribers: total,
                                    },
                                ));
                            }
                            host_reused_for_first = true;
                            open_guard.streams.insert(stream_key, active_stream);
                        }
                        Err(err) => {
                            for item in compatible_items {
                                self.record_binding_error(
                                    &item.request.binding_id,
                                    err.diagnostic_code(),
                                );
                                report.failed.push((item.request.binding_id, err.clone()));
                            }
                        }
                    }
                }

                let (collect_lease, streams) = open_guard.disarm_with_streams();
                if streams.is_empty() {
                    let lease_generation = collect_lease.generation();
                    let confirmed = self
                        .stop_connection_in_slot(
                            &mut slot,
                            connection,
                            host_key.clone(),
                            host_provider,
                            host_connector,
                            lease_generation,
                            Vec::new(),
                            false,
                        )
                        .await;
                    if !confirmed {
                        collect_lease.mark_stop_unconfirmed();
                    } else {
                        collect_lease.release_confirmed();
                        drop(slot);
                        self.prune_if_unused(&host_key, &host_arc);
                    }
                } else {
                    *slot = HostSlot::Active(ActiveSourceHost {
                        exclusive_host_key: host_key,
                        trusted_provider_id: host_provider,
                        connection_connector_id: host_connector,
                        installation_compatibility: host_compat,
                        connection,
                        streams,
                        collect_lease,
                    });
                }
            } else {
                drop(slot);
                for item in items {
                    let binding_id = item.request.binding_id.clone();
                    match self
                        .attach_subscription(item.request, self.shutdown_token.child_token())
                        .await
                    {
                        Ok(outcome) => report.attached.push((binding_id, outcome)),
                        Err(err) => report.failed.push((binding_id, err)),
                    }
                }
            }
        }
        report
    }

    /// Stop all active Source Hosts cleanly on daemon shutdown.
    pub async fn shutdown_all(&self) {
        self.shutdown_token.cancel();
        let keys: BTreeSet<ExclusiveHostKey> = {
            let hosts = self.hosts.lock().unwrap();
            hosts.keys().cloned().collect()
        };
        for host_key in keys {
            let Some(host_arc) = self.get_host_slot(&host_key) else {
                continue;
            };
            let mut slot = host_arc.lock().await;
            let previous = std::mem::replace(&mut *slot, HostSlot::Empty);
            match previous {
                HostSlot::Empty => {}
                HostSlot::StopUnconfirmed(unconfirmed) => {
                    *slot = HostSlot::StopUnconfirmed(unconfirmed);
                }
                HostSlot::Active(host) => {
                    let lease_generation = host.collect_lease.generation();
                    let binding_ids = host.all_binding_ids();
                    {
                        let mut index = self.binding_index.lock().unwrap();
                        for id in binding_ids {
                            index.remove(&id);
                        }
                    }
                    let exclusive_host_key = host.exclusive_host_key;
                    let trusted_provider_id = host.trusted_provider_id;
                    let connection_connector_id = host.connection_connector_id;
                    let mut stop_guard = CancelOpenLeaseGuard::for_teardown(
                        self.coordinator.clone(),
                        exclusive_host_key.clone(),
                        host.collect_lease,
                        host.connection,
                        host.streams,
                    );
                    let mut fence_failed = false;
                    let stream_keys: Vec<StreamKey> = stop_guard.streams.keys().cloned().collect();
                    for sk in stream_keys {
                        if let Some(stream) = stop_guard.streams.remove(&sk) {
                            let res = self.stop_stream_loop(stream).await;
                            if let Some(loop_handle) = res.pending_loop {
                                stop_guard.pending_loops.push(loop_handle);
                            }
                            if res.fence_failed {
                                fence_failed = true;
                            }
                        }
                    }
                    let (collect_lease, connection, pending_loops) = stop_guard.disarm_for_stop();
                    let confirmed = self
                        .stop_connection_in_slot(
                            &mut slot,
                            connection,
                            exclusive_host_key,
                            trusted_provider_id,
                            connection_connector_id,
                            lease_generation,
                            pending_loops,
                            fence_failed,
                        )
                        .await;
                    if !confirmed {
                        collect_lease.mark_stop_unconfirmed();
                    } else {
                        collect_lease.release_confirmed();
                    }
                }
            }
            if matches!(*slot, HostSlot::Empty) {
                drop(slot);
                self.prune_if_unused(&host_key, &host_arc);
            }
        }
    }

    /// Pre-check compatibility against any currently active host slot for
    /// `validated` without opening a connection or modifying leases.
    pub async fn check_host_compatibility(
        &self,
        validated: &ValidatedExclusiveSource,
        installation_compatibility: &str,
    ) -> Result<(), SourceHostError> {
        let Some(host_arc) = self.get_host_slot(&validated.exclusive_host_key) else {
            return Ok(());
        };
        let mut slot = host_arc.lock().await;
        self.reconcile_unconfirmed_stop(&mut slot).await;
        match &*slot {
            HostSlot::Empty => Ok(()),
            HostSlot::StopUnconfirmed(_) => Err(SourceHostError::StopConfirmationFailed),
            HostSlot::Active(host) => {
                if host.installation_compatibility != installation_compatibility {
                    return Err(SourceHostError::SourceConflict {
                        reason: "installation configuration conflicts with active source host",
                    });
                }
                if let Some(stream) = host.streams.get(&validated.stream_key) {
                    if stream.recovery_mode != validated.recovery_mode {
                        return Err(SourceHostError::SourceConflict {
                            reason: "stream recovery mode conflicts with active stream",
                        });
                    }
                    if stream.intake_scope_digest != validated.intake_scope_digest {
                        return Err(SourceHostError::SourceConflict {
                            reason: "stream intakeScopeDigest conflicts with active stream",
                        });
                    }
                    if stream.canonical_intake_arguments != validated.canonical_intake_arguments {
                        return Err(SourceHostError::SourceConflict {
                            reason: "stream intakeArguments conflict with active stream",
                        });
                    }
                }
                Ok(())
            }
        }
    }

    /// Return the active `StreamKey` for `binding_id` when attached.
    pub async fn binding_stream_key(&self, binding_id: &str) -> Option<StreamKey> {
        let host_key = self
            .binding_index
            .lock()
            .unwrap()
            .get(binding_id)
            .map(|loc| loc.host_key.clone())?;
        let host_arc = self.get_host_slot(&host_key)?;
        let slot = host_arc.lock().await;
        match &*slot {
            HostSlot::Active(host) => host.find_binding_stream(binding_id),
            _ => None,
        }
    }

    /// Return a secret-free diagnostics snapshot of all hosts, streams, and
    /// recent binding errors.
    pub async fn diagnostics_snapshot(&self) -> SourceHostDiagnosticsSnapshot {
        let keys: BTreeSet<ExclusiveHostKey> = {
            let hosts = self.hosts.lock().unwrap();
            hosts.keys().cloned().collect()
        };
        let mut host_snapshots = Vec::new();
        for key in keys {
            let Some(host_arc) = self.get_host_slot(&key) else {
                continue;
            };
            let slot = host_arc.lock().await;
            match &*slot {
                HostSlot::Empty => {}
                HostSlot::Active(host) => {
                    let mut streams: Vec<_> = host
                        .streams
                        .values()
                        .map(|s| {
                            let diag = s.diagnostics.lock().unwrap();
                            let active_subscribers = s.subscribers.lock().unwrap().len();
                            StreamDiagnosticsSnapshot {
                                stream_key: s.stream_key.clone(),
                                stream_id: s.stream_id.clone(),
                                recovery_mode: s.recovery_mode,
                                stream_generation: s.stream_generation,
                                active_subscribers,
                                committed_batches: diag.committed_batches,
                                commit_failures: diag.commit_failures,
                                conflict_count: diag.conflict_count,
                                backpressure_pauses: diag.backpressure_pauses,
                                discarded_late_batches: diag.discarded_late_batches,
                                fenced_batches: diag.fenced_batches,
                                backoff_active: diag.backoff_active,
                                halted: diag.halted || s.loop_handle.is_finished(),
                                last_error_code: diag.last_error_code,
                            }
                        })
                        .collect();
                    streams.sort_by(|a, b| a.stream_key.cmp(&b.stream_key));
                    host_snapshots.push(HostDiagnosticsSnapshot {
                        exclusive_host_key: host.exclusive_host_key.clone(),
                        trusted_provider_id: host.trusted_provider_id.clone(),
                        state: HostLifecycleState::Active,
                        connection_connector_id: host.connection_connector_id.clone(),
                        fence_failed: false,
                        streams,
                    });
                }
                HostSlot::StopUnconfirmed(unconfirmed) => {
                    host_snapshots.push(HostDiagnosticsSnapshot {
                        exclusive_host_key: unconfirmed.exclusive_host_key.clone(),
                        trusted_provider_id: unconfirmed.trusted_provider_id.clone(),
                        state: HostLifecycleState::StopUnconfirmed,
                        connection_connector_id: unconfirmed.connection_connector_id.clone(),
                        fence_failed: unconfirmed.fence_failed,
                        streams: Vec::new(),
                    });
                }
            }
        }
        let recent_binding_errors = self.recent_errors.lock().unwrap().clone();
        SourceHostDiagnosticsSnapshot {
            hosts: host_snapshots,
            recent_binding_errors,
        }
    }

    async fn check_subscription_authorization(
        &self,
        request: &AttachSubscriptionRequest,
    ) -> Result<String, SourceHostError> {
        match self
            .authorizer
            .check_authorization(
                &request.binding_id,
                &request.owner_agent_id,
                &request.connector_id,
                &request.event_name,
                &request.delivery_mode,
            )
            .await
        {
            AuthorizationDecision::Authorized { grant_digest } => Ok(grant_digest),
            AuthorizationDecision::Denied { reason } => {
                Err(SourceHostError::AuthorizationDenied { reason })
            }
            AuthorizationDecision::Unavailable => Err(SourceHostError::AuthorizationUnavailable),
        }
    }

    async fn start_stream_on_connection(
        &self,
        connection: Arc<dyn ExclusiveSourceConnection>,
        validated: &ValidatedExclusiveSource,
        initial_subscriber: ActiveSubscription,
    ) -> Result<ActiveStream, SourceHostError> {
        self.start_stream_with_subscribers(connection, validated, vec![initial_subscriber])
            .await
    }

    async fn start_stream_with_subscribers(
        &self,
        connection: Arc<dyn ExclusiveSourceConnection>,
        validated: &ValidatedExclusiveSource,
        initial_subscribers: Vec<ActiveSubscription>,
    ) -> Result<ActiveStream, SourceHostError> {
        let lease_spec = StreamLeaseSpec {
            stream_key: validated.stream_key.clone(),
            exclusive_host_key: validated.exclusive_host_key.clone(),
            trusted_provider_id: validated.trusted_provider_id.clone(),
            recovery_mode: validated.recovery_mode,
            intake_scope_digest: validated.intake_scope_digest.clone(),
        };
        let lease = self
            .progress_store
            .acquire_stream_lease(&lease_spec)
            .await?;

        let min_poll_interval_ms = initial_subscribers
            .iter()
            .map(|s| s.min_poll_interval_ms)
            .min()
            .unwrap_or(1_000);
        let sub_map: BTreeMap<String, ActiveSubscription> = initial_subscribers
            .into_iter()
            .map(|s| (s.binding_id.clone(), s))
            .collect();
        let subscribers = Arc::new(StdMutex::new(sub_map));
        let diagnostics = Arc::new(StdMutex::new(StreamDiagnostics::default()));
        let loop_cancel = self.shutdown_token.child_token();

        let loop_handle = self.spawn_stream_loop(StreamLoopParams {
            stream_key: validated.stream_key.clone(),
            stream_id: validated.stream_id.clone(),
            intake_arguments: validated.intake_arguments.clone(),
            stream_generation: lease.stream_generation,
            lease_token: lease.lease_token.clone(),
            initial_cursor: lease.committed_cursor,
            min_poll_interval_ms,
            connection,
            subscribers: subscribers.clone(),
            cancel: loop_cancel.clone(),
            diagnostics: diagnostics.clone(),
        });

        Ok(ActiveStream {
            stream_key: validated.stream_key.clone(),
            stream_id: validated.stream_id.clone(),
            recovery_mode: validated.recovery_mode,
            intake_scope_digest: validated.intake_scope_digest.clone(),
            intake_arguments: validated.intake_arguments.clone(),
            canonical_intake_arguments: validated.canonical_intake_arguments.clone(),
            min_poll_interval_ms,
            stream_generation: lease.stream_generation,
            lease_token: lease.lease_token,
            subscribers,
            loop_cancel,
            loop_handle,
            diagnostics,
        })
    }

    async fn detach_from_locked_slot(
        &self,
        slot: &mut HostSlot,
        binding_id: &str,
    ) -> DetachOutcome {
        let HostSlot::Active(host) = slot else {
            return DetachOutcome {
                detached: false,
                exclusive_host_key: None,
                stream_key: None,
                stream_stopped: false,
                host_released: false,
                stop_unconfirmed: matches!(slot, HostSlot::StopUnconfirmed(_)),
            };
        };

        let host_key = host.exclusive_host_key.clone();
        // Always resolve the binding's current stream directly under the host lock
        // rather than relying on an unlocked `stream_key` snapshot.
        let Some(stream_key) = host.find_binding_stream(binding_id) else {
            return DetachOutcome {
                detached: false,
                exclusive_host_key: Some(host_key),
                stream_key: None,
                stream_stopped: false,
                host_released: false,
                stop_unconfirmed: false,
            };
        };
        let removed = host
            .streams
            .get(&stream_key)
            .and_then(|s| s.subscribers.lock().unwrap().remove(binding_id))
            .is_some();
        if !removed {
            return DetachOutcome {
                detached: false,
                exclusive_host_key: Some(host_key),
                stream_key: Some(stream_key),
                stream_stopped: false,
                host_released: false,
                stop_unconfirmed: false,
            };
        }
        self.remove_binding_location_if_host(binding_id, &host_key);

        let stream_empty = host
            .streams
            .get(&stream_key)
            .is_some_and(|s| s.subscribers.lock().unwrap().is_empty());
        if !stream_empty {
            return DetachOutcome {
                detached: true,
                exclusive_host_key: Some(host_key),
                stream_key: Some(stream_key),
                stream_stopped: false,
                host_released: false,
                stop_unconfirmed: false,
            };
        }

        // Last active subscriber on this stream exited: stop stream loop.
        let mut loop_stop = StreamStopOutcome {
            stopped: true,
            pending_loop: None,
            fence_failed: false,
        };
        if let Some(stream) = host.streams.remove(&stream_key) {
            loop_stop = self.stop_stream_loop(stream).await;
        }

        if !host.streams.is_empty() {
            return DetachOutcome {
                detached: true,
                exclusive_host_key: Some(host_key),
                stream_key: Some(stream_key),
                stream_stopped: true,
                host_released: false,
                stop_unconfirmed: !loop_stop.stopped,
            };
        }

        // Last active stream on this Source Host exited: confirm connection stop
        // and release the lease.
        let HostSlot::Active(old_host) = std::mem::replace(slot, HostSlot::Empty) else {
            unreachable!("slot was just matched as Active");
        };
        let lease_generation = old_host.collect_lease.generation();
        let pending_loops = loop_stop.pending_loop.into_iter().collect();
        let confirmed = self
            .stop_connection_in_slot(
                slot,
                old_host.connection,
                old_host.exclusive_host_key,
                old_host.trusted_provider_id,
                old_host.connection_connector_id,
                lease_generation,
                pending_loops,
                loop_stop.fence_failed,
            )
            .await;

        if !confirmed {
            old_host.collect_lease.mark_stop_unconfirmed();
            return DetachOutcome {
                detached: true,
                exclusive_host_key: Some(host_key),
                stream_key: Some(stream_key),
                stream_stopped: true,
                host_released: false,
                stop_unconfirmed: true,
            };
        }

        old_host.collect_lease.release_confirmed();
        DetachOutcome {
            detached: true,
            exclusive_host_key: Some(host_key),
            stream_key: Some(stream_key),
            stream_stopped: true,
            host_released: true,
            stop_unconfirmed: false,
        }
    }

    async fn replace_locked_host(
        &self,
        host_key: &ExclusiveHostKey,
        slot: &mut HostSlot,
        new_connector_id: Option<String>,
        new_installation_compatibility: Option<String>,
    ) -> Result<Vec<(StreamKey, u64)>, SourceHostError> {
        match slot {
            HostSlot::Empty => {
                return Err(SourceHostError::HostNotFound {
                    host_key: host_key.as_str().to_owned(),
                })
            }
            HostSlot::StopUnconfirmed(_) => return Err(SourceHostError::StopConfirmationFailed),
            HostSlot::Active(_) => {}
        }

        let HostSlot::Active(old_host) = std::mem::replace(slot, HostSlot::Empty) else {
            unreachable!();
        };
        let old_lease_generation = old_host.collect_lease.generation();

        struct PreservedStream {
            stream_key: StreamKey,
            stream_id: String,
            recovery_mode: EventRecoveryMode,
            intake_scope_digest: String,
            intake_arguments: Map<String, Value>,
            canonical_intake_arguments: String,
            min_poll_interval_ms: u64,
            subscribers: BTreeMap<String, ActiveSubscription>,
            prior_generation: u64,
        }

        let old_host_key = old_host.exclusive_host_key;
        let old_provider = old_host.trusted_provider_id;
        let old_connector_id = old_host.connection_connector_id;
        let old_compat = old_host.installation_compatibility;
        let mut stop_guard = CancelOpenLeaseGuard::for_teardown(
            self.coordinator.clone(),
            old_host_key.clone(),
            old_host.collect_lease,
            old_host.connection,
            old_host.streams,
        );
        let mut preserved = Vec::with_capacity(stop_guard.streams.len());
        let mut fence_failed = false;
        let old_stream_keys: Vec<StreamKey> = stop_guard.streams.keys().cloned().collect();
        for sk in old_stream_keys {
            let Some(stream) = stop_guard.streams.remove(&sk) else {
                continue;
            };
            let subs = stream.subscribers.lock().unwrap().clone();
            let snapshot = PreservedStream {
                stream_key: stream.stream_key.clone(),
                stream_id: stream.stream_id.clone(),
                recovery_mode: stream.recovery_mode,
                intake_scope_digest: stream.intake_scope_digest.clone(),
                intake_arguments: stream.intake_arguments.clone(),
                canonical_intake_arguments: stream.canonical_intake_arguments.clone(),
                min_poll_interval_ms: stream.min_poll_interval_ms,
                subscribers: subs,
                prior_generation: stream.stream_generation,
            };
            let stop_res = self.stop_stream_loop(stream).await;
            if let Some(loop_handle) = stop_res.pending_loop {
                stop_guard.pending_loops.push(loop_handle);
            }
            if stop_res.fence_failed {
                fence_failed = true;
            }
            preserved.push(snapshot);
        }

        let (old_collect_lease, old_connection, pending_loops) = stop_guard.disarm_for_stop();
        let confirmed = self
            .stop_connection_in_slot(
                slot,
                old_connection,
                old_host_key.clone(),
                old_provider.clone(),
                old_connector_id.clone(),
                old_lease_generation,
                pending_loops,
                fence_failed,
            )
            .await;

        if !confirmed {
            // Fence every stream in progress_store so any late batch from the stuck
            // old connection is immediately rejected.
            for item in &preserved {
                match self
                    .progress_store
                    .fence_stream(&item.stream_key, item.prior_generation)
                    .await
                {
                    Ok(_) | Err(StreamProgressError::StaleGeneration { .. }) => {}
                    Err(_) => fence_failed = true,
                }
                for binding_id in item.subscribers.keys() {
                    self.remove_binding_location_if_host(binding_id, &old_host_key);
                }
            }
            if let HostSlot::StopUnconfirmed(ref mut stop_state) = *slot {
                stop_state.fence_failed |= fence_failed;
            }
            old_collect_lease.mark_stop_unconfirmed();
            return Err(SourceHostError::StopConfirmationFailed);
        }

        old_collect_lease.release_confirmed();
        let new_collect_lease = match self.coordinator.acquire_legacy_collect(&old_host_key) {
            Ok(lease) => lease,
            Err(ExclusiveLeaseError::Conflict(reason)) => {
                for item in &preserved {
                    for binding_id in item.subscribers.keys() {
                        self.remove_binding_location_if_host(binding_id, &old_host_key);
                    }
                }
                return Err(SourceHostError::SourceConflict { reason });
            }
            Err(ExclusiveLeaseError::StopUnconfirmed) => {
                for item in &preserved {
                    for binding_id in item.subscribers.keys() {
                        self.remove_binding_location_if_host(binding_id, &old_host_key);
                    }
                }
                return Err(SourceHostError::StopConfirmationFailed);
            }
        };

        let mut open_guard = CancelOpenLeaseGuard::new(
            self.coordinator.clone(),
            old_host_key.clone(),
            new_collect_lease,
        );
        let connector_id = new_connector_id.unwrap_or(old_connector_id);
        let installation_compatibility = new_installation_compatibility.unwrap_or(old_compat);
        let conn_spec = SourceHostConnectionSpec {
            exclusive_host_key: old_host_key.clone(),
            trusted_provider_id: old_provider.clone(),
            connector_id: connector_id.clone(),
            installation_compatibility: installation_compatibility.clone(),
        };
        let connector = self.connector.clone();
        open_guard.open_task = Some(tokio::spawn(async move {
            connector.open_connection(&conn_spec).await
        }));
        let open_res = open_guard
            .open_task
            .as_mut()
            .expect("open_task just spawned")
            .await;
        open_guard.open_task = None;
        let new_connection = match open_res {
            Ok(Ok(conn)) => {
                open_guard.opened_conn = Some(conn.clone());
                conn
            }
            Ok(Err(err)) => {
                let new_collect_lease = open_guard.disarm();
                new_collect_lease.release_confirmed();
                for item in &preserved {
                    for binding_id in item.subscribers.keys() {
                        self.remove_binding_location_if_host(binding_id, &old_host_key);
                    }
                }
                return Err(err);
            }
            Err(_) => {
                let new_collect_lease = open_guard.disarm();
                new_collect_lease.release_confirmed();
                for item in &preserved {
                    for binding_id in item.subscribers.keys() {
                        self.remove_binding_location_if_host(binding_id, &old_host_key);
                    }
                }
                return Err(SourceHostError::IdentityUnavailable {
                    code: "open_connection_panicked",
                });
            }
        };

        let mut generations = Vec::with_capacity(preserved.len());
        let all_binding_ids: Vec<String> = preserved
            .iter()
            .flat_map(|item| item.subscribers.keys().cloned())
            .collect();
        for item in preserved {
            if item.subscribers.is_empty() {
                continue;
            }
            let lease_spec = StreamLeaseSpec {
                stream_key: item.stream_key.clone(),
                exclusive_host_key: old_host_key.clone(),
                trusted_provider_id: old_provider.clone(),
                recovery_mode: item.recovery_mode,
                intake_scope_digest: item.intake_scope_digest.clone(),
            };
            let lease = match self.progress_store.acquire_stream_lease(&lease_spec).await {
                Ok(lease) => lease,
                Err(err) => {
                    // Tear down newly opened streams and connection cleanly and clear index.
                    for binding_id in &all_binding_ids {
                        self.remove_binding_location_if_host(binding_id, &old_host_key);
                    }
                    let mut teardown_fence_failed = false;
                    let started_keys: Vec<StreamKey> = open_guard.streams.keys().cloned().collect();
                    for sk in started_keys {
                        if let Some(started) = open_guard.streams.remove(&sk) {
                            let res = self.stop_stream_loop(started).await;
                            if let Some(loop_handle) = res.pending_loop {
                                open_guard.pending_loops.push(loop_handle);
                            }
                            teardown_fence_failed |= res.fence_failed;
                        }
                    }
                    let (new_collect_lease, new_connection, teardown_pending_loops) =
                        open_guard.disarm_for_stop();
                    let new_lease_generation = new_collect_lease.generation();
                    let confirmed = self
                        .stop_connection_in_slot(
                            slot,
                            new_connection,
                            old_host_key.clone(),
                            old_provider.clone(),
                            connector_id,
                            new_lease_generation,
                            teardown_pending_loops,
                            teardown_fence_failed,
                        )
                        .await;
                    if !confirmed {
                        new_collect_lease.mark_stop_unconfirmed();
                        return Err(SourceHostError::StopConfirmationFailed);
                    }
                    new_collect_lease.release_confirmed();
                    return Err(SourceHostError::ProgressStore(err));
                }
            };

            let subscribers = Arc::new(StdMutex::new(item.subscribers));
            let diagnostics = Arc::new(StdMutex::new(StreamDiagnostics::default()));
            let loop_cancel = self.shutdown_token.child_token();
            let loop_handle = self.spawn_stream_loop(StreamLoopParams {
                stream_key: item.stream_key.clone(),
                stream_id: item.stream_id.clone(),
                intake_arguments: item.intake_arguments.clone(),
                stream_generation: lease.stream_generation,
                lease_token: lease.lease_token.clone(),
                initial_cursor: lease.committed_cursor,
                min_poll_interval_ms: item.min_poll_interval_ms,
                connection: new_connection.clone(),
                subscribers: subscribers.clone(),
                cancel: loop_cancel.clone(),
                diagnostics: diagnostics.clone(),
            });

            generations.push((item.stream_key.clone(), lease.stream_generation));
            open_guard.streams.insert(
                item.stream_key.clone(),
                ActiveStream {
                    stream_key: item.stream_key,
                    stream_id: item.stream_id,
                    recovery_mode: item.recovery_mode,
                    intake_scope_digest: item.intake_scope_digest,
                    intake_arguments: item.intake_arguments,
                    canonical_intake_arguments: item.canonical_intake_arguments,
                    min_poll_interval_ms: item.min_poll_interval_ms,
                    stream_generation: lease.stream_generation,
                    lease_token: lease.lease_token,
                    subscribers,
                    loop_cancel,
                    loop_handle,
                    diagnostics,
                },
            );
        }

        let (new_collect_lease, new_streams) = open_guard.disarm_with_streams();
        *slot = HostSlot::Active(ActiveSourceHost {
            exclusive_host_key: old_host_key,
            trusted_provider_id: old_provider,
            connection_connector_id: connector_id,
            installation_compatibility,
            connection: new_connection,
            streams: new_streams,
            collect_lease: new_collect_lease,
        });
        Ok(generations)
    }

    async fn stop_stream_loop(&self, stream: ActiveStream) -> StreamStopOutcome {
        stream.loop_cancel.cancel();
        let timeout = self.config.stop_confirm_timeout;
        let mut handle = stream.loop_handle;
        match tokio::time::timeout(timeout, &mut handle).await {
            Ok(_) => StreamStopOutcome {
                stopped: true,
                pending_loop: None,
                fence_failed: false,
            },
            Err(_) => {
                // Stream loop did not confirm stop within timeout: fence its
                // generation in progress_store so any late batch is rejected,
                // and keep the JoinHandle so reconcile_unconfirmed_stop can
                // recover once the loop exits.
                let fence_failed = matches!(
                    self.progress_store
                        .fence_stream(&stream.stream_key, stream.stream_generation)
                        .await,
                    Err(err) if !matches!(err, StreamProgressError::StaleGeneration { .. })
                );
                StreamStopOutcome {
                    stopped: false,
                    pending_loop: Some(handle),
                    fence_failed,
                }
            }
        }
    }

    /// Spawn `connection.stop()` and store its `JoinHandle` in `*slot` BEFORE
    /// awaiting `stop_confirm_timeout`. Returns `true` iff BOTH `connection.stop()`
    /// returned `Ok(())` AND all `pending_loops` exited (setting `*slot = Empty`);
    /// otherwise retains `HostSlot::StopUnconfirmed` with recoverable handles
    /// so `reconcile_unconfirmed_stop` can recover even after timeout or future
    /// cancellation.
    #[allow(clippy::too_many_arguments)]
    async fn stop_connection_in_slot(
        &self,
        slot: &mut HostSlot,
        connection: Arc<dyn ExclusiveSourceConnection>,
        exclusive_host_key: ExclusiveHostKey,
        trusted_provider_id: String,
        connection_connector_id: String,
        lease_generation: u64,
        pending_loops: Vec<JoinHandle<()>>,
        fence_failed: bool,
    ) -> bool {
        let retry_conn = connection.clone();
        let stop_task = tokio::spawn(async move { connection.stop().await });
        *slot = HostSlot::StopUnconfirmed(UnconfirmedHostStop {
            exclusive_host_key,
            trusted_provider_id,
            connection_connector_id,
            lease_generation,
            connection_stop_confirmed: false,
            connection: Some(retry_conn),
            pending_stop: Some(stop_task),
            pending_loops,
            fence_failed,
        });
        let HostSlot::StopUnconfirmed(ref mut unconfirmed) = *slot else {
            unreachable!()
        };
        let handle = unconfirmed
            .pending_stop
            .as_mut()
            .expect("pending_stop just inserted");
        match tokio::time::timeout(self.config.stop_confirm_timeout, handle).await {
            Ok(Ok(Ok(()))) => {
                unconfirmed.pending_stop = None;
                unconfirmed.connection_stop_confirmed = true;
                unconfirmed.connection = None;
                unconfirmed.pending_loops.retain(|h| !h.is_finished());
                // Once BOTH `connection.stop()` succeeded AND every stream loop
                // task exited (`pending_loops.is_empty()`), no late batch can
                // arrive from this generation even if an earlier `fence_stream`
                // failed; matches `reconcile_unconfirmed_stop`.
                if unconfirmed.pending_loops.is_empty() {
                    *slot = HostSlot::Empty;
                    true
                } else {
                    false
                }
            }
            Ok(Ok(Err(_))) | Ok(Err(_)) => {
                unconfirmed.pending_stop = None;
                false
            }
            Err(_) => false,
        }
    }

    async fn reconcile_unconfirmed_stop(&self, slot: &mut HostSlot) {
        let confirmed = match slot {
            HostSlot::StopUnconfirmed(unconfirmed) => {
                unconfirmed.pending_loops.retain(|h| !h.is_finished());
                if !unconfirmed.connection_stop_confirmed {
                    if unconfirmed
                        .pending_stop
                        .as_ref()
                        .is_some_and(JoinHandle::is_finished)
                    {
                        // Take the JoinHandle before awaiting so a failed/panicked
                        // background stop is never polled a second time.
                        let handle = unconfirmed.pending_stop.take().unwrap();
                        if matches!(handle.await, Ok(Ok(()))) {
                            unconfirmed.connection_stop_confirmed = true;
                            unconfirmed.connection = None;
                        }
                    } else if unconfirmed.pending_stop.is_none() {
                        if let Some(conn) = unconfirmed.connection.clone() {
                            let mut retry_task = tokio::spawn(async move { conn.stop().await });
                            match tokio::time::timeout(
                                self.config.stop_confirm_timeout,
                                &mut retry_task,
                            )
                            .await
                            {
                                Ok(Ok(Ok(()))) => {
                                    unconfirmed.connection_stop_confirmed = true;
                                    unconfirmed.connection = None;
                                }
                                Ok(Ok(Err(_))) | Ok(Err(_)) => {}
                                Err(_) => {
                                    unconfirmed.pending_stop = Some(retry_task);
                                }
                            }
                        }
                    }
                }
                if unconfirmed.connection_stop_confirmed && unconfirmed.pending_loops.is_empty() {
                    Some((
                        unconfirmed.exclusive_host_key.clone(),
                        unconfirmed.lease_generation,
                    ))
                } else {
                    None
                }
            }
            _ => return,
        };
        if let Some((host_key, lease_generation)) = confirmed {
            *slot = HostSlot::Empty;
            let _ = self
                .coordinator
                .confirm_unconfirmed_stop(&host_key, lease_generation);
        }
    }

    fn spawn_stream_loop(&self, params: StreamLoopParams) -> JoinHandle<()> {
        let progress_store = self.progress_store.clone();
        let config = self.config.clone();
        let next_seed = self
            .jitter_seed
            .fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed);
        tokio::spawn(run_stream_loop(params, progress_store, config, next_seed))
    }

    fn get_or_create_binding_lock(&self, binding_id: &str) -> Arc<AsyncMutex<()>> {
        let mut locks = self.binding_locks.lock().unwrap();
        locks
            .entry(binding_id.to_owned())
            .or_insert_with(|| Arc::new(AsyncMutex::new(())))
            .clone()
    }

    fn prune_binding_lock_if_unused(&self, binding_id: &str, lock_arc: &Arc<AsyncMutex<()>>) {
        let mut locks = self.binding_locks.lock().unwrap();
        if let Some(current) = locks.get(binding_id) {
            if Arc::ptr_eq(current, lock_arc) && Arc::strong_count(lock_arc) == 2 {
                if lock_arc.try_lock().is_ok() {
                    locks.remove(binding_id);
                }
            }
        }
    }

    fn get_or_create_host_slot(&self, host_key: &ExclusiveHostKey) -> Arc<AsyncMutex<HostSlot>> {
        let mut hosts = self.hosts.lock().unwrap();
        hosts
            .entry(host_key.clone())
            .or_insert_with(|| Arc::new(AsyncMutex::new(HostSlot::Empty)))
            .clone()
    }

    fn get_host_slot(&self, host_key: &ExclusiveHostKey) -> Option<Arc<AsyncMutex<HostSlot>>> {
        self.hosts.lock().unwrap().get(host_key).cloned()
    }

    /// Remove an empty host slot from the registry ONLY when no other task holds
    /// a reference (`Arc::strong_count == 2`: map entry + caller's `host_arc`).
    fn prune_if_unused(&self, host_key: &ExclusiveHostKey, host_arc: &Arc<AsyncMutex<HostSlot>>) {
        let mut hosts = self.hosts.lock().unwrap();
        if let Some(current) = hosts.get(host_key) {
            if Arc::ptr_eq(current, host_arc) && Arc::strong_count(host_arc) == 2 {
                if let Ok(guard) = host_arc.try_lock() {
                    if matches!(*guard, HostSlot::Empty) {
                        drop(guard);
                        hosts.remove(host_key);
                    }
                }
            }
        }
    }

    fn record_binding_location(
        &self,
        validated: &ValidatedExclusiveSource,
        sub: &ActiveSubscription,
    ) {
        let mut index = self.binding_index.lock().unwrap();
        if let Some(existing) = index.get(&sub.binding_id) {
            if existing.binding_generation > sub.binding_generation {
                return;
            }
        }
        index.insert(
            sub.binding_id.clone(),
            BindingLocation {
                host_key: validated.exclusive_host_key.clone(),
                binding_generation: sub.binding_generation,
            },
        );
    }

    fn remove_binding_location_if_host(&self, binding_id: &str, host_key: &ExclusiveHostKey) {
        let mut index = self.binding_index.lock().unwrap();
        if index
            .get(binding_id)
            .is_some_and(|loc| &loc.host_key == host_key)
        {
            index.remove(binding_id);
        }
    }

    fn record_binding_error(&self, binding_id: &str, error_code: &'static str) {
        let mut guard = self.recent_errors.lock().unwrap();
        if guard.len() >= MAX_RECENT_DIAGNOSTICS {
            guard.remove(0);
        }
        guard.push(BindingDiagnosticRecord {
            binding_id: binding_id.to_owned(),
            error_code,
        });
    }
}

struct StreamStopOutcome {
    stopped: bool,
    pending_loop: Option<JoinHandle<()>>,
    fence_failed: bool,
}

fn validate_target_slot_compatibility(
    slot: &HostSlot,
    request: &AttachSubscriptionRequest,
    validated: &ValidatedExclusiveSource,
) -> Result<(), SourceHostError> {
    match slot {
        HostSlot::Empty => Ok(()),
        HostSlot::StopUnconfirmed(_) => Err(SourceHostError::StopConfirmationFailed),
        HostSlot::Active(host) => validate_active_host_compatibility(host, request, validated),
    }
}

fn validate_active_host_compatibility(
    host: &ActiveSourceHost,
    request: &AttachSubscriptionRequest,
    validated: &ValidatedExclusiveSource,
) -> Result<(), SourceHostError> {
    if host.installation_compatibility != request.installation_compatibility {
        return Err(SourceHostError::SourceConflict {
            reason: "incompatible installation configuration on active exclusive host",
        });
    }
    if let Some(target_stream) = host.streams.get(&validated.stream_key) {
        if target_stream.recovery_mode != validated.recovery_mode {
            return Err(SourceHostError::SourceConflict {
                reason: "conflicting recovery mode on active exclusive stream",
            });
        }
        if target_stream.intake_scope_digest != validated.intake_scope_digest
            || target_stream.canonical_intake_arguments != validated.canonical_intake_arguments
        {
            return Err(SourceHostError::SourceConflict {
                reason: "conflicting intake scope on active exclusive stream",
            });
        }
    }
    Ok(())
}

impl ActiveSourceHost {
    fn find_binding_stream(&self, binding_id: &str) -> Option<StreamKey> {
        self.streams.iter().find_map(|(stream_key, stream)| {
            stream
                .subscribers
                .lock()
                .unwrap()
                .contains_key(binding_id)
                .then(|| stream_key.clone())
        })
    }

    fn all_binding_ids(&self) -> Vec<String> {
        self.streams
            .values()
            .flat_map(|s| {
                s.subscribers
                    .lock()
                    .unwrap()
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn first_subscriber_connector(&self) -> Option<(String, String)> {
        let mut keys: Vec<&StreamKey> = self.streams.keys().collect();
        keys.sort();
        keys.into_iter().find_map(|key| {
            self.streams.get(key).and_then(|stream| {
                stream
                    .subscribers
                    .lock()
                    .unwrap()
                    .values()
                    .next()
                    .map(|sub| {
                        (
                            sub.connector_id.clone(),
                            sub.installation_compatibility.clone(),
                        )
                    })
            })
        })
    }
}

struct StreamLoopParams {
    stream_key: StreamKey,
    stream_id: String,
    intake_arguments: Map<String, Value>,
    stream_generation: u64,
    lease_token: String,
    initial_cursor: Option<String>,
    min_poll_interval_ms: u64,
    connection: Arc<dyn ExclusiveSourceConnection>,
    subscribers: Arc<StdMutex<BTreeMap<String, ActiveSubscription>>>,
    cancel: CancellationToken,
    diagnostics: Arc<StdMutex<StreamDiagnostics>>,
}

async fn run_stream_loop(
    params: StreamLoopParams,
    progress_store: Arc<dyn StreamProgressStore>,
    config: SourceHostConfig,
    mut prng: u64,
) {
    let mut committed_cursor = params.initial_cursor;
    let mut conflict_backoff = PollConflictBackoff::default();
    let mut retry_delay = config.initial_retry_backoff;
    let mut burst_pages = 0usize;
    let mut participant_retry_attempts = 0u32;
    const MAX_CONSECUTIVE_PARTICIPANT_RETRIES: u32 = 8;

    loop {
        if params.cancel.is_cancelled() {
            break;
        }
        let participants: Vec<ActiveSubscriptionSnapshot> = {
            let subs = params.subscribers.lock().unwrap();
            subs.values().map(ActiveSubscription::snapshot).collect()
        };
        if participants.is_empty() {
            break;
        }

        let mut collect_params = CollectEventsParams::new(params.stream_id.clone());
        collect_params.intake_arguments = params.intake_arguments.clone();
        collect_params.cursor = committed_cursor.clone();
        collect_params.max_events = Some(config.max_events_per_batch);
        collect_params.max_age_ms = config.max_age_ms;

        let batch = match params
            .connection
            .collect(collect_params, params.cancel.clone())
            .await
        {
            Ok(batch) => batch,
            Err(SourceCollectError::Cancelled | SourceCollectError::Stopped) => break,
            Err(SourceCollectError::Conflict { retry_after_ms, .. }) => {
                burst_pages = 0;
                prng = xorshift64(prng);
                let sample = (prng >> 32) as u32;
                let min_floor = params
                    .min_poll_interval_ms
                    .max(config.conflict_min_backoff_ms);
                let mut delay = conflict_backoff.next_delay(min_floor, sample);
                if let Some(after_ms) = retry_after_ms {
                    delay = delay.max(Duration::from_millis(after_ms));
                }
                {
                    let mut diag = params.diagnostics.lock().unwrap();
                    diag.conflict_count += 1;
                    diag.backoff_active = true;
                    diag.last_error_code = Some("GET_UPDATES_CONFLICT");
                }
                if sleep_or_cancel(delay, &params.cancel).await {
                    break;
                }
                continue;
            }
            Err(SourceCollectError::Retryable {
                code,
                retry_after_ms,
                ..
            }) => {
                burst_pages = 0;
                let mut delay = retry_delay;
                if let Some(after_ms) = retry_after_ms {
                    delay = delay.max(Duration::from_millis(after_ms));
                }
                retry_delay = (retry_delay * 2).min(config.max_retry_backoff);
                {
                    let mut diag = params.diagnostics.lock().unwrap();
                    diag.backoff_active = true;
                    diag.last_error_code = Some(code);
                }
                if sleep_or_cancel(delay, &params.cancel).await {
                    break;
                }
                continue;
            }
            Err(SourceCollectError::NonRetryable { code, .. }) => {
                let mut diag = params.diagnostics.lock().unwrap();
                diag.halted = true;
                diag.backoff_active = false;
                diag.last_error_code = Some(code);
                break;
            }
        };

        // Late-result isolation gate #1: discard batch if cancelled while collect was in flight.
        if params.cancel.is_cancelled() {
            params.diagnostics.lock().unwrap().discarded_late_batches += 1;
            break;
        }

        // Reject stream_id mismatch from untrusted plugin output before commit.
        if batch.stream_id != params.stream_id {
            let mut diag = params.diagnostics.lock().unwrap();
            diag.halted = true;
            diag.last_error_code = Some("STREAM_ID_MISMATCH");
            break;
        }

        let has_more = batch.has_more;
        let next_poll_ms = batch.next_poll_ms;
        let cursor_transition = StreamCursorTransition::from_wire(batch.cursor.clone());
        let commit_req = StreamBatchCommitRequest {
            stream_key: params.stream_key.clone(),
            stream_generation: params.stream_generation,
            lease_token: params.lease_token.clone(),
            request_cursor: committed_cursor.clone(),
            participants,
            batch,
            cursor_transition,
        };

        match progress_store.commit_batch(commit_req).await {
            Ok(StreamCommitOutcome::Committed {
                committed_cursor: next_cursor,
            }) => {
                // Only advance committed_cursor AFTER durable commit succeeds.
                committed_cursor = next_cursor;
                conflict_backoff = PollConflictBackoff::default();
                retry_delay = config.initial_retry_backoff;
                participant_retry_attempts = 0;
                {
                    let mut diag = params.diagnostics.lock().unwrap();
                    diag.committed_batches += 1;
                    diag.backoff_active = false;
                    diag.last_error_code = None;
                }
                if has_more && burst_pages < config.max_burst_pages {
                    burst_pages += 1;
                    continue;
                }
                burst_pages = 0;
                let poll_ms = next_poll_ms
                    .unwrap_or(params.min_poll_interval_ms)
                    .max(params.min_poll_interval_ms);
                if sleep_or_cancel(Duration::from_millis(poll_ms), &params.cancel).await {
                    break;
                }
            }
            Ok(StreamCommitOutcome::BackpressurePause { retry_after }) => {
                // Backpressure: committed_cursor MUST NOT advance.
                burst_pages = 0;
                participant_retry_attempts = 0;
                {
                    let mut diag = params.diagnostics.lock().unwrap();
                    diag.backpressure_pauses += 1;
                    diag.backoff_active = true;
                    diag.last_error_code = Some("SOURCE_BACKPRESSURE");
                }
                let delay = retry_after.unwrap_or(config.backpressure_backoff);
                if sleep_or_cancel(delay, &params.cancel).await {
                    break;
                }
            }
            Ok(StreamCommitOutcome::RetryParticipantsChanged { retry_after }) => {
                // Frozen batch participants changed generation or were detached
                // while in flight: keep committed_cursor unchanged, apply bounded
                // exponential backoff, and halt with a diagnostic code if the
                // mismatch persists instead of hot-polling indefinitely.
                burst_pages = 0;
                participant_retry_attempts = participant_retry_attempts.saturating_add(1);
                if participant_retry_attempts >= MAX_CONSECUTIVE_PARTICIPANT_RETRIES {
                    let mut diag = params.diagnostics.lock().unwrap();
                    diag.halted = true;
                    diag.backoff_active = false;
                    diag.last_error_code = Some("PARTICIPANT_SYNC_FAILED");
                    break;
                }
                let base_ms = retry_after.unwrap_or(Duration::from_millis(25)).as_millis() as u64;
                let exp_ms =
                    base_ms.saturating_mul(1u64 << (participant_retry_attempts - 1).min(6));
                let delay = Duration::from_millis(exp_ms).min(config.max_retry_backoff);
                if sleep_or_cancel(delay, &params.cancel).await {
                    break;
                }
            }
            Err(
                StreamProgressError::StaleGeneration { .. } | StreamProgressError::StaleLeaseToken,
            ) => {
                // Late-result isolation gate #2: fenced by progress store.
                params.diagnostics.lock().unwrap().fenced_batches += 1;
                break;
            }
            Err(StreamProgressError::Transient(_)) => {
                // Commit failure MUST NOT advance committed_cursor.
                burst_pages = 0;
                let delay = retry_delay;
                retry_delay = (retry_delay * 2).min(config.max_retry_backoff);
                {
                    let mut diag = params.diagnostics.lock().unwrap();
                    diag.commit_failures += 1;
                    diag.backoff_active = true;
                    diag.last_error_code = Some("PROGRESS_COMMIT_FAILED");
                }
                if sleep_or_cancel(delay, &params.cancel).await {
                    break;
                }
            }
            Err(StreamProgressError::Conflict(_) | StreamProgressError::Fatal(_)) => {
                let mut diag = params.diagnostics.lock().unwrap();
                diag.commit_failures += 1;
                diag.halted = true;
                diag.backoff_active = false;
                diag.last_error_code = Some("PROGRESS_STORE_FATAL");
                break;
            }
        }
    }
}

async fn sleep_or_cancel(delay: Duration, cancel: &CancellationToken) -> bool {
    if cancel.is_cancelled() {
        return true;
    }
    if delay.is_zero() {
        tokio::task::yield_now().await;
        return cancel.is_cancelled();
    }
    tokio::select! {
        biased;
        _ = cancel.cancelled() => true,
        _ = tokio::time::sleep(delay) => false,
    }
}

fn xorshift64(mut x: u64) -> u64 {
    if x == 0 {
        x = 0x9e37_79b9_7f4a_7c15;
    }
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    x
}

/// Reference in-memory [`StreamProgressStore`] implementing generation/lease
/// fencing, durable cursor semantics (`""` vs `null` vs string), and fault
/// injection for deterministic lifecycle verification.
#[derive(Default)]
pub struct InMemoryStreamProgressStore {
    inner: StdMutex<InMemoryProgressState>,
}

#[derive(Default)]
struct InMemoryProgressState {
    streams: HashMap<StreamKey, StreamLeaseState>,
    next_token_id: u64,
    commits: Vec<RecordedCommit>,
    fail_next_commits: usize,
    backpressure_next_commits: usize,
    rejected_stale_commits: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedCommit {
    pub stream_key: StreamKey,
    pub stream_generation: u64,
    pub request_cursor: Option<String>,
    pub committed_cursor: Option<String>,
    pub event_count: usize,
    pub participant_binding_ids: Vec<String>,
}

impl InMemoryStreamProgressStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Inject `count` transient commit failures so tests can assert that
    /// `committed_cursor` never advances prematurely.
    pub fn fail_next_commits(&self, count: usize) {
        self.inner.lock().unwrap().fail_next_commits = count;
    }

    /// Inject `count` offset backpressure pauses.
    pub fn backpressure_next_commits(&self, count: usize) {
        self.inner.lock().unwrap().backpressure_next_commits = count;
    }

    pub fn recorded_commits(&self) -> Vec<RecordedCommit> {
        self.inner.lock().unwrap().commits.clone()
    }

    pub fn rejected_stale_commits(&self) -> usize {
        self.inner.lock().unwrap().rejected_stale_commits
    }

    pub fn stream_state(&self, stream_key: &StreamKey) -> Option<StreamLeaseState> {
        self.inner.lock().unwrap().streams.get(stream_key).cloned()
    }
}

#[async_trait]
impl StreamProgressStore for InMemoryStreamProgressStore {
    async fn acquire_stream_lease(
        &self,
        spec: &StreamLeaseSpec,
    ) -> Result<StreamLeaseState, StreamProgressError> {
        let mut state = self.inner.lock().unwrap();
        state.next_token_id += 1;
        let lease_token = format!("lease_{}", state.next_token_id);
        if let Some(existing) = state.streams.get_mut(&spec.stream_key) {
            if existing.exclusive_host_key != spec.exclusive_host_key
                || existing.trusted_provider_id != spec.trusted_provider_id
                || existing.recovery_mode != spec.recovery_mode
                || existing.intake_scope_digest != spec.intake_scope_digest
            {
                return Err(StreamProgressError::Conflict(
                    "stream lease specification conflicts with persisted stream".to_owned(),
                ));
            }
            existing.stream_generation += 1;
            existing.lease_token = lease_token;
            return Ok(existing.clone());
        }
        let created = StreamLeaseState {
            stream_key: spec.stream_key.clone(),
            exclusive_host_key: spec.exclusive_host_key.clone(),
            trusted_provider_id: spec.trusted_provider_id.clone(),
            recovery_mode: spec.recovery_mode,
            intake_scope_digest: spec.intake_scope_digest.clone(),
            stream_generation: 1,
            lease_token,
            committed_cursor: None,
        };
        state
            .streams
            .insert(spec.stream_key.clone(), created.clone());
        Ok(created)
    }

    async fn fence_stream(
        &self,
        stream_key: &StreamKey,
        expected_generation: u64,
    ) -> Result<u64, StreamProgressError> {
        let mut state = self.inner.lock().unwrap();
        state.next_token_id += 1;
        let lease_token = format!("lease_{}", state.next_token_id);
        let Some(existing) = state.streams.get_mut(stream_key) else {
            return Err(StreamProgressError::Fatal("stream not found".to_owned()));
        };
        if existing.stream_generation != expected_generation {
            return Err(StreamProgressError::StaleGeneration {
                expected: existing.stream_generation,
                supplied: expected_generation,
            });
        }
        existing.stream_generation += 1;
        existing.lease_token = lease_token;
        Ok(existing.stream_generation)
    }

    async fn read_committed_cursor(
        &self,
        stream_key: &StreamKey,
    ) -> Result<Option<String>, StreamProgressError> {
        let state = self.inner.lock().unwrap();
        Ok(state
            .streams
            .get(stream_key)
            .and_then(|s| s.committed_cursor.clone()))
    }

    async fn commit_batch(
        &self,
        request: StreamBatchCommitRequest,
    ) -> Result<StreamCommitOutcome, StreamProgressError> {
        let mut state = self.inner.lock().unwrap();
        let Some(current) = state.streams.get(&request.stream_key) else {
            return Err(StreamProgressError::Fatal("stream not found".to_owned()));
        };
        if current.stream_generation != request.stream_generation {
            let expected = current.stream_generation;
            state.rejected_stale_commits += 1;
            return Err(StreamProgressError::StaleGeneration {
                expected,
                supplied: request.stream_generation,
            });
        }
        if current.lease_token != request.lease_token {
            state.rejected_stale_commits += 1;
            return Err(StreamProgressError::StaleLeaseToken);
        }
        if state.fail_next_commits > 0 {
            state.fail_next_commits -= 1;
            return Err(StreamProgressError::Transient(
                "injected transient commit failure".to_owned(),
            ));
        }
        if state.backpressure_next_commits > 0 {
            state.backpressure_next_commits -= 1;
            return Ok(StreamCommitOutcome::BackpressurePause { retry_after: None });
        }

        let current = state.streams.get_mut(&request.stream_key).unwrap();
        let next_cursor = match request.cursor_transition {
            StreamCursorTransition::Unchanged => current.committed_cursor.clone(),
            StreamCursorTransition::Clear => None,
            StreamCursorTransition::Set(value) => Some(value),
        };
        current.committed_cursor = next_cursor.clone();
        let participant_binding_ids = request
            .participants
            .iter()
            .map(|p| p.binding_id.clone())
            .collect();
        state.commits.push(RecordedCommit {
            stream_key: request.stream_key,
            stream_generation: request.stream_generation,
            request_cursor: request.request_cursor,
            committed_cursor: next_cursor.clone(),
            event_count: request.batch.events.len(),
            participant_binding_ids,
        });
        Ok(StreamCommitOutcome::Committed {
            committed_cursor: next_cursor,
        })
    }
}
