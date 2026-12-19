//! Production bridge connecting [`ExclusiveSourceHostManager`] (`#5475`) to
//! `holon-inbox` exclusive stream persistence and ordered pending deliveries
//! (`#5474`), plus sanitized diagnostics (`#5476`).
//!
//! Responsibilities owned here:
//! - Generic bounded `RoutePredicate` evaluation (no platform-specific fields).
//! - Real `uxc-mcp` transport options & per-subscription authorization backed by
//!   `RuntimeHost` (`agent_identity_record`, `AgentStatus`, and effective
//!   connector grants).
//! - `StreamProgressStore` backed by `InboxStore` Tx #1 (`commit_source_batch`),
//!   enforcing frozen batch cut points, 5-condition authorization intersection,
//!   zero-match dedup commits, generation/lease fencing, offset backpressure,
//!   and `live_only` gap recording.
//! - Background per-target ordered delivery drainer (Tx #2) with independent
//!   per-binding backoff, pre-delivery re-verification, wake-bridge notification,
//!   and `retire_on_terminal`.
//! - Sanitized diagnostics for both daemon status (`ExclusiveEventSourcesStatus`)
//!   and owner-scoped per-binding diagnosis (`holon inbox sub doctor`).

use super::{
    authorize_subscription,
    source_host::{
        self,
        uxc_adapter::{McpConnectOptionsProvider, UxcExclusiveSourceConnector},
        AuthorizationDecision, DetachOutcome, ExclusiveHostKey, ExclusiveSourceHostManager,
        HostLifecycleState, SourceHostConfig, SourceHostDiagnosticsSnapshot, SourceHostError,
        StreamBatchCommitRequest, StreamCommitOutcome, StreamCursorTransition, StreamKey,
        StreamLeaseSpec, StreamLeaseState, StreamProgressError, StreamProgressStore,
        SubscriptionAuthorizer, ValidatedExclusiveSource,
    },
    truncate_chars, AuthorizationError, MAX_LABEL_CHARS, MAX_SUMMARY_CHARS,
};
use crate::{
    host::RuntimeHost,
    mcp::{
        credentials::build_connect_options, load_effective_mcp_config,
        PersistedExclusiveSubscriptionMetadata, PersistedMcpSubscriptionConfig,
    },
    types::{AgentRegistryStatus, AgentStatus},
};
use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use holon_client::wire::{
    ExclusiveBindingErrorRecord, ExclusiveBindingStatus, ExclusiveEventSourcesStatus,
    ExclusiveHostStatus, ExclusiveStreamStatus,
};
use holon_config::{
    persisted_config_path, with_persisted_config_read_lock, ConnectorTransportConfigFile,
};
use holon_inbox::{
    BindingFilters, BindingKind, BindingPendingSummary, BindingScope, BindingStatus,
    BindingStopReason, BusinessKeys, CursorUpdate, InboxError, IncomingEvent, IncomingPayload,
    PendingDeliveryKey, PendingDeliveryOutcome, Receipt, SourceBatchCommit,
    SourceBatchCommitOutcome, SourceBatchEvent, SourceEventCommitOutcome, SourceGap, SourceGapKind,
    SourcePendingTarget, SourceRecoveryMode, SourceStream, SourceStreamSpec,
    TargetAuthorizationCheck, WakeClass, MCP_GROUP_KEY_MAX_CHARS,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{Arc, Mutex as StdMutex, OnceLock},
    time::Duration,
};
use tokio::{
    sync::{Mutex as AsyncMutex, Notify},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use uxc_mcp::{
    CollectedEvent, EventGapKind, EventInboxHints, EventRecoveryMode, EventStreamGap,
    EventWakeClass, McpConnectOptions, RoutePredicate, RoutePredicateBranch, RoutePredicateMode,
    RoutePredicateOp, RoutePredicateTerm,
};

const DELIVERY_DRAIN_SWEEP_INTERVAL: Duration = Duration::from_millis(100);
const DELIVERY_DRAIN_PAGE_LIMIT: u64 = 64;
const DELIVERY_DRAIN_MAX_ROUNDS_PER_SWEEP: usize = 32;
const DELIVERY_BACKOFF_INITIAL_MS: u64 = 200;
const DELIVERY_BACKOFF_MAX_MS: u64 = 5_000;
const OFFSET_BACKPRESSURE_RETRY_AFTER: Duration = Duration::from_millis(200);
const AUTHORIZATION_UNAVAILABLE: &str = "MCP subscription authorization could not be checked";

/// Evaluate a contract v1 bounded DNF [`RoutePredicate`] against opaque
/// `routing_keys`.
///
/// Missing keys and empty key value slices fail closed for **every** operator
/// (including `not_in`). Comparisons use exact UTF-8 byte equality.
pub(crate) fn eval_route_predicate(
    route: &RoutePredicate,
    routing_keys: &BTreeMap<String, Vec<String>>,
) -> bool {
    if route.schema_version != 1 {
        return false;
    }
    match route.mode {
        RoutePredicateMode::MatchAll => route.any_of.is_none(),
        RoutePredicateMode::Filtered => {
            let Some(branches) = route.any_of.as_ref() else {
                return false;
            };
            if branches.is_empty() {
                return false;
            }
            branches
                .iter()
                .any(|branch| eval_route_branch(branch, routing_keys))
        }
        _ => false,
    }
}

fn eval_route_branch(
    branch: &RoutePredicateBranch,
    routing_keys: &BTreeMap<String, Vec<String>>,
) -> bool {
    if branch.all_of.is_empty() {
        return false;
    }
    branch
        .all_of
        .iter()
        .all(|term| eval_route_term(term, routing_keys))
}

fn eval_route_term(
    term: &RoutePredicateTerm,
    routing_keys: &BTreeMap<String, Vec<String>>,
) -> bool {
    let Some(event_values) = routing_keys.get(&term.key) else {
        return false;
    };
    if event_values.is_empty() || term.values.is_empty() {
        return false;
    }
    match term.op {
        RoutePredicateOp::Eq => {
            term.values.len() == 1 && event_values.iter().any(|v| v == &term.values[0])
        }
        RoutePredicateOp::In => event_values
            .iter()
            .any(|v| term.values.iter().any(|tv| v == tv)),
        RoutePredicateOp::NotIn => !event_values
            .iter()
            .any(|v| term.values.iter().any(|tv| v == tv)),
        _ => false,
    }
}

/// Owner-scoped, secret-free diagnostic enrichment passed to `diagnosis.rs`
/// for an exclusive subscription. Never carries peer bindings, raw cursors,
/// credentials, or event payloads.
#[derive(Debug, Clone, Default)]
pub(crate) struct ExclusiveBindingDoctorContext {
    pub is_exclusive: bool,
    pub stream_has_checkpoint: bool,
    pub stream_gap_detected: bool,
    pub stream_halted: bool,
    pub source_error_code: Option<String>,
    pub target_backpressure: bool,
    pub pending_delivery_count: u64,
    pub recent_attach_error_code: Option<String>,
}

#[derive(Debug, Default, Clone)]
struct StreamRuntimeMetrics {
    collected_events: u64,
    deduped_events: u64,
    conflict_quarantined_events: u64,
    matched_deliveries: u64,
    delivered_entries: u64,
    last_committed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Default)]
struct ExclusiveDispatchMetrics {
    streams: StdMutex<HashMap<String, StreamRuntimeMetrics>>,
    binding_delivered: StdMutex<HashMap<String, u64>>,
}

impl ExclusiveDispatchMetrics {
    fn record_commit(
        &self,
        stream_key: &str,
        outcomes: &[SourceEventCommitOutcome],
        now: DateTime<Utc>,
    ) {
        let mut streams = self.streams.lock().unwrap();
        let entry = streams.entry(stream_key.to_owned()).or_default();
        entry.collected_events += outcomes.len() as u64;
        for outcome in outcomes {
            match outcome {
                SourceEventCommitOutcome::Committed { staged_targets, .. } => {
                    entry.matched_deliveries += *staged_targets as u64;
                }
                SourceEventCommitOutcome::Duplicate { .. } => {
                    entry.deduped_events += 1;
                }
                SourceEventCommitOutcome::ConflictQuarantined { .. } => {
                    entry.deduped_events += 1;
                    entry.conflict_quarantined_events += 1;
                }
            }
        }
        entry.last_committed_at = Some(now);
    }

    fn record_overflow_commit(&self, stream_key: &str, now: DateTime<Utc>) {
        let mut streams = self.streams.lock().unwrap();
        let entry = streams.entry(stream_key.to_owned()).or_default();
        entry.last_committed_at = Some(now);
    }

    fn record_delivered(&self, stream_key: &str, binding_id: &str) {
        {
            let mut streams = self.streams.lock().unwrap();
            streams
                .entry(stream_key.to_owned())
                .or_default()
                .delivered_entries += 1;
        }
        {
            let mut bindings = self.binding_delivered.lock().unwrap();
            *bindings.entry(binding_id.to_owned()).or_insert(0) += 1;
        }
    }

    fn stream_metrics(&self, stream_key: &str) -> StreamRuntimeMetrics {
        self.streams
            .lock()
            .unwrap()
            .get(stream_key)
            .cloned()
            .unwrap_or_default()
    }

    fn binding_delivered_count(&self, binding_id: &str) -> u64 {
        self.binding_delivered
            .lock()
            .unwrap()
            .get(binding_id)
            .copied()
            .unwrap_or(0)
    }
}

#[derive(Debug, Clone)]
struct ActiveLeaseTrack {
    stream_generation: u64,
    lease_token: String,
    last_committed_seq: u64,
}

/// Host-owned coordinator for exclusive single-consumer event sources.
pub(crate) struct ExclusiveDispatcher {
    manager: OnceLock<Arc<ExclusiveSourceHostManager>>,
    manager_ref: Arc<OnceLock<Arc<ExclusiveSourceHostManager>>>,
    metrics: Arc<ExclusiveDispatchMetrics>,
    stream_leases: Arc<StdMutex<HashMap<String, ActiveLeaseTrack>>>,
    drain_notify: Arc<Notify>,
    drain_shutdown: CancellationToken,
    drainer_handle: StdMutex<Option<JoinHandle<()>>>,
    init_lock: AsyncMutex<()>,
}

impl Default for ExclusiveDispatcher {
    fn default() -> Self {
        Self {
            manager: OnceLock::new(),
            manager_ref: Arc::new(OnceLock::new()),
            metrics: Arc::new(ExclusiveDispatchMetrics::default()),
            stream_leases: Arc::new(StdMutex::new(HashMap::new())),
            drain_notify: Arc::new(Notify::new()),
            drain_shutdown: CancellationToken::new(),
            drainer_handle: StdMutex::new(None),
            init_lock: AsyncMutex::new(()),
        }
    }
}

impl ExclusiveDispatcher {
    pub(crate) fn manager(&self, host: &RuntimeHost) -> Arc<ExclusiveSourceHostManager> {
        if let Some(existing) = self.manager.get() {
            return existing.clone();
        }
        let connector = Arc::new(UxcExclusiveSourceConnector::new(Arc::new(
            RuntimeConnectOptionsProvider { host: host.clone() },
        )));
        let progress_store = Arc::new(InboxStreamProgressStore {
            host: host.clone(),
            metrics: self.metrics.clone(),
            stream_leases: self.stream_leases.clone(),
            drain_notify: self.drain_notify.clone(),
            manager_ref: self.manager_ref.clone(),
        });
        let authorizer = Arc::new(RuntimeSubscriptionAuthorizer { host: host.clone() });
        let created = Arc::new(ExclusiveSourceHostManager::with_coordinator(
            connector,
            progress_store,
            authorizer,
            host.inner.mcp_host.exclusive_coordinator.clone(),
            SourceHostConfig::default(),
        ));
        let stored = self.manager.get_or_init(|| created.clone()).clone();
        let _ = self.manager_ref.set(stored.clone());
        stored
    }

    pub(crate) fn existing_manager(&self) -> Option<Arc<ExclusiveSourceHostManager>> {
        self.manager.get().cloned()
    }

    pub(crate) fn ensure_drainer_started(&self, host: &RuntimeHost) {
        if tokio::runtime::Handle::try_current().is_err() || self.drain_shutdown.is_cancelled() {
            return;
        }
        let mut handle = self.drainer_handle.lock().unwrap();
        if handle.as_ref().is_some_and(|h| !h.is_finished()) {
            return;
        }
        let drain_host = host.clone();
        let notify = self.drain_notify.clone();
        let cancel = self.drain_shutdown.clone();
        let metrics = self.metrics.clone();
        let manager_ref = self.manager_ref.clone();
        *handle = Some(tokio::spawn(async move {
            run_delivery_drainer(drain_host, notify, cancel, metrics, manager_ref).await;
        }));
    }

    pub(crate) fn notify_drain(&self) {
        self.drain_notify.notify_one();
    }

    pub(crate) async fn check_host_compatibility(
        &self,
        host: &RuntimeHost,
        validated: &ValidatedExclusiveSource,
        installation_compatibility: &str,
    ) -> Result<(), SourceHostError> {
        let _init = self.init_lock.lock().await;
        if let Some(manager) = self.existing_manager() {
            manager
                .check_host_compatibility(validated, installation_compatibility)
                .await?;
        }
        // Also verify against any persisted stream record in `inbox.db` so an
        // incompatible recovery mode or intakeScopeDigest is rejected even
        // before a host slot is active in memory.
        let stream_key = validated.stream_key.as_str().to_owned();
        let expected_host = validated.exclusive_host_key.as_str().to_owned();
        let expected_provider = validated.trusted_provider_id.clone();
        let expected_recovery = map_recovery_mode(validated.recovery_mode)?;
        let expected_digest = validated.intake_scope_digest.clone();
        let existing = host
            .with_inbox(move |store| store.get_source_stream(&stream_key))
            .await
            .map_err(|e| {
                SourceHostError::ProgressStore(StreamProgressError::Transient(e.to_string()))
            })?;
        if let Some(stream) = existing {
            if stream.exclusive_host_key != expected_host
                || stream.trusted_provider_id != expected_provider
                || stream.recovery_mode != expected_recovery
                || stream.intake_scope_digest != expected_digest
            {
                return Err(SourceHostError::SourceConflict {
                    reason: "stream metadata conflicts with persisted exclusive stream",
                });
            }
        }
        Ok(())
    }

    pub(crate) async fn remove_subscription_if_generation_at_most(
        &self,
        binding_id: &str,
        max_generation: u64,
    ) -> Option<DetachOutcome> {
        let manager = self.existing_manager()?;
        Some(
            manager
                .remove_subscription_if_generation_at_most(binding_id, max_generation)
                .await,
        )
    }

    pub(crate) async fn cancel_agent_subscriptions(&self, agent_id: &str) {
        if let Some(manager) = self.existing_manager() {
            let _ = manager.cancel_agent_subscriptions(agent_id).await;
        }
    }

    pub(crate) async fn shutdown(&self) {
        self.drain_shutdown.cancel();
        let handle = self.drainer_handle.lock().unwrap().take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
        if let Some(manager) = self.existing_manager() {
            manager.shutdown_all().await;
        }
    }

    /// Build sanitized owner-scoped diagnostic enrichment for `holon inbox sub doctor`.
    /// Strictly reads only `owner_agent_id`'s bindings/pending summaries and the
    /// sanitized health state of each binding's own attached stream.
    pub(crate) async fn binding_doctor_contexts(
        &self,
        host: &RuntimeHost,
        owner_agent_id: &str,
        binding_id: Option<&str>,
    ) -> HashMap<String, ExclusiveBindingDoctorContext> {
        let owner = owner_agent_id.to_owned();
        let bid = binding_id.map(str::to_owned);
        let Ok((bindings, streams, pending)) = host
            .with_inbox(move |store| {
                let mut bindings = store.list_mcp_subscription_bindings(&owner)?;
                if let Some(target_id) = bid.as_deref() {
                    bindings.retain(|b| b.spec.binding_id == target_id);
                }
                let streams = store.list_source_streams()?;
                let pending =
                    store.summarize_pending_source_deliveries(Some(&owner), bid.as_deref())?;
                Ok((bindings, streams, pending))
            })
            .await
        else {
            return HashMap::new();
        };

        let live_snapshot = match self.existing_manager() {
            Some(manager) => Some(manager.diagnostics_snapshot().await),
            None => None,
        };
        let live_streams: HashMap<String, &source_host::StreamDiagnosticsSnapshot> = live_snapshot
            .as_ref()
            .into_iter()
            .flat_map(|snap| snap.hosts.iter().flat_map(|h| h.streams.iter()))
            .map(|s| (s.stream_key.as_str().to_owned(), s))
            .collect();
        let recent_errors: HashMap<String, String> = live_snapshot
            .as_ref()
            .into_iter()
            .flat_map(|snap| snap.recent_binding_errors.iter())
            .map(|e| (e.binding_id.clone(), e.error_code.to_owned()))
            .collect();

        let stream_map: HashMap<String, SourceStream> = streams
            .into_iter()
            .map(|s| (s.stream_key.clone(), s))
            .collect();
        let mut pending_by_binding: HashMap<(String, u64), BindingPendingSummary> = HashMap::new();
        for p in pending {
            pending_by_binding.insert((p.binding_id.clone(), p.binding_generation), p);
        }

        let mut out = HashMap::new();
        for binding in bindings {
            let parsed = serde_json::from_value::<PersistedMcpSubscriptionConfig>(
                binding.spec.config.clone(),
            )
            .ok();
            let pending_summary =
                pending_by_binding.get(&(binding.spec.binding_id.clone(), binding.generation));
            let active_stream_key = match self.existing_manager() {
                Some(manager) => manager
                    .binding_stream_key(&binding.spec.binding_id)
                    .await
                    .map(|k| k.as_str().to_owned()),
                None => None,
            };
            let stream_key = active_stream_key
                .or_else(|| {
                    parsed
                        .as_ref()
                        .and_then(|p| p.exclusive.as_ref().map(|e| e.stream_key.clone()))
                })
                .or_else(|| pending_summary.map(|p| p.stream_key.clone()));

            let is_exclusive =
                stream_key.is_some() || parsed.as_ref().is_some_and(|p| p.exclusive.is_some());
            if !is_exclusive {
                continue;
            }

            let durable_stream = stream_key.as_deref().and_then(|k| stream_map.get(k));
            let live_stream = stream_key.as_deref().and_then(|k| live_streams.get(k));

            let target_backpressure = pending_summary
                .and_then(|p| p.head_last_error.as_deref())
                .is_some_and(is_target_backpressure_reason)
                || binding
                    .last_error
                    .as_deref()
                    .is_some_and(is_target_backpressure_reason);

            out.insert(
                binding.spec.binding_id.clone(),
                ExclusiveBindingDoctorContext {
                    is_exclusive: true,
                    stream_has_checkpoint: durable_stream
                        .is_some_and(|s| s.committed_cursor.is_some() || s.last_committed_seq > 0),
                    stream_gap_detected: durable_stream.is_some_and(|s| s.gap_detected),
                    stream_halted: live_stream.is_some_and(|s| s.halted),
                    source_error_code: live_stream
                        .and_then(|s| s.last_error_code)
                        .map(str::to_owned),
                    target_backpressure,
                    pending_delivery_count: pending_summary.map_or(0, |p| p.pending_count),
                    recent_attach_error_code: recent_errors.get(&binding.spec.binding_id).cloned(),
                },
            );
        }
        out
    }

    /// Build full sanitized daemon-wide exclusive source diagnostics for
    /// `GET /api/control/runtime/status` and `holon daemon status`.
    /// Never includes credentials, subscription arguments, raw cursors, raw
    /// upstream error messages, or raw event payloads.
    pub(crate) async fn build_diagnostics(
        &self,
        host: &RuntimeHost,
    ) -> anyhow::Result<ExclusiveEventSourcesStatus> {
        let (limits, persisted_streams, pending_summaries, all_bindings) = host
            .with_inbox(|store| {
                let limits = store.inbox_config().clone();
                let streams = store.list_source_streams()?;
                let pending = store.summarize_pending_source_deliveries(None, None)?;
                let bindings = store.list_all_bindings_by_kind(BindingKind::McpSubscription)?;
                Ok((limits, streams, pending, bindings))
            })
            .await?;

        let live_snapshot: SourceHostDiagnosticsSnapshot = match self.existing_manager() {
            Some(manager) => manager.diagnostics_snapshot().await,
            None => SourceHostDiagnosticsSnapshot {
                hosts: Vec::new(),
                recent_binding_errors: Vec::new(),
            },
        };

        let hosts: Vec<ExclusiveHostStatus> = live_snapshot
            .hosts
            .iter()
            .map(|h| ExclusiveHostStatus {
                exclusive_host_key: h.exclusive_host_key.as_str().to_owned(),
                trusted_provider_id: h.trusted_provider_id.clone(),
                state: match h.state {
                    HostLifecycleState::Active => "active".to_owned(),
                    HostLifecycleState::StopUnconfirmed => "stop_unconfirmed".to_owned(),
                },
                fence_failed: h.fence_failed,
                active_stream_count: h.streams.len(),
                active_subscriber_count: h.streams.iter().map(|s| s.active_subscribers).sum(),
            })
            .collect();

        let mut live_stream_map: HashMap<
            String,
            (
                &source_host::HostDiagnosticsSnapshot,
                &source_host::StreamDiagnosticsSnapshot,
            ),
        > = HashMap::new();
        for h in &live_snapshot.hosts {
            for s in &h.streams {
                live_stream_map.insert(s.stream_key.as_str().to_owned(), (h, s));
            }
        }

        let mut persisted_stream_map: HashMap<String, SourceStream> = persisted_streams
            .into_iter()
            .map(|s| (s.stream_key.clone(), s))
            .collect();

        let mut stream_keys: BTreeSet<String> = persisted_stream_map.keys().cloned().collect();
        stream_keys.extend(live_stream_map.keys().cloned());

        let mut streams = Vec::with_capacity(stream_keys.len());
        for key in stream_keys {
            let durable = persisted_stream_map.remove(&key);
            let live = live_stream_map.get(&key).copied();
            let runtime_metrics = self.metrics.stream_metrics(&key);

            let (exclusive_host_key, trusted_provider_id, recovery_mode, stream_generation) =
                match (&durable, live) {
                    (Some(d), Some((_, l))) => (
                        d.exclusive_host_key.clone(),
                        d.trusted_provider_id.clone(),
                        recovery_mode_label(d.recovery_mode).to_owned(),
                        l.stream_generation.max(d.stream_generation),
                    ),
                    (Some(d), None) => (
                        d.exclusive_host_key.clone(),
                        d.trusted_provider_id.clone(),
                        recovery_mode_label(d.recovery_mode).to_owned(),
                        d.stream_generation,
                    ),
                    (None, Some((h, l))) => (
                        h.exclusive_host_key.as_str().to_owned(),
                        h.trusted_provider_id.clone(),
                        wire_recovery_mode_label(l.recovery_mode).to_owned(),
                        l.stream_generation,
                    ),
                    (None, None) => continue,
                };

            let last_gap = durable.as_ref().and_then(|d| d.last_gap.as_ref());
            streams.push(ExclusiveStreamStatus {
                stream_key: key,
                exclusive_host_key,
                trusted_provider_id,
                recovery_mode,
                active: live.is_some_and(|(_, l)| !l.halted),
                stream_generation,
                active_subscribers: live.map_or(0, |(_, l)| l.active_subscribers),
                collected_events: runtime_metrics.collected_events,
                deduped_events: runtime_metrics.deduped_events,
                conflict_quarantined_events: runtime_metrics.conflict_quarantined_events,
                matched_deliveries: runtime_metrics.matched_deliveries,
                delivered_entries: runtime_metrics.delivered_entries,
                committed_batches: live.map_or(0, |(_, l)| l.committed_batches),
                commit_failures: live.map_or(0, |(_, l)| l.commit_failures),
                conflict_count: live.map_or(0, |(_, l)| l.conflict_count),
                backpressure_pauses: live.map_or(0, |(_, l)| l.backpressure_pauses),
                discarded_late_batches: live.map_or(0, |(_, l)| l.discarded_late_batches),
                fenced_batches: live.map_or(0, |(_, l)| l.fenced_batches),
                pending_delivery_count: durable.as_ref().map_or(0, |d| d.pending_delivery_count),
                max_pending_deliveries_per_stream: limits.max_pending_deliveries_per_stream,
                pending_payload_bytes: durable.as_ref().map_or(0, |d| d.pending_payload_bytes),
                max_pending_payload_bytes_per_stream: limits.max_pending_payload_bytes_per_stream,
                source_dedup_count: durable.as_ref().map_or(0, |d| d.source_dedup_count),
                max_source_dedup_entries_per_stream: limits.max_source_dedup_entries_per_stream,
                has_committed_cursor: durable
                    .as_ref()
                    .is_some_and(|d| d.committed_cursor.is_some()),
                last_committed_seq: durable.as_ref().map_or(0, |d| d.last_committed_seq),
                last_committed_at: runtime_metrics.last_committed_at.or_else(|| {
                    durable
                        .as_ref()
                        .filter(|d| d.last_committed_seq > 0)
                        .map(|d| d.updated_at)
                }),
                gap_detected: durable.as_ref().is_some_and(|d| d.gap_detected),
                last_gap_kind: last_gap.map(|g| gap_kind_label(g.kind).to_owned()),
                last_gap_replayable: last_gap.map(|g| g.replayable),
                last_gap_reason: last_gap.map(|g| sanitized_gap_reason(g.kind).to_owned()),
                last_gap_observed_at: last_gap.map(|g| g.observed_at),
                backoff_active: live.is_some_and(|(_, l)| l.backoff_active),
                halted: live.is_some_and(|(_, l)| l.halted),
                connection_error_code: live.and_then(|(_, l)| l.last_error_code).map(str::to_owned),
            });
        }

        let stream_status_by_key: HashMap<&str, &ExclusiveStreamStatus> =
            streams.iter().map(|s| (s.stream_key.as_str(), s)).collect();

        let mut pending_by_binding: HashMap<(String, u64), BindingPendingSummary> = HashMap::new();
        for p in pending_summaries {
            pending_by_binding.insert((p.binding_id.clone(), p.binding_generation), p);
        }

        let recent_error_map: HashMap<&str, &str> = live_snapshot
            .recent_binding_errors
            .iter()
            .map(|e| (e.binding_id.as_str(), e.error_code))
            .collect();

        let mut bindings = Vec::new();
        for binding in all_bindings {
            let parsed = serde_json::from_value::<PersistedMcpSubscriptionConfig>(
                binding.spec.config.clone(),
            )
            .ok();
            let pending =
                pending_by_binding.get(&(binding.spec.binding_id.clone(), binding.generation));
            let active_stream_key = match self.existing_manager() {
                Some(manager) => manager
                    .binding_stream_key(&binding.spec.binding_id)
                    .await
                    .map(|k| k.as_str().to_owned()),
                None => None,
            };
            let stream_key = active_stream_key
                .or_else(|| {
                    parsed
                        .as_ref()
                        .and_then(|p| p.exclusive.as_ref().map(|e| e.stream_key.clone()))
                })
                .or_else(|| pending.map(|p| p.stream_key.clone()));

            let is_exclusive =
                stream_key.is_some() || parsed.as_ref().is_some_and(|p| p.exclusive.is_some());
            if !is_exclusive {
                continue;
            }

            let stream_status = stream_key
                .as_deref()
                .and_then(|k| stream_status_by_key.get(k).copied());
            let delivery_error_code = pending
                .and_then(|p| p.head_last_error.as_deref())
                .map(sanitize_delivery_error_code)
                .or_else(|| {
                    binding
                        .last_error
                        .as_deref()
                        .and_then(sanitize_binding_delivery_error_code)
                });
            let connection_has_error = !matches!(
                binding.spec.status,
                BindingStatus::Paused | BindingStatus::Revoked
            ) && stream_status
                .is_some_and(|s| s.halted || s.backoff_active || s.connection_error_code.is_some());
            let has_config_error = recent_error_map.contains_key(binding.spec.binding_id.as_str())
                && binding.spec.status == BindingStatus::Degraded;
            let failure_scope = if delivery_error_code.is_some() {
                "subscription_delivery"
            } else if connection_has_error {
                "source_connection"
            } else if has_config_error {
                "subscription_configuration"
            } else if binding.spec.status == BindingStatus::Degraded {
                "subscription_delivery"
            } else {
                "none"
            };

            bindings.push(ExclusiveBindingStatus {
                binding_id: binding.spec.binding_id.clone(),
                stream_key,
                binding_generation: binding.generation,
                status: binding_status_label(binding.spec.status).to_owned(),
                failure_scope: failure_scope.to_owned(),
                pending_delivery_count: pending.map_or(0, |p| p.pending_count),
                delivered_entries: self
                    .metrics
                    .binding_delivered_count(&binding.spec.binding_id),
                delivery_attempts: pending.map_or(0, |p| p.head_attempts),
                delivery_error_code,
                next_retry_at: pending.and_then(|p| p.head_next_retry_at),
                gap_detected: binding.gap_detected || stream_status.is_some_and(|s| s.gap_detected),
            });
        }

        let recent_binding_errors = live_snapshot
            .recent_binding_errors
            .into_iter()
            .map(|e| ExclusiveBindingErrorRecord {
                binding_id: e.binding_id,
                error_code: e.error_code.to_owned(),
            })
            .collect();

        Ok(ExclusiveEventSourcesStatus {
            hosts,
            streams,
            bindings,
            recent_binding_errors,
        })
    }
}

struct RuntimeConnectOptionsProvider {
    host: RuntimeHost,
}

#[async_trait]
impl McpConnectOptionsProvider for RuntimeConnectOptionsProvider {
    async fn connect_options(
        &self,
        connector_id: &str,
    ) -> Result<McpConnectOptions, SourceHostError> {
        let cfg = load_effective_mcp_config(&self.host)
            .map_err(|_| SourceHostError::AuthorizationUnavailable)?;
        let Some(installation) = cfg.instances.get(connector_id) else {
            return Err(SourceHostError::AuthorizationDenied {
                reason: "connector installation not found",
            });
        };
        if !installation.enabled || !installation.transport.launch_permitted() {
            return Err(SourceHostError::AuthorizationDenied {
                reason: "connector installation disabled or launch not permitted",
            });
        }
        build_connect_options(
            &self.host.config().home_dir,
            connector_id,
            installation,
            self.host.inner.mcp_host.credential_lock.clone(),
        )
        .await
        .map_err(|_| SourceHostError::ResolveFailed {
            code: "AUTHENTICATION_FAILED",
            json_rpc_code: None,
        })
    }
}

struct RuntimeSubscriptionAuthorizer {
    host: RuntimeHost,
}

#[async_trait]
impl SubscriptionAuthorizer for RuntimeSubscriptionAuthorizer {
    async fn check_authorization(
        &self,
        _binding_id: &str,
        owner_agent_id: &str,
        connector_id: &str,
        event_name: &str,
        delivery_mode: &str,
    ) -> AuthorizationDecision {
        match check_agent_alive(&self.host, owner_agent_id) {
            Ok(true) => {}
            Ok(false) => {
                return AuthorizationDecision::Denied {
                    reason: "owner agent is not active",
                };
            }
            Err(()) => return AuthorizationDecision::Unavailable,
        }
        let cfg = match load_effective_mcp_config(&self.host) {
            Ok(cfg) => cfg,
            Err(_) => return AuthorizationDecision::Unavailable,
        };
        let resolved = match cfg.resolve_event_binding(
            owner_agent_id,
            Some(connector_id),
            event_name,
            &Map::new(),
        ) {
            Ok(resolved) => resolved,
            Err(_) => {
                return AuthorizationDecision::Denied {
                    reason: "grant removed or installation unavailable",
                };
            }
        };
        if !resolved.installation.enabled
            || !resolved.installation.transport.launch_permitted()
            || !resolved.allows_delivery(delivery_mode)
        {
            return AuthorizationDecision::Denied {
                reason: "installation disabled or delivery mode not granted",
            };
        }
        let mut hasher = Sha256::new();
        for part in [owner_agent_id, connector_id, event_name, delivery_mode] {
            hasher.update((part.len() as u64).to_le_bytes());
            hasher.update(part.as_bytes());
        }
        AuthorizationDecision::Authorized {
            grant_digest: format!("sha256:{:x}", hasher.finalize()),
        }
    }
}

struct InboxStreamProgressStore {
    host: RuntimeHost,
    metrics: Arc<ExclusiveDispatchMetrics>,
    stream_leases: Arc<StdMutex<HashMap<String, ActiveLeaseTrack>>>,
    drain_notify: Arc<Notify>,
    manager_ref: Arc<OnceLock<Arc<ExclusiveSourceHostManager>>>,
}

#[async_trait]
impl StreamProgressStore for InboxStreamProgressStore {
    async fn acquire_stream_lease(
        &self,
        spec: &StreamLeaseSpec,
    ) -> Result<StreamLeaseState, StreamProgressError> {
        let recovery_mode = map_recovery_mode(spec.recovery_mode)
            .map_err(|e| StreamProgressError::Fatal(e.to_string()))?;
        let stream_key = spec.stream_key.as_str().to_owned();
        let host_key = spec.exclusive_host_key.as_str().to_owned();
        let provider_id = spec.trusted_provider_id.clone();
        let scope_digest = spec.intake_scope_digest.clone();
        let now = Utc::now();

        let acquired = self
            .host
            .with_inbox(move |store| {
                let spec = SourceStreamSpec {
                    stream_key: &stream_key,
                    exclusive_host_key: &host_key,
                    trusted_provider_id: &provider_id,
                    recovery_mode,
                    intake_scope_digest: &scope_digest,
                };
                store.acquire_source_stream_generation(&spec, now)
            })
            .await
            .map_err(map_inbox_progress_error)?;

        self.stream_leases.lock().unwrap().insert(
            acquired.stream_key.clone(),
            ActiveLeaseTrack {
                stream_generation: acquired.stream_generation,
                lease_token: acquired.lease_token.clone(),
                last_committed_seq: acquired.last_committed_seq,
            },
        );

        Ok(StreamLeaseState {
            stream_key: spec.stream_key.clone(),
            exclusive_host_key: spec.exclusive_host_key.clone(),
            trusted_provider_id: spec.trusted_provider_id.clone(),
            recovery_mode: spec.recovery_mode,
            intake_scope_digest: spec.intake_scope_digest.clone(),
            stream_generation: acquired.stream_generation,
            lease_token: acquired.lease_token,
            committed_cursor: acquired.committed_cursor,
        })
    }

    async fn fence_stream(
        &self,
        stream_key: &StreamKey,
        expected_generation: u64,
    ) -> Result<u64, StreamProgressError> {
        let key = stream_key.as_str().to_owned();
        let now = Utc::now();
        let updated = self
            .host
            .with_inbox(move |store| {
                store.advance_source_stream_generation(&key, expected_generation, now)
            })
            .await
            .map_err(map_inbox_progress_error)?;
        self.stream_leases
            .lock()
            .unwrap()
            .remove(stream_key.as_str());
        Ok(updated.stream_generation)
    }

    async fn read_committed_cursor(
        &self,
        stream_key: &StreamKey,
    ) -> Result<Option<String>, StreamProgressError> {
        let key = stream_key.as_str().to_owned();
        let stream = self
            .host
            .with_inbox(move |store| store.get_source_stream(&key))
            .await
            .map_err(map_inbox_progress_error)?;
        Ok(stream.and_then(|s| s.committed_cursor))
    }

    async fn commit_batch(
        &self,
        request: StreamBatchCommitRequest,
    ) -> Result<StreamCommitOutcome, StreamProgressError> {
        let stream_key_str = request.stream_key.as_str().to_owned();
        let tracked = self
            .stream_leases
            .lock()
            .unwrap()
            .get(&stream_key_str)
            .cloned();
        let expected_last_committed_seq = match tracked {
            Some(track) if track.stream_generation != request.stream_generation => {
                return Err(StreamProgressError::StaleGeneration {
                    expected: track.stream_generation,
                    supplied: request.stream_generation,
                });
            }
            Some(track) if track.lease_token != request.lease_token => {
                return Err(StreamProgressError::StaleLeaseToken);
            }
            Some(track) => track.last_committed_seq,
            None => return Err(StreamProgressError::StaleLeaseToken),
        };

        let host = self.host.clone();
        let now = Utc::now();
        let stream_key_for_tx = stream_key_str.clone();
        let batch_result = self
            .host
            .with_inbox(move |store| {
                let config_path = persisted_config_path(&host.config().home_dir);
                with_persisted_config_read_lock(&config_path, || {
                    commit_source_batch_tx(&host, store, &request, expected_last_committed_seq, now)
                })
                .map_err(|_| {
                    InboxError::Invalid("failed to lock MCP configuration for exclusive commit")
                })?
            })
            .await;

        match batch_result {
            Ok(TxCommitResult::Committed {
                stream,
                events,
                detach_bindings,
            }) => {
                {
                    let mut leases = self.stream_leases.lock().unwrap();
                    if let Some(track) = leases.get_mut(&stream_key_for_tx) {
                        if track.stream_generation == stream.stream_generation
                            && track.lease_token == stream.lease_token
                        {
                            track.last_committed_seq = stream.last_committed_seq;
                        }
                    }
                }
                self.metrics.record_commit(&stream_key_for_tx, &events, now);
                spawn_detach_bindings(self.manager_ref.clone(), detach_bindings);
                if stream.pending_delivery_count > 0 {
                    self.drain_notify.notify_one();
                }
                Ok(StreamCommitOutcome::Committed {
                    committed_cursor: stream.committed_cursor,
                })
            }
            Ok(TxCommitResult::LiveOnlyOverflow {
                stream,
                detach_bindings,
            }) => {
                {
                    let mut leases = self.stream_leases.lock().unwrap();
                    if let Some(track) = leases.get_mut(&stream_key_for_tx) {
                        if track.stream_generation == stream.stream_generation
                            && track.lease_token == stream.lease_token
                        {
                            track.last_committed_seq = stream.last_committed_seq;
                        }
                    }
                }
                self.metrics.record_overflow_commit(&stream_key_for_tx, now);
                spawn_detach_bindings(self.manager_ref.clone(), detach_bindings);
                if stream.pending_delivery_count > 0 {
                    self.drain_notify.notify_one();
                }
                Ok(StreamCommitOutcome::Committed {
                    committed_cursor: stream.committed_cursor,
                })
            }
            Ok(TxCommitResult::OffsetBackpressure { detach_bindings }) => {
                spawn_detach_bindings(self.manager_ref.clone(), detach_bindings);
                self.drain_notify.notify_one();
                Ok(StreamCommitOutcome::BackpressurePause {
                    retry_after: Some(OFFSET_BACKPRESSURE_RETRY_AFTER),
                })
            }
            Ok(TxCommitResult::NoActiveParticipants {
                detach_bindings,
                saw_upgraded_participant,
            }) => {
                spawn_detach_bindings(self.manager_ref.clone(), detach_bindings);
                if saw_upgraded_participant || self.manager_ref.get().is_some() {
                    Ok(StreamCommitOutcome::RetryParticipantsChanged {
                        retry_after: Some(Duration::from_millis(25)),
                    })
                } else {
                    Err(StreamProgressError::StaleLeaseToken)
                }
            }
            Err(error) => Err(map_inbox_progress_error(error)),
        }
    }
}

enum TxCommitResult {
    Committed {
        stream: SourceStream,
        events: Vec<SourceEventCommitOutcome>,
        detach_bindings: Vec<(String, u64)>,
    },
    LiveOnlyOverflow {
        stream: SourceStream,
        detach_bindings: Vec<(String, u64)>,
    },
    OffsetBackpressure {
        detach_bindings: Vec<(String, u64)>,
    },
    NoActiveParticipants {
        detach_bindings: Vec<(String, u64)>,
        saw_upgraded_participant: bool,
    },
}

struct VerifiedParticipant {
    snapshot: source_host::ActiveSubscriptionSnapshot,
    transport_kind: &'static str,
    filters: BindingFilters,
}

struct OwnedPreparedTarget {
    owner_agent_id: String,
    binding_id: String,
    binding_generation: u64,
    source: String,
    event_name: String,
    subject: Option<String>,
    group_key: Option<String>,
    wake_class: WakeClass,
    summary: String,
    provenance: Value,
    projected_hints: Value,
}

struct OwnedPreparedEvent {
    source_event_id: String,
    event_type: String,
    occurred_at: DateTime<Utc>,
    entity_key: Option<String>,
    operation_key: Option<String>,
    payload_bytes: Vec<u8>,
    targets: Vec<OwnedPreparedTarget>,
}

fn commit_source_batch_tx(
    host: &RuntimeHost,
    store: &mut holon_inbox::InboxStore,
    request: &StreamBatchCommitRequest,
    expected_last_committed_seq: u64,
    now: DateTime<Utc>,
) -> holon_inbox::Result<TxCommitResult> {
    let mut verified_participants = Vec::with_capacity(request.participants.len());
    let mut detach_bindings = Vec::new();
    let mut saw_upgraded_participant = false;

    for snapshot in &request.participants {
        let scope = BindingScope {
            owner_agent_id: &snapshot.owner_agent_id,
            binding_id: &snapshot.binding_id,
            generation: snapshot.binding_generation,
        };
        let binding = match store.get_binding(&snapshot.owner_agent_id, &snapshot.binding_id) {
            Ok(Some(binding))
                if binding.spec.kind == BindingKind::McpSubscription
                    && binding.generation == snapshot.binding_generation
                    && matches!(
                        binding.spec.status,
                        BindingStatus::Active | BindingStatus::Degraded
                    ) =>
            {
                binding
            }
            Ok(Some(binding))
                if binding.spec.kind == BindingKind::McpSubscription
                    && binding.generation > snapshot.binding_generation
                    && matches!(
                        binding.spec.status,
                        BindingStatus::Opening | BindingStatus::Active | BindingStatus::Degraded
                    ) =>
            {
                // Binding was upgraded to a newer generation (e.g., filter edit) while
                // this batch was in flight. Queue an Exact-fenced detach for the stale
                // generation: if the new generation already attached, Exact fence is a
                // no-op; if replacement attach failed, it cleans up the orphaned old
                // subscriber instead of leaving a retry loop.
                saw_upgraded_participant = true;
                detach_bindings.push((snapshot.binding_id.clone(), snapshot.binding_generation));
                continue;
            }
            Ok(_) | Err(InboxError::ScopeMismatch) => {
                detach_bindings.push((snapshot.binding_id.clone(), snapshot.binding_generation));
                continue;
            }
            Err(err) => return Err(err),
        };

        let Ok(sub_cfg) =
            serde_json::from_value::<PersistedMcpSubscriptionConfig>(binding.spec.config.clone())
        else {
            detach_bindings.push((snapshot.binding_id.clone(), snapshot.binding_generation));
            continue;
        };

        if !sub_cfg
            .exclusive
            .as_ref()
            .is_some_and(|meta| meta.stream_key == request.stream_key.as_str())
        {
            let _ = store.invalidate_binding_pending_source_deliveries(scope, now);
            detach_bindings.push((snapshot.binding_id.clone(), snapshot.binding_generation));
            continue;
        }

        if sub_cfg.expires_at.is_some_and(|ttl| ttl <= now) {
            let _ = store.retire_mcp_subscription_binding(
                scope,
                Some(BindingStopReason::Expired),
                None,
                now,
            );
            detach_bindings.push((snapshot.binding_id.clone(), snapshot.binding_generation));
            continue;
        }

        match check_agent_alive(host, &snapshot.owner_agent_id) {
            Ok(true) => {}
            Ok(false) => {
                let _ = store.invalidate_binding_pending_source_deliveries(scope, now);
                let _ = store.retire_mcp_subscription_binding(
                    scope,
                    Some(BindingStopReason::AuthorizationRevoked),
                    Some("revoked: owner agent is not active"),
                    now,
                );
                detach_bindings.push((snapshot.binding_id.clone(), snapshot.binding_generation));
                continue;
            }
            Err(()) => return Err(InboxError::Invalid(AUTHORIZATION_UNAVAILABLE)),
        }

        let installation = match authorize_subscription(host, &snapshot.owner_agent_id, &sub_cfg) {
            Ok(inst) if inst.enabled && inst.transport.launch_permitted() => inst,
            Ok(_) => {
                let _ = store.invalidate_binding_pending_source_deliveries(scope, now);
                let _ = store.retire_mcp_subscription_binding(
                    scope,
                    Some(BindingStopReason::AuthorizationRevoked),
                    Some("revoked: installation disabled"),
                    now,
                );
                detach_bindings.push((snapshot.binding_id.clone(), snapshot.binding_generation));
                continue;
            }
            Err(AuthorizationError::Revoked(reason)) => {
                let _ = store.invalidate_binding_pending_source_deliveries(scope, now);
                let _ = store.retire_mcp_subscription_binding(
                    scope,
                    Some(BindingStopReason::AuthorizationRevoked),
                    Some(reason),
                    now,
                );
                detach_bindings.push((snapshot.binding_id.clone(), snapshot.binding_generation));
                continue;
            }
            Err(AuthorizationError::Unavailable) => {
                return Err(InboxError::Invalid(AUTHORIZATION_UNAVAILABLE));
            }
        };

        let filters = BindingFilters::from_config(&binding.spec.config)?;
        verified_participants.push(VerifiedParticipant {
            snapshot: snapshot.clone(),
            transport_kind: transport_kind_label(&installation.transport),
            filters,
        });
    }

    if verified_participants.is_empty() {
        return Ok(TxCommitResult::NoActiveParticipants {
            detach_bindings,
            saw_upgraded_participant,
        });
    }

    let mut prepared_events = Vec::with_capacity(request.batch.events.len());
    for event in &request.batch.events {
        let occurred_at = DateTime::parse_from_rfc3339(&event.timestamp)
            .map(|dt| dt.to_utc())
            .map_err(|_| InboxError::Invalid("invalid collected event timestamp"))?;
        let payload_bytes = serde_json::to_vec(&event.payload)
            .map_err(|_| InboxError::Invalid("failed to serialize collected event payload"))?;
        let business_keys =
            BusinessKeys::from_plugin(event.entity_key.as_deref(), event.operation_key.as_deref());

        let mut targets = Vec::new();
        for participant in &verified_participants {
            // Condition 3: descriptor eligibility.
            if !event
                .eligible_descriptors
                .iter()
                .any(|d| d == &participant.snapshot.event_name)
            {
                continue;
            }
            // Condition 4: compiled bounded routing predicate (fail-closed on missing fields).
            if !eval_route_predicate(&participant.snapshot.route, &event.routing_keys) {
                continue;
            }
            let target = project_target(event, participant);
            // Condition 5: local Holon `filters.receive` accepts the projected event.
            let projected_incoming = IncomingEvent {
                external_event_id: Some(event.source_event_id.as_str()),
                business_keys,
                source: target.source.as_str(),
                event_name: target.event_name.as_str(),
                subject: target.subject.as_deref(),
                group_key: target.group_key.as_deref(),
                wake_class: target.wake_class,
                summary: target.summary.as_str(),
                provenance: &target.provenance,
                occurred_at,
                payload: Some(IncomingPayload {
                    content_type: "application/json",
                    bytes: payload_bytes.as_slice(),
                }),
            };
            if !participant.filters.receives(projected_incoming) {
                continue;
            }
            targets.push(target);
        }

        prepared_events.push(OwnedPreparedEvent {
            source_event_id: event.source_event_id.clone(),
            event_type: event.event_type.clone(),
            occurred_at,
            entity_key: event.entity_key.clone(),
            operation_key: event.operation_key.clone(),
            payload_bytes,
            targets,
        });
    }

    let gap = match &request.batch.gap {
        Some(gap) => Some(map_source_gap(gap)?),
        None => None,
    };
    let cursor = match &request.cursor_transition {
        StreamCursorTransition::Unchanged => CursorUpdate::Unchanged,
        StreamCursorTransition::Clear => CursorUpdate::Clear,
        StreamCursorTransition::Set(value) => CursorUpdate::Set(value.as_str()),
    };

    let participant_scopes: Vec<BindingScope<'_>> = verified_participants
        .iter()
        .map(|p| BindingScope {
            owner_agent_id: p.snapshot.owner_agent_id.as_str(),
            binding_id: p.snapshot.binding_id.as_str(),
            generation: p.snapshot.binding_generation,
        })
        .collect();

    let target_slices: Vec<Vec<SourcePendingTarget<'_>>> = prepared_events
        .iter()
        .map(|ev| {
            ev.targets
                .iter()
                .map(|t| SourcePendingTarget {
                    binding: BindingScope {
                        owner_agent_id: t.owner_agent_id.as_str(),
                        binding_id: t.binding_id.as_str(),
                        generation: t.binding_generation,
                    },
                    source: t.source.as_str(),
                    event_name: t.event_name.as_str(),
                    subject: t.subject.as_deref(),
                    group_key: t.group_key.as_deref(),
                    wake_class: t.wake_class,
                    summary: t.summary.as_str(),
                    provenance: &t.provenance,
                    projected_hints: Some(&t.projected_hints),
                })
                .collect()
        })
        .collect();

    let batch_events: Vec<SourceBatchEvent<'_>> = prepared_events
        .iter()
        .zip(target_slices.iter())
        .map(|(ev, targets)| SourceBatchEvent {
            source_event_id: ev.source_event_id.as_str(),
            event_type: ev.event_type.as_str(),
            occurred_at: ev.occurred_at,
            business_keys: BusinessKeys::from_plugin(
                ev.entity_key.as_deref(),
                ev.operation_key.as_deref(),
            ),
            payload: IncomingPayload {
                content_type: "application/json",
                bytes: ev.payload_bytes.as_slice(),
            },
            targets: targets.as_slice(),
        })
        .collect();

    let commit = SourceBatchCommit {
        stream_key: request.stream_key.as_str(),
        stream_generation: request.stream_generation,
        lease_token: request.lease_token.as_str(),
        expected_committed_cursor: request.request_cursor.as_deref(),
        expected_last_committed_seq,
        participants: &participant_scopes,
        events: &batch_events,
        cursor,
        gap: gap.as_ref(),
    };

    match store.commit_source_batch(&commit, now) {
        Ok(SourceBatchCommitOutcome::Committed { stream, events }) => {
            Ok(TxCommitResult::Committed {
                stream,
                events,
                detach_bindings,
            })
        }
        Ok(SourceBatchCommitOutcome::LiveOnlyBackpressureOverflow { stream, .. }) => {
            Ok(TxCommitResult::LiveOnlyOverflow {
                stream,
                detach_bindings,
            })
        }
        Err(InboxError::SourceBackpressure(_)) => {
            Ok(TxCommitResult::OffsetBackpressure { detach_bindings })
        }
        Err(err) => Err(err),
    }
}

fn project_target(
    event: &CollectedEvent,
    participant: &VerifiedParticipant,
) -> OwnedPreparedTarget {
    let base: Option<&EventInboxHints> = event.inbox_hints.as_ref();
    let desc: Option<&EventInboxHints> = event
        .descriptor_hints
        .as_ref()
        .and_then(|m| m.get(&participant.snapshot.event_name));

    let subject = desc
        .and_then(|h| h.subject.as_deref())
        .or_else(|| base.and_then(|h| h.subject.as_deref()))
        .map(|s| truncate_chars(s.trim(), MAX_LABEL_CHARS))
        .filter(|s| !s.is_empty());

    let group_key = desc
        .and_then(|h| h.group_key.as_deref())
        .or_else(|| base.and_then(|h| h.group_key.as_deref()))
        .map(|s| truncate_chars(s.trim(), MCP_GROUP_KEY_MAX_CHARS))
        .filter(|s| !s.is_empty());

    let wake_class = match desc
        .and_then(|h| h.wake_class)
        .or_else(|| base.and_then(|h| h.wake_class))
    {
        Some(EventWakeClass::Immediate) => WakeClass::Immediate,
        Some(EventWakeClass::RecordOnly) => WakeClass::RecordOnly,
        _ => WakeClass::Windowed,
    };

    let terminal = desc
        .and_then(|h| h.lifecycle)
        .or_else(|| base.and_then(|h| h.lifecycle))
        .is_some_and(|l| l.terminal);

    let summary = desc
        .and_then(|h| h.summary.as_deref())
        .or_else(|| base.and_then(|h| h.summary.as_deref()))
        .map(|s| truncate_chars(s.trim(), MAX_SUMMARY_CHARS))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            truncate_chars(
                &format!(
                    "{} ({})",
                    participant.snapshot.event_name, event.source_event_id
                ),
                MAX_SUMMARY_CHARS,
            )
        });

    // Strict trust boundary: provenance and authority_class are always host-owned;
    // routingKeys, target lists, other bindings, and stream cursors are never included.
    let provenance = json!({
        "authority_class": "integration_signal",
        "kind": "mcp_event",
        "connector_id": participant.snapshot.connector_id,
        "transport": participant.transport_kind,
        "event_name": participant.snapshot.event_name,
        "terminal": terminal,
    });
    let projected_hints = json!({ "terminal": terminal });

    OwnedPreparedTarget {
        owner_agent_id: participant.snapshot.owner_agent_id.clone(),
        binding_id: participant.snapshot.binding_id.clone(),
        binding_generation: participant.snapshot.binding_generation,
        source: format!("mcp:{}", participant.snapshot.connector_id),
        event_name: participant.snapshot.event_name.clone(),
        subject,
        group_key,
        wake_class,
        summary,
        provenance,
        projected_hints,
    }
}

async fn run_delivery_drainer(
    host: RuntimeHost,
    notify: Arc<Notify>,
    cancel: CancellationToken,
    metrics: Arc<ExclusiveDispatchMetrics>,
    manager_ref: Arc<OnceLock<Arc<ExclusiveSourceHostManager>>>,
) {
    let mut sweep = tokio::time::interval(DELIVERY_DRAIN_SWEEP_INTERVAL);
    sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            _ = notify.notified() => {}
            _ = sweep.tick() => {}
        }
        if cancel.is_cancelled() {
            break;
        }
        if let Err(error) = drain_due_deliveries_once(&host, &cancel, &metrics, &manager_ref).await
        {
            warn!(%error, "exclusive inbox pending delivery drain sweep failed");
        }
    }
    debug!("exclusive inbox pending delivery drainer exited");
}

async fn drain_due_deliveries_once(
    host: &RuntimeHost,
    cancel: &CancellationToken,
    metrics: &Arc<ExclusiveDispatchMetrics>,
    manager_ref: &Arc<OnceLock<Arc<ExclusiveSourceHostManager>>>,
) -> anyhow::Result<()> {
    for _ in 0..DELIVERY_DRAIN_MAX_ROUNDS_PER_SWEEP {
        if cancel.is_cancelled() {
            return Ok(());
        }
        let now = Utc::now();
        let due = host
            .with_inbox(move |store| {
                store.list_due_pending_source_deliveries(None, now, DELIVERY_DRAIN_PAGE_LIMIT)
            })
            .await?;
        if due.is_empty() {
            return Ok(());
        }

        let mut made_progress = false;
        let mut should_notify_wake = false;
        let mut detach_bindings = Vec::new();

        for pending in due {
            if cancel.is_cancelled() {
                break;
            }
            let auth_host = host.clone();
            let pending_clone = pending.clone();
            let attempt_now = Utc::now();
            let outcome = host
                .with_inbox(move |store| {
                    let config_path = persisted_config_path(&auth_host.config().home_dir);
                    with_persisted_config_read_lock(&config_path, || {
                        deliver_one_pending_tx(&auth_host, store, &pending_clone, attempt_now)
                    })
                    .map_err(|_| {
                        InboxError::Invalid("failed to lock MCP configuration for pending delivery")
                    })?
                })
                .await;

            match outcome {
                Ok(DeliverOneResult::Delivered {
                    inserted,
                    retired_terminal,
                }) => {
                    made_progress = true;
                    if inserted {
                        metrics.record_delivered(&pending.stream_key, &pending.binding_id);
                        should_notify_wake = true;
                    }
                    if retired_terminal {
                        detach_bindings
                            .push((pending.binding_id.clone(), pending.binding_generation));
                    }
                }
                Ok(DeliverOneResult::Invalidated { detach }) => {
                    made_progress = true;
                    if detach {
                        detach_bindings
                            .push((pending.binding_id.clone(), pending.binding_generation));
                    }
                }
                Ok(DeliverOneResult::ConflictQuarantined) => {
                    made_progress = true;
                }
                Ok(DeliverOneResult::Backpressure | DeliverOneResult::Deferred) => {}
                Err(error) => {
                    warn!(
                        binding_id = %pending.binding_id,
                        source_seq = pending.source_seq,
                        %error,
                        "exclusive pending delivery failed"
                    );
                }
            }
        }

        if should_notify_wake {
            host.notify_inbox_wake();
        }
        if !detach_bindings.is_empty() {
            spawn_detach_bindings(manager_ref.clone(), detach_bindings);
        }
        if !made_progress {
            break;
        }
    }
    Ok(())
}

enum DeliverOneResult {
    Delivered {
        inserted: bool,
        retired_terminal: bool,
    },
    Backpressure,
    Invalidated {
        detach: bool,
    },
    ConflictQuarantined,
    Deferred,
}

fn deliver_one_pending_tx(
    host: &RuntimeHost,
    store: &mut holon_inbox::InboxStore,
    pending: &holon_inbox::PendingSourceDelivery,
    now: DateTime<Utc>,
) -> holon_inbox::Result<DeliverOneResult> {
    let scope = BindingScope {
        owner_agent_id: &pending.owner_agent_id,
        binding_id: &pending.binding_id,
        generation: pending.binding_generation,
    };
    let key = PendingDeliveryKey {
        stream_key: &pending.stream_key,
        source_seq: pending.source_seq,
        binding: scope,
    };

    let binding = match store.get_binding(&pending.owner_agent_id, &pending.binding_id) {
        Ok(binding) => binding,
        Err(InboxError::ScopeMismatch) => None,
        Err(err) => return Err(err),
    };

    let mut revoke_reason: Option<(Option<BindingStopReason>, &'static str)> = None;
    let mut retire_on_terminal = false;
    let auth = match &binding {
        None => TargetAuthorizationCheck::Authorized,
        Some(b)
            if b.spec.kind != BindingKind::McpSubscription
                || b.generation != pending.binding_generation
                || b.spec.status == BindingStatus::Revoked =>
        {
            TargetAuthorizationCheck::Authorized
        }
        Some(b) if b.spec.status == BindingStatus::Paused => TargetAuthorizationCheck::Paused,
        Some(b) if b.spec.status == BindingStatus::Opening => {
            return Ok(DeliverOneResult::Deferred);
        }
        Some(b) => {
            match serde_json::from_value::<PersistedMcpSubscriptionConfig>(b.spec.config.clone()) {
                Err(_) => {
                    revoke_reason = Some((None, "revoked: invalid MCP subscription config"));
                    TargetAuthorizationCheck::Revoked
                }
                Ok(sub_cfg) => {
                    if !sub_cfg
                        .exclusive
                        .as_ref()
                        .is_some_and(|meta| meta.stream_key == pending.stream_key)
                    {
                        revoke_reason =
                            Some((None, "revoked: subscription moved off exclusive stream"));
                        TargetAuthorizationCheck::Revoked
                    } else if sub_cfg.expires_at.is_some_and(|ttl| ttl <= now) {
                        let _ = store.retire_mcp_subscription_binding(
                            scope,
                            Some(BindingStopReason::Expired),
                            None,
                            now,
                        );
                        return Ok(DeliverOneResult::Invalidated { detach: true });
                    } else {
                        retire_on_terminal = sub_cfg.retire_on_terminal;
                        match check_agent_alive(host, &pending.owner_agent_id) {
                            Ok(true) => match authorize_subscription(
                                host,
                                &pending.owner_agent_id,
                                &sub_cfg,
                            ) {
                                Ok(inst) if inst.enabled && inst.transport.launch_permitted() => {
                                    TargetAuthorizationCheck::Authorized
                                }
                                Ok(_) => {
                                    revoke_reason = Some((
                                        Some(BindingStopReason::AuthorizationRevoked),
                                        "revoked: installation disabled",
                                    ));
                                    TargetAuthorizationCheck::Revoked
                                }
                                Err(AuthorizationError::Revoked(reason)) => {
                                    revoke_reason = Some((
                                        Some(BindingStopReason::AuthorizationRevoked),
                                        reason,
                                    ));
                                    TargetAuthorizationCheck::Revoked
                                }
                                Err(AuthorizationError::Unavailable) => {
                                    return Ok(DeliverOneResult::Deferred);
                                }
                            },
                            Ok(false) => {
                                revoke_reason = Some((
                                    Some(BindingStopReason::AuthorizationRevoked),
                                    "revoked: owner agent is not active",
                                ));
                                TargetAuthorizationCheck::Revoked
                            }
                            Err(()) => return Ok(DeliverOneResult::Deferred),
                        }
                    }
                }
            }
        }
    };

    let backoff_ms = DELIVERY_BACKOFF_INITIAL_MS
        .saturating_mul(1u64 << pending.attempts.min(7))
        .min(DELIVERY_BACKOFF_MAX_MS);
    let retry_at = now
        .checked_add_signed(TimeDelta::milliseconds(backoff_ms as i64))
        .unwrap_or(now);

    match store.deliver_pending_source_delivery(key, auth, Some(retry_at), now) {
        Ok(PendingDeliveryOutcome::Delivered { receipt, .. }) => {
            let inserted = matches!(receipt, Receipt::Inserted(_));
            let terminal = pending
                .projected_hints
                .get("terminal")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut retired_terminal = false;
            if terminal && retire_on_terminal && !matches!(receipt, Receipt::Filtered) {
                let _ = store.retire_mcp_subscription_binding(
                    scope,
                    Some(BindingStopReason::RetiredOnTerminal),
                    None,
                    now,
                );
                retired_terminal = true;
            }
            Ok(DeliverOneResult::Delivered {
                inserted,
                retired_terminal,
            })
        }
        Ok(PendingDeliveryOutcome::TargetBackpressure { .. }) => Ok(DeliverOneResult::Backpressure),
        Ok(
            PendingDeliveryOutcome::DeferredPaused | PendingDeliveryOutcome::DeferredBackoff { .. },
        ) => Ok(DeliverOneResult::Deferred),
        Ok(PendingDeliveryOutcome::Invalidated { .. }) => {
            if let Some((stop_reason, reason)) = revoke_reason {
                let _ =
                    store.retire_mcp_subscription_binding(scope, stop_reason, Some(reason), now);
            }
            Ok(DeliverOneResult::Invalidated {
                detach: revoke_reason.is_some(),
            })
        }
        Ok(PendingDeliveryOutcome::ConflictQuarantined { .. }) => {
            Ok(DeliverOneResult::ConflictQuarantined)
        }
        Err(InboxError::PendingDeliveryNotFound | InboxError::OutOfOrderPendingDelivery { .. }) => {
            Ok(DeliverOneResult::Deferred)
        }
        Err(err) => Err(err),
    }
}

fn spawn_detach_bindings(
    manager_ref: Arc<OnceLock<Arc<ExclusiveSourceHostManager>>>,
    binding_ids: Vec<(String, u64)>,
) {
    if binding_ids.is_empty() {
        return;
    }
    let Some(manager) = manager_ref.get().cloned() else {
        return;
    };
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    tokio::spawn(async move {
        for (binding_id, expected_generation) in binding_ids {
            let _ = manager
                .remove_subscription_if_generation(&binding_id, expected_generation)
                .await;
        }
    });
}

pub(crate) fn check_agent_alive(host: &RuntimeHost, agent_id: &str) -> Result<bool, ()> {
    match host.agent_identity_record(agent_id) {
        Ok(Some(record)) if record.status == AgentRegistryStatus::Active => {}
        Ok(_) => return Ok(false),
        Err(_) => return Err(()),
    }
    match host.runtime_db().agent_states().latest(agent_id) {
        Ok(Some(state)) if state.status == AgentStatus::Stopped => Ok(false),
        Ok(_) => Ok(true),
        Err(_) => Err(()),
    }
}

pub(crate) fn metadata_from_validated(
    validated: &ValidatedExclusiveSource,
) -> PersistedExclusiveSubscriptionMetadata {
    PersistedExclusiveSubscriptionMetadata {
        exclusive_host_key: validated.exclusive_host_key.as_str().to_owned(),
        stream_key: validated.stream_key.as_str().to_owned(),
        trusted_provider_id: validated.trusted_provider_id.clone(),
        recovery_mode: wire_recovery_mode_label(validated.recovery_mode).to_owned(),
        intake_scope_digest: validated.intake_scope_digest.clone(),
        collection_path: Some(crate::mcp::ExclusiveCollectionPath::ResolveCollect),
        pre_migration_poll_interval_secs: None,
    }
}

fn map_recovery_mode(mode: EventRecoveryMode) -> Result<SourceRecoveryMode, SourceHostError> {
    match mode {
        EventRecoveryMode::Offset => Ok(SourceRecoveryMode::Offset),
        EventRecoveryMode::LiveOnly => Ok(SourceRecoveryMode::LiveOnly),
        _ => Err(SourceHostError::InvalidConsumptionDeclaration(
            "exclusive recovery mode must be offset or live_only",
        )),
    }
}

fn map_source_gap(gap: &EventStreamGap) -> holon_inbox::Result<SourceGap> {
    let kind = match gap.kind {
        EventGapKind::UpstreamRetentionExceeded => SourceGapKind::UpstreamRetentionExceeded,
        EventGapKind::LiveDisconnect => SourceGapKind::LiveDisconnect,
        EventGapKind::BufferOverflow => SourceGapKind::BufferOverflow,
        EventGapKind::ProcessRestart => SourceGapKind::ProcessRestart,
        EventGapKind::CursorExpired => SourceGapKind::CursorExpired,
        EventGapKind::HostBackpressureOverflow => SourceGapKind::HostBackpressureOverflow,
        _ => return Err(InboxError::Invalid("unsupported source gap kind")),
    };
    let observed_at = DateTime::parse_from_rfc3339(&gap.observed_at)
        .map(|dt| dt.to_utc())
        .map_err(|_| InboxError::Invalid("invalid source gap observed_at timestamp"))?;
    Ok(SourceGap {
        kind,
        replayable: gap.replayable,
        reason: gap.reason.clone(),
        since_cursor: gap.since_cursor.clone(),
        observed_at,
    })
}

fn map_inbox_progress_error(error: anyhow::Error) -> StreamProgressError {
    match error.downcast_ref::<InboxError>() {
        Some(InboxError::StaleStreamGeneration { expected, supplied }) => {
            StreamProgressError::StaleGeneration {
                expected: *expected,
                supplied: *supplied,
            }
        }
        Some(InboxError::StaleStreamLease | InboxError::StaleStreamCursor) => {
            StreamProgressError::StaleLeaseToken
        }
        Some(InboxError::StaleStreamSequence { .. }) => StreamProgressError::StaleLeaseToken,
        Some(InboxError::SourceStreamConflict(reason)) => {
            StreamProgressError::Conflict((*reason).to_owned())
        }
        Some(InboxError::Invalid(reason)) if *reason == AUTHORIZATION_UNAVAILABLE => {
            StreamProgressError::Transient((*reason).to_owned())
        }
        Some(InboxError::Invalid(reason)) => StreamProgressError::Fatal((*reason).to_owned()),
        _ => StreamProgressError::Transient(error.to_string()),
    }
}

fn transport_kind_label(transport: &ConnectorTransportConfigFile) -> &'static str {
    match transport {
        ConnectorTransportConfigFile::Stdio { .. } => "stdio",
        ConnectorTransportConfigFile::StreamableHttp { .. } => "streamable_http",
        ConnectorTransportConfigFile::Package { .. } => "package",
        ConnectorTransportConfigFile::Openapi { .. } => "openapi",
        ConnectorTransportConfigFile::Graphql { .. } => "graphql",
        ConnectorTransportConfigFile::Jsonrpc { .. } => "jsonrpc",
    }
}

fn recovery_mode_label(mode: SourceRecoveryMode) -> &'static str {
    match mode {
        SourceRecoveryMode::Offset => "offset",
        SourceRecoveryMode::LiveOnly => "live_only",
    }
}

fn wire_recovery_mode_label(mode: EventRecoveryMode) -> &'static str {
    match mode {
        EventRecoveryMode::Offset => "offset",
        EventRecoveryMode::LiveOnly => "live_only",
        EventRecoveryMode::CursorReplay => "cursor_replay",
        _ => "unknown",
    }
}

fn gap_kind_label(kind: SourceGapKind) -> &'static str {
    match kind {
        SourceGapKind::UpstreamRetentionExceeded => "upstream_retention_exceeded",
        SourceGapKind::LiveDisconnect => "live_disconnect",
        SourceGapKind::BufferOverflow => "buffer_overflow",
        SourceGapKind::ProcessRestart => "process_restart",
        SourceGapKind::CursorExpired => "cursor_expired",
        SourceGapKind::HostBackpressureOverflow => "host_backpressure_overflow",
    }
}

fn sanitized_gap_reason(kind: SourceGapKind) -> &'static str {
    match kind {
        SourceGapKind::UpstreamRetentionExceeded => "upstream_retention_exceeded",
        SourceGapKind::LiveDisconnect => "live_connection_disconnected",
        SourceGapKind::BufferOverflow => "upstream_buffer_overflow",
        SourceGapKind::ProcessRestart => "plugin_process_restarted",
        SourceGapKind::CursorExpired => "upstream_cursor_expired",
        SourceGapKind::HostBackpressureOverflow => "host_staging_capacity_exceeded",
    }
}

fn binding_status_label(status: BindingStatus) -> &'static str {
    match status {
        BindingStatus::Opening => "opening",
        BindingStatus::Active => "active",
        BindingStatus::Paused => "paused",
        BindingStatus::Revoked => "revoked",
        BindingStatus::Degraded => "degraded",
    }
}

fn is_target_backpressure_reason(reason: &str) -> bool {
    reason.contains("max_unread_count")
        || reason.contains("max_unread_bytes")
        || reason.contains("max_payload_bytes")
        || reason.contains("unread count quota")
        || reason.contains("unread byte quota")
        || reason.contains("payload exceeds")
}

fn sanitize_delivery_error_code(reason: &str) -> String {
    if reason.contains("max_unread_count") || reason.contains("unread count quota") {
        "target_unread_count_quota".to_owned()
    } else if reason.contains("max_unread_bytes") || reason.contains("unread byte quota") {
        "target_unread_bytes_quota".to_owned()
    } else if reason.contains("max_payload_bytes") || reason.contains("payload exceeds") {
        "target_payload_too_large".to_owned()
    } else if reason.contains("payload conflict") {
        "external_event_id_conflict".to_owned()
    } else {
        "delivery_failed".to_owned()
    }
}

fn sanitize_binding_delivery_error_code(reason: &str) -> Option<String> {
    if is_target_backpressure_reason(reason) || reason.contains("payload conflict") {
        Some(sanitize_delivery_error_code(reason))
    } else {
        None
    }
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests;
