//! Preserved pending-delivery drainer and sanitized diagnostics for exclusive
//! MCP event sources (`#5620`).
//!
//! Legacy `events/resolve` and `events/collect` collection has been removed in
//! the formal candidate. This module preserves:
//! - Background per-target ordered delivery drainer (Tx #2) so already-committed
//!   rows in historical `inbox_source_pending_deliveries` continue draining into
//!   agent inboxes across upgrades and explicit migrations with full
//!   authorization, agent-liveness, TTL, backpressure, and `retire_on_terminal`
//!   enforcement.
//! - Sanitized diagnostics for daemon status (`ExclusiveEventSourcesStatus`) and
//!   owner-scoped per-binding diagnosis (`holon inbox sub doctor`), reading
//!   persisted historical `inbox_source_streams` / pending deliveries and live
//!   `ExclusiveCollectorCoordinator` snapshots without dropping historical DB
//!   tables.

use super::{authorize_subscription, AuthorizationError};
use crate::{
    host::RuntimeHost,
    mcp::PersistedMcpSubscriptionConfig,
    types::{AgentRegistryStatus, AgentStatus},
};
use chrono::{DateTime, TimeDelta, Utc};
use holon_client::wire::{
    ExclusiveBindingStatus, ExclusiveEventSourcesStatus, ExclusiveHostStatus, ExclusiveStreamStatus,
};
use holon_config::{persisted_config_path, with_persisted_config_read_lock};
use holon_inbox::{
    BindingKind, BindingPendingSummary, BindingScope, BindingStatus, BindingStopReason, InboxError,
    PendingDeliveryKey, PendingDeliveryOutcome, Receipt, SourceGapKind, SourceRecoveryMode,
    SourceStream, TargetAuthorizationCheck,
};
use serde_json::Value;
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, Mutex as StdMutex},
    time::Duration,
};
use tokio::{sync::Notify, task::JoinHandle};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

const DELIVERY_DRAIN_SWEEP_INTERVAL: Duration = Duration::from_millis(100);
const DELIVERY_DRAIN_PAGE_LIMIT: u64 = 64;
const DELIVERY_DRAIN_MAX_ROUNDS_PER_SWEEP: usize = 32;
const DELIVERY_BACKOFF_INITIAL_MS: u64 = 200;
const DELIVERY_BACKOFF_MAX_MS: u64 = 5_000;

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
    delivered_entries: u64,
}

#[derive(Debug, Default)]
struct ExclusiveDispatchMetrics {
    streams: StdMutex<HashMap<String, StreamRuntimeMetrics>>,
    binding_delivered: StdMutex<HashMap<String, u64>>,
}

impl ExclusiveDispatchMetrics {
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

/// Host-owned drainer for historical committed pending deliveries and sanitized
/// exclusive-source diagnostics.
pub(crate) struct ExclusiveDispatcher {
    metrics: Arc<ExclusiveDispatchMetrics>,
    drain_notify: Arc<Notify>,
    drain_shutdown: CancellationToken,
    drainer_handle: StdMutex<Option<JoinHandle<()>>>,
}

impl Default for ExclusiveDispatcher {
    fn default() -> Self {
        Self {
            metrics: Arc::new(ExclusiveDispatchMetrics::default()),
            drain_notify: Arc::new(Notify::new()),
            drain_shutdown: CancellationToken::new(),
            drainer_handle: StdMutex::new(None),
        }
    }
}

impl ExclusiveDispatcher {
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
        *handle = Some(tokio::spawn(async move {
            run_delivery_drainer(drain_host, notify, cancel, metrics).await;
        }));
    }

    pub(crate) fn notify_drain(&self) {
        self.drain_notify.notify_one();
    }

    pub(crate) async fn shutdown(&self) {
        self.drain_shutdown.cancel();
        let handle = self.drainer_handle.lock().unwrap().take();
        if let Some(handle) = handle {
            let _ = handle.await;
        }
    }

    /// Build sanitized owner-scoped diagnostic enrichment for `holon inbox sub doctor`.
    /// Strictly reads only `owner_agent_id`'s bindings/pending summaries and
    /// historical persisted stream state.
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
            let stream_key = parsed
                .as_ref()
                .and_then(|p| {
                    p.exclusive.as_ref().map(|e| {
                        e.pre_migration_stream_key
                            .clone()
                            .unwrap_or_else(|| e.stream_key.clone())
                    })
                })
                .or_else(|| pending_summary.map(|p| p.stream_key.clone()));

            let is_exclusive =
                stream_key.is_some() || parsed.as_ref().is_some_and(|p| p.exclusive.is_some());
            if !is_exclusive {
                continue;
            }

            let durable_stream = stream_key.as_deref().and_then(|k| stream_map.get(k));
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
                    stream_halted: false,
                    source_error_code: None,
                    target_backpressure,
                    pending_delivery_count: pending_summary.map_or(0, |p| p.pending_count),
                    recent_attach_error_code: None,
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

        let coordinator_slots = host.inner.mcp_host.exclusive_coordinator.snapshot();
        let hosts: Vec<ExclusiveHostStatus> = coordinator_slots
            .into_iter()
            .filter(|slot| slot.state != "vacant")
            .map(|slot| {
                let trusted_provider_id = slot
                    .exclusive_host_key
                    .as_str()
                    .split(':')
                    .nth(2)
                    .unwrap_or("unknown")
                    .to_owned();
                ExclusiveHostStatus {
                    exclusive_host_key: slot.exclusive_host_key.as_str().to_owned(),
                    trusted_provider_id,
                    state: slot.state.to_owned(),
                    fence_failed: false,
                    active_stream_count: slot.active_holders,
                    active_subscriber_count: slot.active_holders,
                }
            })
            .collect();

        let mut persisted_stream_map: HashMap<String, SourceStream> = persisted_streams
            .into_iter()
            .map(|s| (s.stream_key.clone(), s))
            .collect();

        let stream_keys: BTreeSet<String> = persisted_stream_map.keys().cloned().collect();
        let mut streams = Vec::with_capacity(stream_keys.len());
        for key in stream_keys {
            let Some(durable) = persisted_stream_map.remove(&key) else {
                continue;
            };
            let runtime_metrics = self.metrics.stream_metrics(&key);
            let last_gap = durable.last_gap.as_ref();
            streams.push(ExclusiveStreamStatus {
                stream_key: key,
                exclusive_host_key: durable.exclusive_host_key,
                trusted_provider_id: durable.trusted_provider_id,
                recovery_mode: recovery_mode_label(durable.recovery_mode).to_owned(),
                active: false,
                stream_generation: durable.stream_generation,
                active_subscribers: 0,
                collected_events: 0,
                deduped_events: 0,
                conflict_quarantined_events: 0,
                matched_deliveries: 0,
                delivered_entries: runtime_metrics.delivered_entries,
                committed_batches: 0,
                commit_failures: 0,
                conflict_count: 0,
                backpressure_pauses: 0,
                discarded_late_batches: 0,
                fenced_batches: 0,
                pending_delivery_count: durable.pending_delivery_count,
                max_pending_deliveries_per_stream: limits.max_pending_deliveries_per_stream,
                pending_payload_bytes: durable.pending_payload_bytes,
                max_pending_payload_bytes_per_stream: limits.max_pending_payload_bytes_per_stream,
                source_dedup_count: durable.source_dedup_count,
                max_source_dedup_entries_per_stream: limits.max_source_dedup_entries_per_stream,
                has_committed_cursor: durable.committed_cursor.is_some(),
                last_committed_seq: durable.last_committed_seq,
                last_committed_at: (durable.last_committed_seq > 0).then_some(durable.updated_at),
                gap_detected: durable.gap_detected,
                last_gap_kind: last_gap.map(|g| gap_kind_label(g.kind).to_owned()),
                last_gap_replayable: last_gap.map(|g| g.replayable),
                last_gap_reason: last_gap.map(|g| sanitized_gap_reason(g.kind).to_owned()),
                last_gap_observed_at: last_gap.map(|g| g.observed_at),
                backoff_active: false,
                halted: false,
                connection_error_code: None,
            });
        }

        let stream_status_by_key: HashMap<&str, &ExclusiveStreamStatus> =
            streams.iter().map(|s| (s.stream_key.as_str(), s)).collect();

        let mut pending_by_binding: HashMap<(String, u64), BindingPendingSummary> = HashMap::new();
        for p in pending_summaries {
            pending_by_binding.insert((p.binding_id.clone(), p.binding_generation), p);
        }

        let mut bindings = Vec::new();
        for binding in all_bindings {
            let parsed = serde_json::from_value::<PersistedMcpSubscriptionConfig>(
                binding.spec.config.clone(),
            )
            .ok();
            let pending =
                pending_by_binding.get(&(binding.spec.binding_id.clone(), binding.generation));
            let stream_key = parsed
                .as_ref()
                .and_then(|p| p.exclusive.as_ref().map(|e| e.stream_key.clone()))
                .or_else(|| pending.map(|p| p.stream_key.clone()));

            let is_exclusive =
                stream_key.is_some() || parsed.as_ref().is_some_and(|p| p.exclusive.is_some());
            if !is_exclusive {
                continue;
            }

            let legacy_stream_key = parsed
                .as_ref()
                .and_then(|p| {
                    p.exclusive
                        .as_ref()
                        .and_then(|e| e.pre_migration_stream_key.as_deref())
                })
                .or(stream_key.as_deref());
            let stream_status =
                legacy_stream_key.and_then(|k| stream_status_by_key.get(k).copied());
            let delivery_error_code = pending
                .and_then(|p| p.head_last_error.as_deref())
                .map(sanitize_delivery_error_code)
                .or_else(|| {
                    binding
                        .last_error
                        .as_deref()
                        .and_then(sanitize_binding_delivery_error_code)
                });
            let failure_scope = if delivery_error_code.is_some() {
                "subscription_delivery"
            } else if binding.spec.status == BindingStatus::Degraded {
                "subscription_configuration"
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

        Ok(ExclusiveEventSourcesStatus {
            hosts,
            streams,
            bindings,
            recent_binding_errors: Vec::new(),
        })
    }
}

async fn run_delivery_drainer(
    host: RuntimeHost,
    notify: Arc<Notify>,
    cancel: CancellationToken,
    metrics: Arc<ExclusiveDispatchMetrics>,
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
        if let Err(error) = drain_due_deliveries_once(&host, &cancel, &metrics).await {
            warn!(%error, "exclusive inbox pending delivery drain sweep failed");
        }
    }
    debug!("exclusive inbox pending delivery drainer exited");
}

async fn drain_due_deliveries_once(
    host: &RuntimeHost,
    cancel: &CancellationToken,
    metrics: &Arc<ExclusiveDispatchMetrics>,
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
                Ok(DeliverOneResult::Delivered { inserted }) => {
                    made_progress = true;
                    if inserted {
                        metrics.record_delivered(&pending.stream_key, &pending.binding_id);
                        should_notify_wake = true;
                    }
                }
                Ok(DeliverOneResult::Invalidated | DeliverOneResult::ConflictQuarantined) => {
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
        if !made_progress {
            break;
        }
    }
    Ok(())
}

enum DeliverOneResult {
    Delivered { inserted: bool },
    Backpressure,
    Invalidated,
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
                    let stream_matches = sub_cfg.exclusive.as_ref().is_some_and(|meta| {
                        meta.stream_key == pending.stream_key
                            || meta.pre_migration_stream_key.as_deref()
                                == Some(pending.stream_key.as_str())
                    });
                    if !stream_matches {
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
                        return Ok(DeliverOneResult::Invalidated);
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
            if terminal && retire_on_terminal && !matches!(receipt, Receipt::Filtered) {
                let _ = store.retire_mcp_subscription_binding(
                    scope,
                    Some(BindingStopReason::RetiredOnTerminal),
                    None,
                    now,
                );
            }
            Ok(DeliverOneResult::Delivered { inserted })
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
            Ok(DeliverOneResult::Invalidated)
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

fn recovery_mode_label(mode: SourceRecoveryMode) -> &'static str {
    match mode {
        SourceRecoveryMode::Offset => "offset",
        SourceRecoveryMode::LiveOnly => "live_only",
    }
}

fn gap_kind_label(kind: SourceGapKind) -> &'static str {
    match kind {
        SourceGapKind::UpstreamRetentionExceeded => "upstream_retention_exceeded",
        SourceGapKind::LiveDisconnect => "live_disconnect",
        SourceGapKind::BufferOverflow => "buffer_overflow",
        SourceGapKind::ProcessRestart => "process_restart",
        SourceGapKind::CursorExpired => "cursor_expired",
        SourceGapKind::HostBackpressureOverflow => "host_staging_capacity_exceeded_legacy",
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
