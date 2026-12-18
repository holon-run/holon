//! `BindingKind::McpSubscription` supervisor (`poll` + `stream` workers),
//! `_meta["io.holon.inbox"]` wake-gate normalization, and auto-retirement.

use super::{
    credentials::build_connect_options, diagnosis, load_effective_mcp_config, ActiveWorker,
    McpDeliveryPreference, McpHostError, McpSubscriptionAddRequest, McpSubscriptionAddResult,
    McpSubscriptionDiagnosticItem, McpSubscriptionRemoveResult, McpSubscriptionSummary,
    PersistedMcpSubscriptionConfig,
};
use crate::host::RuntimeHost;
use chrono::{DateTime, TimeDelta, Utc};
use holon_client::wire::ExclusiveEventSourcesStatus;
use holon_config::{
    persisted_config_path, with_persisted_config_read_lock, ConnectorInstanceConfigFile,
    McpBindingError, ResolvedMcpEventBinding,
};
use holon_inbox::{
    mcp_subscription_binding_id, BatchProgress, BindingKind, BindingScope, BindingStatus,
    BindingStopReason, BusinessKeys, InboxBinding, InboxError, IncomingEvent, IncomingPayload,
    McpSubscriptionFailureKind, McpSubscriptionOptions, NotifyPolicy, Receipt, WakeClass,
    MCP_GROUP_KEY_MAX_CHARS,
};
use serde_json::{json, Map, Value};
use std::{collections::BTreeMap, time::Duration};
use tokio::sync::MutexGuard as AsyncMutexGuard;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use uxc_mcp::{
    EventDescriptor, EventItem, EventStreamMessage, ListEventsParams, McpClient, McpError,
    PollEventsParams, ResolveEventParams, StreamEventsParams,
};

const MAX_EVENT_CATALOG_PAGES: usize = 16;
const MAX_BURST_POLL_PAGES: usize = 8;
const DEFAULT_POLL_MAX_EVENTS: u64 = 100;
const INITIAL_RETRY_BACKOFF: Duration = Duration::from_secs(1);
const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(60);
const GET_UPDATES_CONFLICT: &str = "GET_UPDATES_CONFLICT";
const STREAM_AUTHORIZATION_INTERVAL: Duration = Duration::from_secs(1);
const MAX_SUMMARY_CHARS: usize = 240;
const MAX_LABEL_CHARS: usize = 128;

mod exclusive_dispatch;
mod replayable_stream;
pub mod source_host;
pub(crate) use exclusive_dispatch::{ExclusiveBindingDoctorContext, ExclusiveDispatcher};
pub(crate) use replayable_stream::ReplayableStreams;

pub(crate) async fn add_subscription(
    host: &RuntimeHost,
    agent_id: &str,
    request: McpSubscriptionAddRequest,
) -> Result<McpSubscriptionAddResult, McpHostError> {
    let cfg = load_effective_mcp_config(host)?;
    let resolved = cfg.resolve_event_binding(
        agent_id,
        request.connector_id.as_deref(),
        &request.event_name,
        &request.arguments,
    )?;

    let connector_id = resolved.installation_id.clone();
    let installation = resolved.installation.clone();
    let trusted_provider = source_host::derive_trusted_provider_id(&installation);
    let known_exclusive = source_host::is_known_exclusive_provider(trusted_provider.as_deref());

    // Connect and verify server capability + EventDescriptor + inputSchema
    // (and side-effect-free `events/resolve` for exclusive sources) before
    // admitting or modifying any inbox binding.
    let options = build_connect_options(
        &host.config().home_dir,
        &connector_id,
        &installation,
        host.inner.mcp_host.credential_lock.clone(),
    )
    .await?;
    let mut client = McpClient::connect(options).await?;
    let discovery_result = async {
        let discovery = client.discover().await?;
        if !discovery.capabilities.events {
            return Err(McpHostError::UnsupportedCapability(format!(
                "MCP installation '{connector_id}' does not advertise io.modelcontextprotocol/events"
            )));
        }
        let descriptor = find_event_descriptor(&mut client, &request.event_name).await?;
        let path = source_host::classify_consumption_declaration(&descriptor, known_exclusive)
            .map_err(map_source_host_error)?;
        validate_arguments_against_schema(&request.arguments, descriptor.input_schema.as_ref())?;
        let delivery_mode = select_delivery_mode(
            &descriptor.delivery,
            &resolved,
            request.delivery.unwrap_or_default(),
        )?;

        let (exclusive_validated, verified_replayable_stream) = match path {
            source_host::ConsumptionPath::ReplayableExistingPath => {
                let verified = matches!(
                    replayable_stream::verify_replayable_stream_semantics(&discovery, &descriptor),
                    replayable_stream::ReplayableVerification::VerifiedCursorReplay
                );
                (None, verified)
            }
            source_host::ConsumptionPath::ExclusiveSingleConsumer { recovery } => {
                let provider_id = source_host::derive_exclusive_provider_id(&installation)
                    .map_err(map_source_host_error)?;
                let mut resolve_params = ResolveEventParams::new(request.event_name.clone());
                resolve_params.arguments = request.arguments.clone();
                source_host::validate_resolve_params(&resolve_params)
                    .map_err(map_source_host_error)?;
                let resolved_event = client
                    .resolve_event(resolve_params)
                    .await
                    .map_err(map_resolve_client_error)?;
                let validated = source_host::validate_and_derive_source(
                    &provider_id,
                    Some(recovery),
                    &resolved_event,
                )
                .map_err(map_source_host_error)?;
                (Some((provider_id, validated)), false)
            }
        };
        Ok::<
            (
                String,
                Option<(String, source_host::ValidatedExclusiveSource)>,
                bool,
            ),
            McpHostError,
        >((delivery_mode, exclusive_validated, verified_replayable_stream))
    }
    .await;
    let _ = client.close().await;
    let (delivery_mode, exclusive_validated, verified_replayable_stream) = discovery_result?;

    let installation_scope = Map::new();
    let compat_digest =
        source_host::installation_compatibility_digest(&installation, &installation_scope);
    if let Some((_, ref validated)) = exclusive_validated {
        host.inner
            .mcp_host
            .exclusive
            .check_host_compatibility(host, validated, &compat_digest)
            .await
            .map_err(map_source_host_error)?;
    }

    let canonical_args_json = canonical_json_object(&request.arguments);
    let binding_id = mcp_subscription_binding_id(
        agent_id,
        &connector_id,
        &request.event_name,
        &canonical_args_json,
    );

    let now = Utc::now();
    let expires_at = match request.ttl_ms {
        Some(0) => {
            return Err(McpHostError::InvalidArguments(
                "ttl_ms must be greater than zero".to_string(),
            ))
        }
        Some(ms) => {
            let delta = TimeDelta::milliseconds(
                i64::try_from(ms)
                    .map_err(|_| McpHostError::InvalidArguments("ttl_ms out of range".into()))?,
            );
            Some(
                now.checked_add_signed(delta)
                    .ok_or_else(|| McpHostError::InvalidArguments("ttl_ms out of range".into()))?,
            )
        }
        None => None,
    };

    let persisted_cfg = PersistedMcpSubscriptionConfig {
        connector_id: connector_id.clone(),
        event_name: request.event_name.clone(),
        arguments: request.arguments.clone(),
        delivery_mode: delivery_mode.clone(),
        retire_on_terminal: request.retire_on_terminal.unwrap_or(true),
        expires_at,
        filters: request.filters,
        exclusive: exclusive_validated
            .as_ref()
            .map(|(_, v)| exclusive_dispatch::metadata_from_validated(v)),
    };
    let config_value =
        serde_json::to_value(&persisted_cfg).map_err(|e| McpHostError::Storage(e.into()))?;

    let ensure_owner = agent_id.to_string();
    let ensure_binding_id = binding_id.clone();
    let options = McpSubscriptionOptions {
        notify_policy: request.policy.unwrap_or(NotifyPolicy::Coalesced),
        quiet_window_ms: request.quiet_window_ms.unwrap_or(0),
        max_hold_ms: request.max_hold_ms.unwrap_or(0),
        config: config_value,
    };

    let mut ensured = host
        .with_inbox(move |store| {
            store.ensure_mcp_subscription_binding(&ensure_owner, &ensure_binding_id, options, now)
        })
        .await
        .map_err(McpHostError::Storage)?;

    if let Some((provider_id, _)) = exclusive_validated {
        // Stop any replayable stream or per-binding worker before attaching
        // to the exclusive Source Host so a route-path transition can never
        // leave two collectors running for the same binding.
        stop_worker(host, &binding_id).await;

        // Exclusive streams commit batches strictly against `Active | Degraded`
        // bindings, so transition newly opened bindings to `Active` before
        // attaching to the Source Host loop.
        if ensured.binding.spec.status == BindingStatus::Opening {
            let activate_owner = agent_id.to_string();
            let activate_id = binding_id.clone();
            let activate_gen = ensured.binding.generation;
            ensured.binding = host
                .with_inbox(move |store| {
                    store.set_binding_status(
                        BindingScope {
                            owner_agent_id: &activate_owner,
                            binding_id: &activate_id,
                            generation: activate_gen,
                        },
                        BindingStatus::Active,
                        Utc::now(),
                    )
                })
                .await
                .map_err(McpHostError::Storage)?;
        }

        let attach_req = source_host::AttachSubscriptionRequest {
            binding_id: ensured.binding.spec.binding_id.clone(),
            binding_generation: ensured.binding.generation,
            owner_agent_id: agent_id.to_string(),
            connector_id: connector_id.clone(),
            trusted_provider_id: provider_id,
            event_name: request.event_name.clone(),
            delivery_mode: delivery_mode.clone(),
            arguments: request.arguments.clone(),
            installation_scope,
            installation_compatibility: compat_digest,
            known_exclusive_source: known_exclusive,
            min_poll_interval_ms: installation.min_poll_interval_ms.unwrap_or(1_000),
        };

        let manager = host.inner.mcp_host.exclusive.manager(host);
        let cancel = host.inner.mcp_host.shutdown_token.child_token();
        if let Err(err) = manager.attach_subscription(attach_req, cancel).await {
            if ensured.created && ensured.binding.generation == 1 {
                let rollback_owner = agent_id.to_string();
                let rollback_id = binding_id.clone();
                let _ = host
                    .with_inbox(move |store| {
                        store.rollback_created_mcp_subscription_binding(BindingScope {
                            owner_agent_id: &rollback_owner,
                            binding_id: &rollback_id,
                            generation: 1,
                        })
                    })
                    .await;
            } else {
                // Replacement attach failed after a generation bump: detach any
                // stale prior-generation subscriber immediately so the stream
                // never retries against an orphaned old generation.
                if ensured.binding.generation > 1 {
                    let _ = host
                        .inner
                        .mcp_host
                        .exclusive
                        .remove_subscription_if_generation_at_most(
                            &binding_id,
                            ensured.binding.generation - 1,
                        )
                        .await;
                }
                record_health_degraded(
                    host,
                    agent_id,
                    &binding_id,
                    ensured.binding.generation,
                    &err.to_string(),
                    source_host_failure_kind(&err),
                )
                .await;
            }
            return Err(map_source_host_error(err));
        }

        host.inner.mcp_host.exclusive.ensure_drainer_started(host);
        host.inner.mcp_host.exclusive.notify_drain();
    } else {
        // Detach any prior-generation exclusive subscription before starting a
        // replayable worker so switching off the exclusive path never leaves
        // both collectors consuming the same upstream.
        let _ = host
            .inner
            .mcp_host
            .exclusive
            .remove_subscription_if_generation_at_most(&binding_id, ensured.binding.generation)
            .await;
        ensure_worker_running_with_coalesce(
            host,
            ensured.binding.clone(),
            verified_replayable_stream,
        )
        .await;
    }

    Ok(McpSubscriptionAddResult {
        binding_id: ensured.binding.spec.binding_id,
        connector_id,
        event_name: request.event_name,
        delivery_mode,
        status: ensured.binding.spec.status,
        generation: ensured.binding.generation,
        start_position: ensured.start_position,
        created: ensured.created,
    })
}

pub(crate) async fn list_subscriptions(
    host: &RuntimeHost,
    agent_id: &str,
) -> Result<Vec<McpSubscriptionSummary>, McpHostError> {
    let owner = agent_id.to_string();
    let (bindings, doctor) = tokio::join!(
        host.with_inbox(move |store| store.list_mcp_subscription_bindings(&owner)),
        host.inner
            .mcp_host
            .exclusive
            .binding_doctor_contexts(host, agent_id, None)
    );
    let bindings = bindings.map_err(McpHostError::Storage)?;
    Ok(bindings
        .into_iter()
        .map(|binding| {
            let mut summary = summary_from_binding(binding);
            if let Some(ctx) = doctor.get(&summary.binding_id) {
                summary.gap_detected |= ctx.stream_gap_detected;
            }
            summary
        })
        .collect())
}

pub(crate) async fn subscription_status(
    host: &RuntimeHost,
    agent_id: &str,
    binding_id: &str,
) -> Result<McpSubscriptionSummary, McpHostError> {
    let owner = agent_id.to_string();
    let id = binding_id.to_string();
    let binding = host
        .with_inbox(move |store| store.get_binding(&owner, &id))
        .await
        .map_err(|error| match error.downcast_ref::<InboxError>() {
            Some(InboxError::ScopeMismatch) => {
                McpHostError::SubscriptionNotFound(format!("subscription '{binding_id}' not found"))
            }
            _ => McpHostError::Storage(error),
        })?;
    let Some(binding) = binding.filter(|b| b.spec.kind == BindingKind::McpSubscription) else {
        return Err(McpHostError::SubscriptionNotFound(format!(
            "subscription '{binding_id}' not found"
        )));
    };
    let mut summary = summary_from_binding(binding);
    let doctor = host
        .inner
        .mcp_host
        .exclusive
        .binding_doctor_contexts(host, agent_id, Some(binding_id))
        .await;
    if let Some(ctx) = doctor.get(&summary.binding_id) {
        summary.gap_detected |= ctx.stream_gap_detected;
    }
    Ok(summary)
}

pub(crate) async fn diagnostics(
    host: &RuntimeHost,
    agent_id: &str,
    binding_id: Option<&str>,
) -> Result<Vec<McpSubscriptionDiagnosticItem>, McpHostError> {
    let owner = agent_id.to_string();
    let id = binding_id.map(str::to_owned);
    let rows = host
        .with_inbox(move |store| store.mcp_subscription_diagnostic_rows(&owner, id.as_deref()))
        .await
        .map_err(McpHostError::Storage)?;
    if let Some(binding_id) = binding_id.filter(|_| rows.is_empty()) {
        return Err(McpHostError::SubscriptionNotFound(format!(
            "subscription '{binding_id}' not found"
        )));
    }
    let connectors = load_effective_mcp_config(host).ok();
    let exclusive_contexts = host
        .inner
        .mcp_host
        .exclusive
        .binding_doctor_contexts(host, agent_id, binding_id)
        .await;
    Ok(rows
        .into_iter()
        .map(|row| {
            let exclusive_ctx = exclusive_contexts.get(&row.binding_id);
            diagnosis::summarize(row, connectors.as_ref(), exclusive_ctx)
        })
        .collect())
}

pub(crate) async fn exclusive_source_diagnostics(
    host: &RuntimeHost,
) -> Result<ExclusiveEventSourcesStatus, McpHostError> {
    host.inner
        .mcp_host
        .exclusive
        .build_diagnostics(host)
        .await
        .map_err(McpHostError::Storage)
}

/// Pause an active/opening/degraded MCP subscription without bumping its
/// generation or deleting committed pending deliveries. For exclusive sources,
/// detaches from the Source Host so pausing the last active consumer stops the
/// collector cleanly.
pub(crate) async fn pause_subscription(
    host: &RuntimeHost,
    agent_id: &str,
    binding_id: &str,
) -> Result<McpSubscriptionSummary, McpHostError> {
    let owner = agent_id.to_string();
    let id = binding_id.to_string();
    let paused = host
        .with_inbox(move |store| {
            let Some(existing) = store.get_binding(&owner, &id)? else {
                return Err(InboxError::BindingNotFound);
            };
            if existing.spec.kind != BindingKind::McpSubscription {
                return Err(InboxError::BindingNotFound);
            }
            if existing.spec.status == BindingStatus::Revoked {
                return Err(InboxError::BindingInactive(BindingStatus::Revoked));
            }
            if existing.spec.status == BindingStatus::Paused {
                return Ok(existing);
            }
            let scope = BindingScope {
                owner_agent_id: &owner,
                binding_id: &id,
                generation: existing.generation,
            };
            store.set_binding_status(scope, BindingStatus::Paused, Utc::now())
        })
        .await
        .map_err(|error| match error.downcast_ref::<InboxError>() {
            Some(InboxError::BindingNotFound | InboxError::ScopeMismatch) => {
                McpHostError::SubscriptionNotFound(format!("subscription '{binding_id}' not found"))
            }
            Some(InboxError::BindingInactive(_)) => {
                McpHostError::InvalidArguments(format!("subscription '{binding_id}' is revoked"))
            }
            _ => McpHostError::Storage(error),
        })?;

    stop_worker(host, binding_id).await;
    let _ = host
        .inner
        .mcp_host
        .exclusive
        .remove_subscription_if_generation_at_most(binding_id, paused.generation)
        .await;

    Ok(summary_from_binding(paused))
}

/// Resume a paused MCP subscription in place (preserving generation so retained
/// pending deliveries resume ordered draining), re-acquiring the Source Host
/// lease if it was stopped.
pub(crate) async fn resume_subscription(
    host: &RuntimeHost,
    agent_id: &str,
    binding_id: &str,
) -> Result<McpSubscriptionSummary, McpHostError> {
    let owner = agent_id.to_string();
    let id = binding_id.to_string();
    let existing = host
        .with_inbox(move |store| store.get_binding(&owner, &id))
        .await
        .map_err(|error| match error.downcast_ref::<InboxError>() {
            Some(InboxError::ScopeMismatch) => {
                McpHostError::SubscriptionNotFound(format!("subscription '{binding_id}' not found"))
            }
            _ => McpHostError::Storage(error),
        })?;
    let Some(existing) = existing.filter(|b| b.spec.kind == BindingKind::McpSubscription) else {
        return Err(McpHostError::SubscriptionNotFound(format!(
            "subscription '{binding_id}' not found"
        )));
    };
    if existing.spec.status == BindingStatus::Revoked {
        return Err(McpHostError::InvalidArguments(format!(
            "subscription '{binding_id}' is revoked"
        )));
    }
    let parsed: PersistedMcpSubscriptionConfig =
        serde_json::from_value(existing.spec.config.clone())
            .map_err(|_| McpHostError::InvalidArguments("invalid subscription config".into()))?;
    match authorize_subscription(host, agent_id, &parsed) {
        Ok(inst) if inst.enabled && inst.transport.launch_permitted() => {}
        Ok(_) => {
            return Err(McpHostError::GrantDenied(
                "connector installation is disabled".into(),
            ));
        }
        Err(AuthorizationError::Revoked(reason)) => {
            return Err(McpHostError::GrantDenied(reason.into()));
        }
        Err(AuthorizationError::Unavailable) => {
            return Err(McpHostError::SourceUnavailable(
                AUTHORIZATION_UNAVAILABLE.into(),
            ));
        }
    }

    let owner = agent_id.to_string();
    let id = binding_id.to_string();
    let generation = existing.generation;
    let resumed = host
        .with_inbox(move |store| {
            store.set_binding_status(
                BindingScope {
                    owner_agent_id: &owner,
                    binding_id: &id,
                    generation,
                },
                BindingStatus::Active,
                Utc::now(),
            )
        })
        .await
        .map_err(McpHostError::Storage)?;

    ensure_worker_running(host, resumed.clone()).await;
    host.inner.mcp_host.exclusive.notify_drain();
    Ok(summary_from_binding(resumed))
}

/// Fence `inbox_bindings.generation` and cancel armed `WaitClaim`s **before**
/// stopping the background worker so late events can never be re-admitted.
pub(crate) async fn remove_subscription(
    host: &RuntimeHost,
    agent_id: &str,
    binding_id: &str,
) -> Result<McpSubscriptionRemoveResult, McpHostError> {
    let owner = agent_id.to_string();
    let id = binding_id.to_string();
    let revoked = host
        .with_inbox(move |store| {
            let Some(existing) = store.get_binding(&owner, &id)? else {
                return Err(InboxError::BindingNotFound);
            };
            if existing.spec.kind != BindingKind::McpSubscription {
                return Err(InboxError::BindingNotFound);
            }
            let scope = BindingScope {
                owner_agent_id: &owner,
                binding_id: &id,
                generation: existing.generation,
            };
            store.bump_or_revoke_binding_generation(scope, BindingStatus::Revoked, Utc::now())
        })
        .await
        .map_err(|error| match error.downcast_ref::<InboxError>() {
            Some(InboxError::BindingNotFound | InboxError::ScopeMismatch) => {
                McpHostError::SubscriptionNotFound(format!("subscription '{binding_id}' not found"))
            }
            _ => McpHostError::Storage(error),
        })?;

    stop_worker(host, binding_id).await;
    let _ = host
        .inner
        .mcp_host
        .exclusive
        .remove_subscription_if_generation_at_most(binding_id, revoked.generation)
        .await;

    Ok(McpSubscriptionRemoveResult {
        binding_id: revoked.spec.binding_id,
        owner_agent_id: revoked.spec.owner_agent_id,
        status: revoked.spec.status,
        stop_reason: revoked.stop_reason,
        generation: revoked.generation,
    })
}

pub(crate) fn spawn_persisted_subscriptions(host: &RuntimeHost) {
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    let host = host.clone();
    tokio::spawn(async move {
        // Always start the pending-delivery drainer on boot so unsettled
        // exclusive deliveries committed before a crash resume draining
        // immediately even before new upstream batches arrive.
        host.inner.mcp_host.exclusive.ensure_drainer_started(&host);
        host.inner.mcp_host.exclusive.notify_drain();

        let bindings = match host
            .with_inbox(|store| store.list_all_bindings_by_kind(BindingKind::McpSubscription))
            .await
        {
            Ok(bindings) => bindings,
            Err(error) => {
                warn!(%error, "failed to load persisted MCP subscriptions on startup");
                return;
            }
        };
        let lifecycle = host.inner.mcp_host.worker_lifecycle_lock.lock().await;
        let cfg = load_effective_mcp_config(&host).ok();
        let mut exclusive_requests = Vec::new();
        let mut exclusive_meta: BTreeMap<String, (String, u64)> = BTreeMap::new();
        let mut legacy_bindings = Vec::new();

        for binding in bindings {
            if !matches!(
                binding.spec.status,
                BindingStatus::Opening | BindingStatus::Active | BindingStatus::Degraded
            ) {
                continue;
            }
            let parsed_cfg = serde_json::from_value::<PersistedMcpSubscriptionConfig>(
                binding.spec.config.clone(),
            )
            .ok();
            let Some(sub_cfg) = parsed_cfg else {
                legacy_bindings.push(binding);
                continue;
            };
            let installation = cfg
                .as_ref()
                .and_then(|c| c.instances.get(&sub_cfg.connector_id))
                .cloned();
            let trusted_provider = installation
                .as_ref()
                .and_then(source_host::derive_trusted_provider_id);
            let is_exclusive = sub_cfg.exclusive.is_some()
                || source_host::is_known_exclusive_provider(trusted_provider.as_deref());
            if !is_exclusive {
                legacy_bindings.push(binding);
                continue;
            }
            let Some(installation) = installation else {
                record_health_degraded(
                    &host,
                    &binding.spec.owner_agent_id,
                    &binding.spec.binding_id,
                    binding.generation,
                    "exclusive event source connector installation is missing",
                    Some(McpSubscriptionFailureKind::InvalidConfiguration),
                )
                .await;
                continue;
            };
            if binding.spec.status == BindingStatus::Opening {
                let owner = binding.spec.owner_agent_id.clone();
                let bid = binding.spec.binding_id.clone();
                let gen = binding.generation;
                let _ = host
                    .with_inbox(move |store| {
                        store.set_binding_status(
                            BindingScope {
                                owner_agent_id: &owner,
                                binding_id: &bid,
                                generation: gen,
                            },
                            BindingStatus::Active,
                            Utc::now(),
                        )
                    })
                    .await;
            }
            match build_attach_request(&binding, &sub_cfg, &installation) {
                Ok(req) => {
                    exclusive_meta.insert(
                        binding.spec.binding_id.clone(),
                        (binding.spec.owner_agent_id.clone(), binding.generation),
                    );
                    exclusive_requests.push(req);
                }
                Err(err) => {
                    record_health_degraded(
                        &host,
                        &binding.spec.owner_agent_id,
                        &binding.spec.binding_id,
                        binding.generation,
                        &err.to_string(),
                        source_host_failure_kind(&err),
                    )
                    .await;
                }
            }
        }

        if !exclusive_requests.is_empty() {
            let manager = host.inner.mcp_host.exclusive.manager(&host);
            let report = manager
                .recover_persisted_subscriptions(exclusive_requests)
                .await;
            for (binding_id, err) in report.failed {
                if let Some((owner, gen)) = exclusive_meta.get(&binding_id) {
                    record_health_degraded(
                        &host,
                        owner,
                        &binding_id,
                        *gen,
                        &err.to_string(),
                        source_host_failure_kind(&err),
                    )
                    .await;
                }
            }
            if !report.attached.is_empty() {
                host.inner.mcp_host.exclusive.notify_drain();
            }
        }

        for binding in legacy_bindings {
            ensure_worker_running_locked(&host, binding, &lifecycle).await;
        }
    });
}

pub(crate) async fn cancel_agent_subscriptions(host: &RuntimeHost, agent_id: &str) {
    let _lifecycle = host.inner.mcp_host.worker_lifecycle_lock.lock().await;
    let handles: Vec<ActiveWorker> = {
        let mut workers = host.inner.mcp_host.workers.lock().unwrap();
        let keys: Vec<String> = workers
            .iter()
            .filter(|(_, w)| w.owner_agent_id == agent_id)
            .map(|(k, _)| k.clone())
            .collect();
        keys.into_iter()
            .filter_map(|k| workers.remove(&k))
            .collect()
    };
    for worker in &handles {
        worker.cancel.cancel();
    }
    for worker in handles {
        let _ = worker.handle.await;
    }
    host.inner
        .mcp_host
        .exclusive
        .cancel_agent_subscriptions(agent_id)
        .await;
}

pub(crate) async fn shutdown_all(host: &RuntimeHost) {
    host.inner.mcp_host.shutdown_token.cancel();
    let _lifecycle = host.inner.mcp_host.worker_lifecycle_lock.lock().await;
    let workers: Vec<ActiveWorker> = {
        let mut guard = host.inner.mcp_host.workers.lock().unwrap();
        guard.drain().map(|(_, worker)| worker).collect()
    };
    for worker in &workers {
        worker.cancel.cancel();
    }
    for worker in workers {
        let _ = worker.handle.await;
    }
    host.inner.mcp_host.exclusive.shutdown().await;
}

async fn stop_worker(host: &RuntimeHost, binding_id: &str) {
    let _lifecycle = host.inner.mcp_host.worker_lifecycle_lock.lock().await;
    let worker = {
        let mut workers = host.inner.mcp_host.workers.lock().unwrap();
        workers.remove(binding_id)
    };
    if let Some(worker) = worker {
        worker.cancel.cancel();
        let _ = worker.handle.await;
    }
}

pub(crate) async fn restart_connector_subscriptions_locked(
    host: &RuntimeHost,
    connector_id: &str,
    connector_enabled: bool,
    lifecycle: &AsyncMutexGuard<'_, ()>,
) -> Result<(usize, usize), McpHostError> {
    let removed: Vec<(ActiveWorker, bool)> = {
        let mut workers = host.inner.mcp_host.workers.lock().unwrap();
        let keys: Vec<String> = workers
            .iter()
            .filter(|(_, w)| w.connector_id == connector_id)
            .map(|(k, _)| k.clone())
            .collect();
        keys.into_iter()
            .filter_map(|k| {
                workers.remove(&k).map(|worker| {
                    let was_active = !worker.handle.is_finished();
                    (worker, was_active)
                })
            })
            .collect()
    };

    for (worker, _) in &removed {
        worker.cancel.cancel();
    }
    let mut stopped = 0usize;
    for (worker, was_active) in removed {
        let _ = worker.handle.await;
        if was_active {
            stopped += 1;
        }
    }

    let bindings = host
        .with_inbox(|store| store.list_all_bindings_by_kind(BindingKind::McpSubscription))
        .await
        .map_err(McpHostError::Storage)?;

    let cfg = load_effective_mcp_config(host).ok();
    let installation = cfg
        .as_ref()
        .and_then(|c| c.instances.get(connector_id))
        .cloned();
    let trusted_provider = installation
        .as_ref()
        .and_then(source_host::derive_trusted_provider_id);

    let mut exclusive_replacements = Vec::new();
    let mut exclusive_binding_meta: BTreeMap<String, (String, u64)> = BTreeMap::new();
    let mut legacy_candidates = Vec::new();

    for binding in bindings {
        if !matches!(
            binding.spec.status,
            BindingStatus::Opening | BindingStatus::Active | BindingStatus::Degraded
        ) {
            continue;
        }
        let Ok(parsed) =
            serde_json::from_value::<PersistedMcpSubscriptionConfig>(binding.spec.config.clone())
        else {
            continue;
        };
        if parsed.connector_id != connector_id {
            continue;
        }
        let is_exclusive = parsed.exclusive.is_some()
            || source_host::is_known_exclusive_provider(trusted_provider.as_deref());
        if is_exclusive {
            if connector_enabled && !host.inner.mcp_host.shutdown_token.is_cancelled() {
                if let Some(ref inst) = installation {
                    match build_attach_request(&binding, &parsed, inst) {
                        Ok(req) => {
                            exclusive_binding_meta.insert(
                                binding.spec.binding_id.clone(),
                                (binding.spec.owner_agent_id.clone(), binding.generation),
                            );
                            exclusive_replacements.push(req);
                        }
                        Err(err) => {
                            record_health_degraded(
                                host,
                                &binding.spec.owner_agent_id,
                                &binding.spec.binding_id,
                                binding.generation,
                                &err.to_string(),
                                source_host_failure_kind(&err),
                            )
                            .await;
                        }
                    }
                } else {
                    record_health_degraded(
                        host,
                        &binding.spec.owner_agent_id,
                        &binding.spec.binding_id,
                        binding.generation,
                        "exclusive event source connector installation is missing",
                        Some(McpSubscriptionFailureKind::InvalidConfiguration),
                    )
                    .await;
                }
            }
        } else {
            legacy_candidates.push(binding);
        }
    }

    let mut restarted = 0usize;
    if host.inner.mcp_host.exclusive.existing_manager().is_some()
        || !exclusive_replacements.is_empty()
    {
        let manager = host.inner.mcp_host.exclusive.manager(host);
        let report = manager
            .reload_connector(connector_id, connector_enabled, exclusive_replacements)
            .await;
        stopped += report.detached_bindings.len();
        restarted += report.attached.len();
        for (binding_id, err) in report.failed {
            if let Some((owner, generation)) = exclusive_binding_meta.get(&binding_id) {
                record_health_degraded(
                    host,
                    owner,
                    &binding_id,
                    *generation,
                    &err.to_string(),
                    source_host_failure_kind(&err),
                )
                .await;
            }
        }
        if !report.attached.is_empty() {
            host.inner.mcp_host.exclusive.ensure_drainer_started(host);
            host.inner.mcp_host.exclusive.notify_drain();
        }
    }

    if !connector_enabled || host.inner.mcp_host.shutdown_token.is_cancelled() {
        return Ok((stopped, restarted));
    }

    for binding in legacy_candidates {
        if ensure_worker_running_locked(host, binding, lifecycle).await {
            restarted += 1;
        }
    }

    Ok((stopped, restarted))
}

async fn ensure_worker_running(host: &RuntimeHost, binding: InboxBinding) -> bool {
    ensure_worker_running_with_coalesce(host, binding, true).await
}

async fn ensure_worker_running_with_coalesce(
    host: &RuntimeHost,
    binding: InboxBinding,
    allow_coalesced: bool,
) -> bool {
    let lifecycle = host.inner.mcp_host.worker_lifecycle_lock.lock().await;
    ensure_worker_running_locked_with_coalesce(host, binding, &lifecycle, allow_coalesced).await
}

async fn ensure_worker_running_locked(
    host: &RuntimeHost,
    binding: InboxBinding,
    lifecycle: &AsyncMutexGuard<'_, ()>,
) -> bool {
    ensure_worker_running_locked_with_coalesce(host, binding, lifecycle, true).await
}

async fn ensure_worker_running_locked_with_coalesce(
    host: &RuntimeHost,
    binding: InboxBinding,
    _lifecycle: &AsyncMutexGuard<'_, ()>,
    allow_coalesced: bool,
) -> bool {
    if tokio::runtime::Handle::try_current().is_err() {
        return false;
    }
    if host.inner.mcp_host.shutdown_token.is_cancelled() {
        return false;
    }
    let binding_id = binding.spec.binding_id.clone();
    let owner_agent_id = binding.spec.owner_agent_id.clone();
    let parsed_cfg =
        serde_json::from_value::<PersistedMcpSubscriptionConfig>(binding.spec.config.clone()).ok();
    let connector_id = parsed_cfg
        .as_ref()
        .map(|cfg| cfg.connector_id.clone())
        .unwrap_or_default();
    let generation = binding.generation;
    let config_snapshot = binding.spec.config.clone();

    // Route persisted exclusive subscriptions and known-exclusive installations
    // strictly through `ExclusiveSourceHostManager` (never falling back to
    // replayable streams or per-binding workers).
    if let Some(sub_cfg) = parsed_cfg.as_ref() {
        let cfg = load_effective_mcp_config(host).ok();
        let installation = cfg
            .as_ref()
            .and_then(|c| c.instances.get(&sub_cfg.connector_id))
            .cloned();
        let trusted_provider = installation
            .as_ref()
            .and_then(source_host::derive_trusted_provider_id);
        let is_exclusive = sub_cfg.exclusive.is_some()
            || source_host::is_known_exclusive_provider(trusted_provider.as_deref());
        if is_exclusive {
            let existing = {
                let mut workers = host.inner.mcp_host.workers.lock().unwrap();
                workers.remove(&binding_id)
            };
            if let Some(existing) = existing {
                existing.cancel.cancel();
                let _ = existing.handle.await;
            }
            let Some(installation) = installation else {
                record_health_degraded(
                    host,
                    &owner_agent_id,
                    &binding_id,
                    generation,
                    "exclusive event source connector installation is missing",
                    Some(McpSubscriptionFailureKind::InvalidConfiguration),
                )
                .await;
                return false;
            };
            return attach_persisted_exclusive_binding(host, binding, sub_cfg, &installation).await;
        }
    }

    let admitted = if allow_coalesced {
        replayable_stream::admit(host, &binding)
    } else {
        None
    };

    loop {
        let existing_to_stop = {
            let mut workers = host.inner.mcp_host.workers.lock().unwrap();
            if let Some(existing) = workers.get(&binding_id) {
                if existing.generation > generation {
                    return false;
                }
                if existing.generation == generation
                    && existing.config_snapshot == config_snapshot
                    && !existing.handle.is_finished()
                {
                    return false;
                }
                workers.remove(&binding_id)
            } else {
                let cancel = host.inner.mcp_host.shutdown_token.child_token();
                let worker_cancel = cancel.clone();
                let worker_host = host.clone();
                let handle = if let Some(admission) = admitted {
                    replayable_stream::register(worker_host, binding, worker_cancel, admission)
                } else {
                    tokio::spawn(run_subscription_worker(worker_host, binding, worker_cancel))
                };
                workers.insert(
                    binding_id,
                    ActiveWorker {
                        owner_agent_id,
                        connector_id,
                        generation,
                        config_snapshot,
                        cancel,
                        handle,
                    },
                );
                return true;
            }
        };
        if let Some(existing) = existing_to_stop {
            existing.cancel.cancel();
            let _ = existing.handle.await;
        }
    }
}

async fn run_subscription_worker(
    host: RuntimeHost,
    binding: InboxBinding,
    cancel: CancellationToken,
) {
    let binding_id = binding.spec.binding_id.clone();
    let owner_agent_id = binding.spec.owner_agent_id.clone();
    let generation = binding.generation;

    let parsed: PersistedMcpSubscriptionConfig = match serde_json::from_value(binding.spec.config) {
        Ok(cfg) => cfg,
        Err(error) => {
            warn!(binding_id = %binding_id, %error, "invalid persisted MCP subscription config");
            record_health_degraded(
                &host,
                &owner_agent_id,
                &binding_id,
                generation,
                "invalid MCP subscription config",
                Some(McpSubscriptionFailureKind::InvalidConfiguration),
            )
            .await;
            return;
        }
    };

    if parsed.delivery_mode == "stream" {
        run_stream_worker(host, owner_agent_id, binding_id, generation, parsed, cancel).await;
    } else {
        run_poll_worker(host, owner_agent_id, binding_id, generation, parsed, cancel).await;
    }
}

async fn run_poll_worker(
    host: RuntimeHost,
    owner_agent_id: String,
    binding_id: String,
    generation: u64,
    sub_cfg: PersistedMcpSubscriptionConfig,
    cancel: CancellationToken,
) {
    let mut client: Option<McpClient> = None;
    let mut backoff = INITIAL_RETRY_BACKOFF;
    let mut conflict_backoff = PollConflictBackoff::default();

    loop {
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
                if sleep_or_cancel(backoff, sub_cfg.expires_at, &cancel).await {
                    break;
                }
                backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
                continue;
            }
        };

        let min_poll_ms = installation.min_poll_interval_ms();
        let transport_kind = installation.transport.kind_str().to_string();

        if client.is_none() {
            let options = match build_connect_options(
                &host.config().home_dir,
                &sub_cfg.connector_id,
                &installation,
                host.inner.mcp_host.credential_lock.clone(),
            )
            .await
            {
                Ok(opts) => opts,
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
                    if sleep_or_cancel(backoff, sub_cfg.expires_at, &cancel).await {
                        break;
                    }
                    backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
                    continue;
                }
            };
            match McpClient::connect(options).await {
                Ok(mut connected) => {
                    if cancel.is_cancelled() {
                        let _ = connected.close().await;
                        break;
                    }
                    match verify_connected_descriptor_for_legacy_worker(
                        &mut connected,
                        &installation,
                        &sub_cfg.event_name,
                        &transport_kind,
                    )
                    .await
                    {
                        Ok(()) => {
                            client = Some(connected);
                        }
                        Err(LegacyDescriptorCheckError::FailClosed(reason)) => {
                            let _ = connected.close().await;
                            record_health_degraded(
                                &host,
                                &owner_agent_id,
                                &binding_id,
                                generation,
                                &reason,
                                Some(McpSubscriptionFailureKind::InvalidConfiguration),
                            )
                            .await;
                            break;
                        }
                        Err(LegacyDescriptorCheckError::Retryable { summary, kind }) => {
                            let _ = connected.close().await;
                            record_health_degraded(
                                &host,
                                &owner_agent_id,
                                &binding_id,
                                generation,
                                &summary,
                                kind,
                            )
                            .await;
                            if sleep_or_cancel(backoff, sub_cfg.expires_at, &cancel).await {
                                break;
                            }
                            backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
                            continue;
                        }
                    }
                }
                Err(err) => {
                    let summary = if transport_kind == "stdio" {
                        stdio_poll_error_summary("connect", &err)
                    } else {
                        err.to_string()
                    };
                    record_health_degraded(
                        &host,
                        &owner_agent_id,
                        &binding_id,
                        generation,
                        &summary,
                        diagnosis::client_failure(&err, &transport_kind),
                    )
                    .await;
                    if sleep_or_cancel(backoff, sub_cfg.expires_at, &cancel).await {
                        break;
                    }
                    backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
                    continue;
                }
            }
        }

        let mut cursor = current.remote_checkpoint.clone();
        let mut next_delay = Duration::from_millis(min_poll_ms);
        let mut retired = false;
        let mut stop_loop = false;
        let mut failed_transport = false;

        for _ in 0..MAX_BURST_POLL_PAGES {
            if cancel.is_cancelled() {
                stop_loop = true;
                break;
            }
            match check_worker_authorization(
                &host,
                &owner_agent_id,
                &binding_id,
                generation,
                &sub_cfg,
            )
            .await
            {
                Ok(_) => {}
                Err(CommitError::StopWorker) => {
                    stop_loop = true;
                    break;
                }
                Err(CommitError::Retryable | CommitError::IdentityChanged) => {
                    next_delay = backoff;
                    backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
                    break;
                }
            }
            let Some(active_client) = client.as_mut() else {
                break;
            };
            let mut params = PollEventsParams::new(sub_cfg.event_name.clone());
            params.arguments = sub_cfg.arguments.clone();
            params.cursor = cursor.clone();
            params.max_events = Some(DEFAULT_POLL_MAX_EVENTS);

            let poll_outcome = tokio::select! {
                _ = cancel.cancelled() => {
                    stop_loop = true;
                    break;
                }
                res = active_client.poll_events_once(params) => res,
            };

            match poll_outcome {
                Ok(page) => {
                    let commit_res = commit_mcp_items(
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
                            fence: None,
                        },
                    )
                    .await;

                    match commit_res {
                        Ok(outcome) => {
                            backoff = INITIAL_RETRY_BACKOFF;
                            conflict_backoff = PollConflictBackoff::default();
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
                                retired = true;
                                break;
                            }
                            let suggested = page.next_poll_ms.unwrap_or(min_poll_ms);
                            next_delay = Duration::from_millis(suggested.max(min_poll_ms));
                            if !page.has_more {
                                break;
                            }
                        }
                        Err(CommitError::StopWorker) => {
                            stop_loop = true;
                            break;
                        }
                        Err(CommitError::Retryable | CommitError::IdentityChanged) => {
                            // Checkpoint was NOT advanced; back off and retry.
                            next_delay = backoff;
                            backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
                            break;
                        }
                    }
                }
                Err(err) if transport_kind == "stdio" && is_get_updates_conflict(&err) => {
                    record_health_degraded(
                        &host,
                        &owner_agent_id,
                        &binding_id,
                        generation,
                        &stdio_poll_error_summary("events/poll", &err),
                        Some(McpSubscriptionFailureKind::UpstreamConflict),
                    )
                    .await;
                    next_delay = conflict_backoff
                        .next_delay(min_poll_ms, uuid::Uuid::new_v4().as_u128() as u32);
                    // This is a plugin response on a healthy transport, not a page or disconnect.
                    break;
                }
                Err(err) => {
                    conflict_backoff = PollConflictBackoff::default();
                    let summary = if transport_kind == "stdio" {
                        stdio_poll_error_summary("events/poll", &err)
                    } else {
                        err.to_string()
                    };
                    record_health_degraded(
                        &host,
                        &owner_agent_id,
                        &binding_id,
                        generation,
                        &summary,
                        diagnosis::client_failure(&err, &transport_kind),
                    )
                    .await;
                    failed_transport = true;
                    next_delay = backoff;
                    backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
                    break;
                }
            }
        }

        if failed_transport {
            if let Some(old) = client.take() {
                let _ = old.close().await;
            }
        }
        if stop_loop || retired {
            break;
        }
        if sleep_or_cancel(next_delay, sub_cfg.expires_at, &cancel).await {
            break;
        }
    }

    if let Some(old) = client.take() {
        let _ = old.close().await;
    }
    debug!(binding_id = %binding_id, generation, "MCP poll worker exited");
}

fn is_get_updates_conflict(error: &McpError) -> bool {
    error.json_rpc_code() == Some(-32000)
        && error.remote_category(&[GET_UPDATES_CONFLICT]) == Some(GET_UPDATES_CONFLICT)
}

#[derive(Default)]
pub(super) struct PollConflictBackoff(u32);

impl PollConflictBackoff {
    pub(super) fn next_delay(&mut self, min_poll_ms: u64, sample: u32) -> Duration {
        self.0 = self.0.saturating_add(1);
        let base_ms = min_poll_ms.max(1_000);
        let cap_ms = base_ms.max(60_000);
        let upper_ms = base_ms
            .saturating_mul(2u64.saturating_pow(self.0))
            .min(cap_ms);
        // Scale uniform random bits to the inclusive interval (width at most 59,001 ms).
        let offset_ms = (u64::from(sample) * (upper_ms - base_ms + 1)) >> u32::BITS;
        Duration::from_millis(base_ms + offset_ms)
    }
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod poll_conflict_tests {
    use super::*;

    #[test]
    fn jitter_respects_floor_growth_and_saturation() {
        let mut low = PollConflictBackoff::default();
        let mut high = PollConflictBackoff::default();
        for upper in [2_000, 4_000, 8_000, 16_000, 32_000, 60_000, 60_000] {
            assert_eq!(low.next_delay(100, 0), Duration::from_secs(1));
            assert_eq!(high.next_delay(100, u32::MAX), Duration::from_millis(upper));
        }
        assert_eq!(
            PollConflictBackoff::default().next_delay(3_000, u32::MAX),
            Duration::from_secs(6)
        );
        for (min, expected) in [(0, 60_000), (90_000, 90_000), (u64::MAX, u64::MAX)] {
            let mut saturated = PollConflictBackoff(u32::MAX);
            assert_eq!(
                saturated.next_delay(min, u32::MAX),
                Duration::from_millis(expected)
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_is_independent_cancellable_and_resettable() {
        use futures_util::poll;
        use std::{pin::pin, task::Poll};
        use tokio::time::advance;

        let cancel = CancellationToken::new();
        let mut conflict = PollConflictBackoff::default();
        let mut first = pin!(sleep_or_cancel(
            conflict.next_delay(100, u32::MAX),
            None,
            &cancel
        ));
        let mut other = pin!(sleep_or_cancel(Duration::from_secs(1), None, &cancel));
        assert!(poll!(first.as_mut()).is_pending());
        assert!(poll!(other.as_mut()).is_pending());
        advance(Duration::from_secs(1)).await;
        assert_eq!(poll!(other.as_mut()), Poll::Ready(false));
        assert!(poll!(first.as_mut()).is_pending());
        advance(Duration::from_secs(1)).await;
        assert_eq!(poll!(first.as_mut()), Poll::Ready(false));

        let mut retry = pin!(sleep_or_cancel(
            conflict.next_delay(100, u32::MAX),
            None,
            &cancel
        ));
        assert!(poll!(retry.as_mut()).is_pending());
        advance(Duration::from_secs(2)).await;
        assert!(poll!(retry.as_mut()).is_pending());
        cancel.cancel();
        assert_eq!(poll!(retry.as_mut()), Poll::Ready(true));

        // The worker discards the streak after committing a successful page.
        conflict = PollConflictBackoff::default();
        assert_eq!(conflict.next_delay(100, u32::MAX), Duration::from_secs(2));
    }
}

// Do not format the underlying error on the stdio poll path. Only known
// categories, fixed operation names, and a numeric JSON-RPC code are safe here.
fn stdio_poll_error_summary(operation: &'static str, error: &McpError) -> String {
    use diagnosis::AUTHENTICATION_FAILED;
    if let Some(code) = error.json_rpc_code() {
        // These are diagnostic hints, not observed HTTP transport statuses.
        let cause = match error.remote_category(&[GET_UPDATES_CONFLICT, AUTHENTICATION_FAILED]) {
            Some(GET_UPDATES_CONFLICT) => "Telegram getUpdates HTTP 409 conflict",
            Some(AUTHENTICATION_FAILED) => "Telegram getUpdates authentication failed",
            _ => "unknown cause",
        };
        return format!("MCP stdio {operation}: JSON-RPC error {code} ({cause})");
    }
    let category = match error {
        McpError::PollCursorType {
            actual: actual @ ("boolean" | "number" | "array" | "object"),
        } => return format!("events/poll.cursor: expected string or null, got {actual}"),
        McpError::Protocol { .. } | McpError::PollCursorType { .. } => "invalid protocol response",
        McpError::Configuration => "invalid configuration",
        McpError::Authentication => "authentication failed",
        McpError::Timeout => "transport timed out",
        McpError::Disconnected => "transport disconnected",
        McpError::UnsupportedCapability => "unsupported capability",
        _ => "unknown local failure",
    };
    format!("MCP stdio {operation}: {category}")
}

async fn run_stream_worker(
    host: RuntimeHost,
    owner_agent_id: String,
    binding_id: String,
    generation: u64,
    sub_cfg: PersistedMcpSubscriptionConfig,
    cancel: CancellationToken,
) {
    let mut backoff = INITIAL_RETRY_BACKOFF;

    loop {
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
                if sleep_or_cancel(backoff, sub_cfg.expires_at, &cancel).await {
                    break;
                }
                backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
                continue;
            }
        };
        let transport_kind = installation.transport.kind_str().to_string();

        let options = match build_connect_options(
            &host.config().home_dir,
            &sub_cfg.connector_id,
            &installation,
            host.inner.mcp_host.credential_lock.clone(),
        )
        .await
        {
            Ok(opts) => opts,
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
                if sleep_or_cancel(backoff, sub_cfg.expires_at, &cancel).await {
                    break;
                }
                backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
                continue;
            }
        };

        let mut client = match McpClient::connect(options).await {
            Ok(mut client) => {
                if cancel.is_cancelled() {
                    let _ = client.close().await;
                    break;
                }
                match verify_connected_descriptor_for_legacy_worker(
                    &mut client,
                    &installation,
                    &sub_cfg.event_name,
                    &transport_kind,
                )
                .await
                {
                    Ok(()) => client,
                    Err(LegacyDescriptorCheckError::FailClosed(reason)) => {
                        let _ = client.close().await;
                        record_health_degraded(
                            &host,
                            &owner_agent_id,
                            &binding_id,
                            generation,
                            &reason,
                            Some(McpSubscriptionFailureKind::InvalidConfiguration),
                        )
                        .await;
                        break;
                    }
                    Err(LegacyDescriptorCheckError::Retryable { summary, kind }) => {
                        let _ = client.close().await;
                        record_health_degraded(
                            &host,
                            &owner_agent_id,
                            &binding_id,
                            generation,
                            &summary,
                            kind,
                        )
                        .await;
                        if sleep_or_cancel(backoff, sub_cfg.expires_at, &cancel).await {
                            break;
                        }
                        backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
                        continue;
                    }
                }
            }
            Err(err) => {
                record_health_degraded(
                    &host,
                    &owner_agent_id,
                    &binding_id,
                    generation,
                    &err.to_string(),
                    diagnosis::client_failure(&err, &transport_kind),
                )
                .await;
                if sleep_or_cancel(backoff, sub_cfg.expires_at, &cancel).await {
                    break;
                }
                backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
                continue;
            }
        };

        let mut stream_params = StreamEventsParams::new(sub_cfg.event_name.clone());
        stream_params.arguments = sub_cfg.arguments.clone();
        stream_params.cursor = current.remote_checkpoint.clone();

        let mut handle = match client.open_event_stream(stream_params).await {
            Ok(handle) => {
                if cancel.is_cancelled() {
                    let _ = client.close_event_stream(handle).await;
                    let _ = client.close().await;
                    break;
                }
                handle
            }
            Err(err) => {
                let _ = client.close().await;
                record_health_degraded(
                    &host,
                    &owner_agent_id,
                    &binding_id,
                    generation,
                    &err.to_string(),
                    diagnosis::client_failure(&err, &transport_kind),
                )
                .await;
                if sleep_or_cancel(backoff, sub_cfg.expires_at, &cancel).await {
                    break;
                }
                backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
                continue;
            }
        };

        // Transition opening -> active on open_event_stream confirmation.
        let initial_cursor = handle.latest_cursor().map(str::to_string);
        match commit_mcp_items(
            &host,
            &owner_agent_id,
            &binding_id,
            generation,
            &sub_cfg,
            &transport_kind,
            &[],
            McpBatchProgress::Stream {
                checkpoint: initial_cursor,
                gap_detected: None,
                activate_opening: true,
            },
        )
        .await
        {
            Ok(_) => {
                backoff = INITIAL_RETRY_BACKOFF;
            }
            Err(CommitError::StopWorker) => {
                let _ = client.close_event_stream(handle).await;
                let _ = client.close().await;
                break;
            }
            Err(CommitError::Retryable | CommitError::IdentityChanged) => {
                let _ = client.close_event_stream(handle).await;
                let _ = client.close().await;
                if sleep_or_cancel(backoff, sub_cfg.expires_at, &cancel).await {
                    break;
                }
                backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
                continue;
            }
        }

        let mut stop_permanently = false;
        let mut recheck = tokio::time::interval_at(
            tokio::time::Instant::now() + STREAM_AUTHORIZATION_INTERVAL,
            STREAM_AUTHORIZATION_INTERVAL,
        );
        recheck.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        'messages: loop {
            let ttl_sleep = async {
                match sub_cfg.expires_at {
                    Some(deadline) => {
                        let remaining = (deadline - Utc::now()).to_std().unwrap_or(Duration::ZERO);
                        tokio::time::sleep(remaining).await;
                    }
                    None => std::future::pending::<()>().await,
                }
            };

            let next_msg = {
                let receive = client.next_event_message(&mut handle);
                tokio::pin!(receive, ttl_sleep);
                loop {
                    tokio::select! {
                        _ = cancel.cancelled() => {
                            stop_permanently = true;
                            break 'messages;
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
                            stop_permanently = true;
                            break 'messages;
                        }
                        _ = recheck.tick() => {
                            if let Err(error) = check_worker_authorization(
                                &host, &owner_agent_id, &binding_id, generation, &sub_cfg,
                            ).await {
                                stop_permanently = matches!(error, CommitError::StopWorker);
                                break 'messages;
                            }
                        }
                        msg = &mut receive => break msg,
                    }
                }
            };

            match next_msg {
                Some(EventStreamMessage::Active {
                    cursor, truncated, ..
                }) => {
                    if let Err(error) = commit_mcp_items(
                        &host,
                        &owner_agent_id,
                        &binding_id,
                        generation,
                        &sub_cfg,
                        &transport_kind,
                        &[],
                        McpBatchProgress::Stream {
                            checkpoint: cursor,
                            gap_detected: truncated.then_some(true),
                            activate_opening: true,
                        },
                    )
                    .await
                    {
                        stop_permanently = matches!(error, CommitError::StopWorker);
                        break;
                    }
                }
                Some(EventStreamMessage::Event(item)) => {
                    let cursor = item.cursor.clone();
                    match commit_mcp_items(
                        &host,
                        &owner_agent_id,
                        &binding_id,
                        generation,
                        &sub_cfg,
                        &transport_kind,
                        &[item],
                        McpBatchProgress::Stream {
                            checkpoint: cursor,
                            gap_detected: None,
                            activate_opening: false,
                        },
                    )
                    .await
                    {
                        Ok(outcome) => {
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
                                stop_permanently = true;
                                break;
                            }
                        }
                        Err(CommitError::StopWorker) => {
                            stop_permanently = true;
                            break;
                        }
                        Err(CommitError::Retryable | CommitError::IdentityChanged) => {
                            // Reconnect from last committed checkpoint after backoff.
                            break;
                        }
                    }
                }
                Some(EventStreamMessage::Heartbeat { cursor }) => {
                    if let Some(cursor) = cursor {
                        if let Err(error) = commit_mcp_items(
                            &host,
                            &owner_agent_id,
                            &binding_id,
                            generation,
                            &sub_cfg,
                            &transport_kind,
                            &[],
                            McpBatchProgress::Stream {
                                checkpoint: Some(cursor),
                                gap_detected: None,
                                activate_opening: false,
                            },
                        )
                        .await
                        {
                            stop_permanently = matches!(error, CommitError::StopWorker);
                            break;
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
                Some(EventStreamMessage::Terminated) | None => {
                    break;
                }
                Some(_) => {}
            }
        }

        let _ = client.close_event_stream(handle).await;
        let _ = client.close().await;

        if stop_permanently {
            break;
        }
        if sleep_or_cancel(backoff, sub_cfg.expires_at, &cancel).await {
            break;
        }
        backoff = (backoff * 2).min(MAX_RETRY_BACKOFF);
    }

    debug!(binding_id = %binding_id, generation, "MCP stream worker exited");
}

struct CommitOutcome {
    inserted: usize,
    saw_terminal: bool,
}

enum CommitError {
    StopWorker,
    IdentityChanged,
    Retryable,
}

enum AuthorizationError {
    Revoked(&'static str),
    Unavailable,
}

const AUTHORIZATION_UNAVAILABLE: &str = "MCP subscription authorization could not be checked";

fn authorize_subscription(
    host: &RuntimeHost,
    agent_id: &str,
    subscription: &PersistedMcpSubscriptionConfig,
) -> Result<ConnectorInstanceConfigFile, AuthorizationError> {
    let cfg = load_effective_mcp_config(host).map_err(|_| AuthorizationError::Unavailable)?;
    let resolved = cfg
        .resolve_event_binding(
            agent_id,
            Some(&subscription.connector_id),
            &subscription.event_name,
            &subscription.arguments,
        )
        .map_err(|error| match error {
            McpBindingError::SourceUnavailable(_) | McpBindingError::GrantDenied(_) => {
                AuthorizationError::Revoked("revoked: grant removed or installation unavailable")
            }
            McpBindingError::AmbiguousSource { .. } => AuthorizationError::Unavailable,
        })?;
    if !resolved.allows_delivery(&subscription.delivery_mode) {
        return Err(AuthorizationError::Revoked(
            "revoked: delivery mode no longer granted",
        ));
    }
    Ok(resolved.installation.clone())
}

async fn check_worker_authorization(
    host: &RuntimeHost,
    agent_id: &str,
    binding_id: &str,
    generation: u64,
    subscription: &PersistedMcpSubscriptionConfig,
) -> Result<ConnectorInstanceConfigFile, CommitError> {
    match authorize_subscription(host, agent_id, subscription) {
        Ok(installation) => Ok(installation),
        Err(AuthorizationError::Revoked(reason)) => {
            retire_subscription(
                host,
                agent_id,
                binding_id,
                generation,
                Some(BindingStopReason::AuthorizationRevoked),
                Some(reason),
            )
            .await;
            Err(CommitError::StopWorker)
        }
        Err(AuthorizationError::Unavailable) => {
            record_health_degraded(
                host,
                agent_id,
                binding_id,
                generation,
                AUTHORIZATION_UNAVAILABLE,
                None,
            )
            .await;
            Err(CommitError::Retryable)
        }
    }
}

enum McpBatchProgress {
    Poll {
        cursor: Option<String>,
        truncated: bool,
        fence: Option<replayable_stream::Fence>,
    },
    Stream {
        checkpoint: Option<String>,
        gap_detected: Option<bool>,
        activate_opening: bool,
    },
}

async fn commit_mcp_items(
    host: &RuntimeHost,
    owner_agent_id: &str,
    binding_id: &str,
    generation: u64,
    subscription: &PersistedMcpSubscriptionConfig,
    transport_kind: &str,
    items: &[EventItem],
    progress: McpBatchProgress,
) -> Result<CommitOutcome, CommitError> {
    let normalized: Vec<NormalizedEvent> = items
        .iter()
        .map(|item| normalize_event_item(item, &subscription.connector_id, transport_kind))
        .collect();

    let owner = owner_agent_id.to_string();
    let bid = binding_id.to_string();
    let now = Utc::now();
    let auth_host = host.clone();
    let subscription = subscription.clone();

    let result = host
        .with_inbox(move |store| {
            let scope = BindingScope {
                owner_agent_id: &owner,
                binding_id: &bid,
                generation,
            };
            let incoming: Vec<IncomingEvent<'_>> = normalized
                .iter()
                .map(|ev| IncomingEvent {
                    external_event_id: ev.external_event_id.as_deref(),
                    business_keys: BusinessKeys::from_plugin(
                        ev.entity_key.as_deref(),
                        ev.operation_key.as_deref(),
                    ),
                    source: &ev.source,
                    event_name: &ev.event_name,
                    subject: ev.subject.as_deref(),
                    group_key: ev.group_key.as_deref(),
                    wake_class: ev.wake_class,
                    summary: &ev.summary,
                    provenance: &ev.provenance,
                    occurred_at: ev.occurred_at,
                    payload: Some(IncomingPayload {
                        content_type: "application/json",
                        bytes: &ev.payload_bytes,
                    }),
                })
                .collect();
            let config_path = persisted_config_path(&auth_host.config().home_dir);
            // Linearize authorization and inbox commit against operator writes.
            with_persisted_config_read_lock(&config_path, || {
                let installation = match authorize_subscription(&auth_host, &owner, &subscription) {
                    Ok(installation) => installation,
                    Err(AuthorizationError::Revoked(reason)) => {
                        store.retire_mcp_subscription_binding(
                            scope,
                            Some(BindingStopReason::AuthorizationRevoked),
                            Some(reason),
                            Utc::now(),
                        )?;
                        return Ok(None);
                    }
                    Err(AuthorizationError::Unavailable) => {
                        return Err(InboxError::Invalid(AUTHORIZATION_UNAVAILABLE));
                    }
                };
                let receipts = match progress {
                    McpBatchProgress::Poll {
                        cursor,
                        truncated,
                        fence,
                    } => {
                        if let Some(fence) = fence {
                            if fence.cancel.is_cancelled() {
                                return Ok(None);
                            }
                            if subscription.expires_at.is_some_and(|ttl| ttl <= Utc::now()) {
                                store.retire_mcp_subscription_binding(
                                    scope,
                                    Some(BindingStopReason::Expired),
                                    None,
                                    Utc::now(),
                                )?;
                                return Ok(None);
                            }
                            // Lock order: persisted config, credential store, inbox transaction.
                            let _credential_guard =
                                fence.lock_identity(&auth_host, &installation)?;
                            store.ingest_poll_page_if_current(
                                scope,
                                &incoming,
                                cursor.as_deref(),
                                truncated,
                                now,
                                fence.checkpoint.as_deref(),
                                &fence.config,
                            )?
                        } else {
                            store.ingest_poll_page(
                                scope,
                                &incoming,
                                cursor.as_deref(),
                                truncated,
                                now,
                            )?
                        }
                    }
                    McpBatchProgress::Stream {
                        checkpoint,
                        gap_detected,
                        activate_opening,
                    } => {
                        let progress = BatchProgress {
                            remote_checkpoint: checkpoint.as_deref(),
                            gap_detected,
                        };
                        if activate_opening {
                            store.activate_and_ingest_batch(scope, &incoming, progress, now)?
                        } else {
                            store.ingest_batch(scope, &incoming, progress, now)?
                        }
                    }
                };
                let saw_terminal = normalized.iter().zip(&receipts).any(|(event, receipt)| {
                    event.terminal && !matches!(receipt, Receipt::Filtered)
                });
                Ok(Some((receipts, saw_terminal)))
            })
            .map_err(|_| InboxError::Invalid("failed to lock MCP configuration for delivery"))?
        })
        .await;

    match result {
        Ok(None) => Err(CommitError::StopWorker),
        Ok(Some((receipts, saw_terminal))) => {
            let inserted = receipts
                .iter()
                .filter(|r| matches!(r, Receipt::Inserted(_)))
                .count();
            Ok(CommitOutcome {
                inserted,
                saw_terminal,
            })
        }
        Err(error) => match error.downcast_ref::<InboxError>() {
            Some(
                InboxError::StaleGeneration { .. }
                | InboxError::BindingNotFound
                | InboxError::ScopeMismatch
                | InboxError::BindingInactive(BindingStatus::Revoked | BindingStatus::Paused),
            ) => Err(CommitError::StopWorker),
            Some(InboxError::Invalid("poll identity changed")) => Err(CommitError::IdentityChanged),
            Some(InboxError::Backpressure(_)) => Err(CommitError::Retryable),
            _ => {
                warn!(binding_id = %binding_id, %error, "MCP inbox batch commit failed");
                record_health_degraded(
                    host,
                    owner_agent_id,
                    binding_id,
                    generation,
                    "MCP inbox batch commit failed",
                    None,
                )
                .await;
                Err(CommitError::Retryable)
            }
        },
    }
}

struct NormalizedEvent {
    external_event_id: Option<String>,
    entity_key: Option<String>,
    operation_key: Option<String>,
    source: String,
    event_name: String,
    subject: Option<String>,
    group_key: Option<String>,
    wake_class: WakeClass,
    summary: String,
    provenance: Value,
    occurred_at: DateTime<Utc>,
    payload_bytes: Vec<u8>,
    terminal: bool,
}

fn normalize_event_item(
    item: &EventItem,
    connector_id: &str,
    transport_kind: &str,
) -> NormalizedEvent {
    let inbox_meta = item
        ._meta
        .as_ref()
        .and_then(|meta| meta.get("io.holon.inbox"))
        .and_then(Value::as_object);

    let subject = inbox_meta
        .and_then(|m| m.get("subject"))
        .and_then(Value::as_str)
        .map(|s| truncate_chars(s.trim(), MAX_LABEL_CHARS))
        .filter(|s| !s.is_empty());

    let group_key = inbox_meta
        .and_then(|m| m.get("groupKey"))
        .and_then(Value::as_str)
        .map(|s| truncate_chars(s.trim(), MCP_GROUP_KEY_MAX_CHARS))
        .filter(|s| !s.is_empty());

    let wake_class = match inbox_meta
        .and_then(|m| m.get("wakeClass"))
        .and_then(Value::as_str)
    {
        Some("immediate") => WakeClass::Immediate,
        Some("record_only") => WakeClass::RecordOnly,
        _ => WakeClass::Windowed,
    };

    let terminal = inbox_meta
        .and_then(|m| m.get("lifecycle"))
        .and_then(|l| l.get("terminal"))
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let summary = inbox_meta
        .and_then(|m| m.get("summary"))
        .and_then(Value::as_str)
        .map(|s| truncate_chars(s.trim(), MAX_SUMMARY_CHARS))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            truncate_chars(
                &format!("{} ({})", item.name, item.event_id),
                MAX_SUMMARY_CHARS,
            )
        });

    let occurred_at = item
        .timestamp
        .as_deref()
        .and_then(|ts| DateTime::parse_from_rfc3339(ts).ok())
        .map(|dt| dt.to_utc())
        .unwrap_or_else(Utc::now);

    let payload_bytes = serde_json::to_vec(&item.data).unwrap_or_else(|_| b"{}".to_vec());

    // Strict trust boundary: provenance and authority_class are always host-owned.
    let provenance = json!({
        "authority_class": "integration_signal",
        "kind": "mcp_event",
        "connector_id": connector_id,
        "transport": transport_kind,
        "event_name": item.name,
        "terminal": terminal,
    });

    // Strict trust boundary: only top-level plugin keys are accepted, never payload or `_meta`.
    let business_keys =
        BusinessKeys::from_plugin(item.entity_key.as_deref(), item.operation_key.as_deref());

    NormalizedEvent {
        external_event_id: (!item.event_id.trim().is_empty()).then(|| item.event_id.clone()),
        entity_key: business_keys.entity().map(str::to_owned),
        operation_key: business_keys.operation().map(str::to_owned),
        source: format!("mcp:{connector_id}"),
        event_name: item.name.clone(),
        subject,
        group_key,
        wake_class,
        summary,
        provenance,
        occurred_at,
        payload_bytes,
        terminal,
    }
}

async fn load_current_binding(
    host: &RuntimeHost,
    owner_agent_id: &str,
    binding_id: &str,
    generation: u64,
) -> Option<InboxBinding> {
    let owner = owner_agent_id.to_string();
    let bid = binding_id.to_string();
    match host
        .with_inbox(move |store| store.get_binding(&owner, &bid))
        .await
    {
        Ok(Some(binding))
            if binding.generation == generation
                && matches!(
                    binding.spec.status,
                    BindingStatus::Opening | BindingStatus::Active | BindingStatus::Degraded
                ) =>
        {
            Some(binding)
        }
        _ => None,
    }
}

async fn record_health_degraded(
    host: &RuntimeHost,
    owner_agent_id: &str,
    binding_id: &str,
    generation: u64,
    error_message: &str,
    evidence: Option<McpSubscriptionFailureKind>,
) {
    let owner = owner_agent_id.to_string();
    let bid = binding_id.to_string();
    let sanitized = truncate_chars(error_message, 200);
    let _ = host
        .with_inbox(move |store| {
            let scope = BindingScope {
                owner_agent_id: &owner,
                binding_id: &bid,
                generation,
            };
            store.set_mcp_subscription_failure(scope, &sanitized, evidence, Utc::now())
        })
        .await;
}

async fn retire_subscription(
    host: &RuntimeHost,
    owner_agent_id: &str,
    binding_id: &str,
    generation: u64,
    stop_reason: Option<BindingStopReason>,
    last_error: Option<&str>,
) {
    let owner = owner_agent_id.to_string();
    let bid = binding_id.to_string();
    let last_error = last_error.map(str::to_owned);
    let _ = host
        .with_inbox(move |store| {
            let scope = BindingScope {
                owner_agent_id: &owner,
                binding_id: &bid,
                generation,
            };
            store.retire_mcp_subscription_binding(
                scope,
                stop_reason,
                last_error.as_deref(),
                Utc::now(),
            )
        })
        .await;
}

async fn sleep_or_cancel(
    duration: Duration,
    expires_at: Option<DateTime<Utc>>,
    cancel: &CancellationToken,
) -> bool {
    let effective = match expires_at {
        Some(deadline) => {
            let until_expiry = (deadline - Utc::now()).to_std().unwrap_or(Duration::ZERO);
            duration.min(until_expiry)
        }
        None => duration,
    };
    tokio::select! {
        _ = cancel.cancelled() => true,
        _ = tokio::time::sleep(effective) => false,
    }
}

enum LegacyDescriptorCheckError {
    FailClosed(String),
    Retryable {
        summary: String,
        kind: Option<McpSubscriptionFailureKind>,
    },
}

fn build_attach_request(
    binding: &InboxBinding,
    sub_cfg: &PersistedMcpSubscriptionConfig,
    installation: &ConnectorInstanceConfigFile,
) -> Result<source_host::AttachSubscriptionRequest, source_host::SourceHostError> {
    let provider_id = source_host::derive_exclusive_provider_id(installation)?;
    let trusted_provider = source_host::derive_trusted_provider_id(installation);
    let known_exclusive = source_host::is_known_exclusive_provider(trusted_provider.as_deref());
    let installation_scope = Map::new();
    let compat_digest =
        source_host::installation_compatibility_digest(installation, &installation_scope);
    Ok(source_host::AttachSubscriptionRequest {
        binding_id: binding.spec.binding_id.clone(),
        binding_generation: binding.generation,
        owner_agent_id: binding.spec.owner_agent_id.clone(),
        connector_id: sub_cfg.connector_id.clone(),
        trusted_provider_id: provider_id,
        event_name: sub_cfg.event_name.clone(),
        delivery_mode: sub_cfg.delivery_mode.clone(),
        arguments: sub_cfg.arguments.clone(),
        installation_scope,
        installation_compatibility: compat_digest,
        known_exclusive_source: known_exclusive,
        min_poll_interval_ms: installation.min_poll_interval_ms.unwrap_or(1_000),
    })
}

async fn attach_persisted_exclusive_binding(
    host: &RuntimeHost,
    binding: InboxBinding,
    sub_cfg: &PersistedMcpSubscriptionConfig,
    installation: &ConnectorInstanceConfigFile,
) -> bool {
    let binding_id = binding.spec.binding_id.clone();
    let owner_agent_id = binding.spec.owner_agent_id.clone();
    let generation = binding.generation;

    let attach_req = match build_attach_request(&binding, sub_cfg, installation) {
        Ok(req) => req,
        Err(err) => {
            record_health_degraded(
                host,
                &owner_agent_id,
                &binding_id,
                generation,
                &err.to_string(),
                source_host_failure_kind(&err),
            )
            .await;
            return false;
        }
    };

    if binding.spec.status == BindingStatus::Opening {
        let owner = owner_agent_id.clone();
        let bid = binding_id.clone();
        let _ = host
            .with_inbox(move |store| {
                store.set_binding_status(
                    BindingScope {
                        owner_agent_id: &owner,
                        binding_id: &bid,
                        generation,
                    },
                    BindingStatus::Active,
                    Utc::now(),
                )
            })
            .await;
    }

    let manager = host.inner.mcp_host.exclusive.manager(host);
    let cancel = host.inner.mcp_host.shutdown_token.child_token();
    match manager.attach_subscription(attach_req, cancel).await {
        Ok(_) => {
            host.inner.mcp_host.exclusive.ensure_drainer_started(host);
            host.inner.mcp_host.exclusive.notify_drain();
            true
        }
        Err(err) => {
            record_health_degraded(
                host,
                &owner_agent_id,
                &binding_id,
                generation,
                &err.to_string(),
                source_host_failure_kind(&err),
            )
            .await;
            false
        }
    }
}

fn map_resolve_client_error(error: McpError) -> McpHostError {
    if error.json_rpc_code() == Some(-32601) || matches!(error, McpError::UnsupportedCapability) {
        return McpHostError::UnsupportedCapability(
            "MCP server does not support events/resolve for exclusive event source".to_string(),
        );
    }
    McpHostError::Client(error)
}

fn map_source_host_error(error: source_host::SourceHostError) -> McpHostError {
    use source_host::SourceHostError;
    match error {
        SourceHostError::AuthorizationDenied { reason } => {
            McpHostError::GrantDenied(reason.to_string())
        }
        SourceHostError::SourceConflict { reason } => {
            McpHostError::SourceConflict(reason.to_string())
        }
        SourceHostError::ProgressStore(source_host::StreamProgressError::Conflict(reason)) => {
            McpHostError::SourceConflict(reason)
        }
        SourceHostError::MissingConsumptionDeclaration { .. }
        | SourceHostError::UnsupportedContractVersion { .. }
        | SourceHostError::InvalidConsumptionDeclaration(_)
        | SourceHostError::NotExclusiveSource { .. }
        | SourceHostError::UnsupportedCapability(_) => {
            McpHostError::UnsupportedCapability(error.to_string())
        }
        SourceHostError::InvalidResolveRequest(_)
        | SourceHostError::InvalidVerifiedIdentity { .. }
        | SourceHostError::InvalidIntakeArguments { .. }
        | SourceHostError::StaleBindingGeneration { .. } => {
            McpHostError::InvalidArguments(error.to_string())
        }
        SourceHostError::DescriptorNotFound { .. }
        | SourceHostError::IdentityUnavailable { .. }
        | SourceHostError::ResolveFailed { .. }
        | SourceHostError::AuthorizationUnavailable
        | SourceHostError::StopConfirmationFailed
        | SourceHostError::HostNotFound { .. }
        | SourceHostError::Cancelled
        | SourceHostError::ShuttingDown
        | SourceHostError::ProgressStore(_) => McpHostError::SourceUnavailable(error.to_string()),
    }
}

fn source_host_failure_kind(
    error: &source_host::SourceHostError,
) -> Option<McpSubscriptionFailureKind> {
    use source_host::SourceHostError;
    match error {
        SourceHostError::MissingConsumptionDeclaration { .. }
        | SourceHostError::UnsupportedContractVersion { .. }
        | SourceHostError::InvalidConsumptionDeclaration(_)
        | SourceHostError::InvalidResolveRequest(_)
        | SourceHostError::InvalidVerifiedIdentity { .. }
        | SourceHostError::InvalidIntakeArguments { .. }
        | SourceHostError::UnsupportedCapability(_)
        | SourceHostError::DescriptorNotFound { .. }
        | SourceHostError::NotExclusiveSource { .. } => {
            Some(McpSubscriptionFailureKind::InvalidConfiguration)
        }
        SourceHostError::AuthorizationDenied { .. } => {
            Some(McpSubscriptionFailureKind::CredentialsUnavailable)
        }
        SourceHostError::SourceConflict { .. } | SourceHostError::StopConfirmationFailed => {
            Some(McpSubscriptionFailureKind::UpstreamConflict)
        }
        SourceHostError::ResolveFailed { code, .. } => match *code {
            "AUTHENTICATION_FAILED" | "PERMISSION_DENIED" => {
                Some(McpSubscriptionFailureKind::CredentialsUnavailable)
            }
            "UPSTREAM_UNAVAILABLE" | "RATE_LIMITED" => {
                Some(McpSubscriptionFailureKind::TemporaryNetworkFailure)
            }
            "GET_UPDATES_CONFLICT" => Some(McpSubscriptionFailureKind::UpstreamConflict),
            _ => Some(McpSubscriptionFailureKind::InvalidConfiguration),
        },
        _ => None,
    }
}

fn ensure_legacy_consumption_allowed(
    installation: &ConnectorInstanceConfigFile,
    descriptor: &EventDescriptor,
    event_name: &str,
) -> Result<(), String> {
    let trusted_provider = source_host::derive_trusted_provider_id(installation);
    let known_exclusive = source_host::is_known_exclusive_provider(trusted_provider.as_deref());
    match source_host::classify_consumption_declaration(descriptor, known_exclusive) {
        Ok(source_host::ConsumptionPath::ReplayableExistingPath) => Ok(()),
        Ok(source_host::ConsumptionPath::ExclusiveSingleConsumer { .. }) => Err(format!(
            "exclusive single-consumer event '{event_name}' cannot run on a legacy poll/stream worker"
        )),
        Err(err) => Err(err.to_string()),
    }
}

async fn verify_connected_descriptor_for_legacy_worker(
    client: &mut McpClient,
    installation: &ConnectorInstanceConfigFile,
    event_name: &str,
    transport_kind: &str,
) -> Result<(), LegacyDescriptorCheckError> {
    let descriptor = match find_event_descriptor(client, event_name).await {
        Ok(descriptor) => descriptor,
        Err(McpHostError::Client(err)) => {
            let summary = if transport_kind == "stdio" {
                stdio_poll_error_summary("events/list", &err)
            } else {
                err.to_string()
            };
            return Err(LegacyDescriptorCheckError::Retryable {
                summary,
                kind: diagnosis::client_failure(&err, transport_kind),
            });
        }
        Err(err) => {
            return Err(LegacyDescriptorCheckError::FailClosed(err.to_string()));
        }
    };
    ensure_legacy_consumption_allowed(installation, &descriptor, event_name)
        .map_err(LegacyDescriptorCheckError::FailClosed)
}

async fn find_event_descriptor(
    client: &mut McpClient,
    event_name: &str,
) -> Result<EventDescriptor, McpHostError> {
    let mut cursor = None;
    for _ in 0..MAX_EVENT_CATALOG_PAGES {
        let page = client
            .list_events_page(ListEventsParams { cursor })
            .await
            .map_err(|err| match err {
                McpError::UnsupportedCapability => McpHostError::UnsupportedCapability(
                    "MCP server does not support events/list".to_string(),
                ),
                other => McpHostError::Client(other),
            })?;
        if let Some(found) = page.events.into_iter().find(|d| d.name == event_name) {
            return Ok(found);
        }
        match page.next_cursor {
            Some(next) if !next.is_empty() => cursor = Some(next),
            _ => break,
        }
    }
    Err(McpHostError::SourceUnavailable(format!(
        "event '{event_name}' is not advertised by the MCP server"
    )))
}

fn select_delivery_mode(
    advertised: &[String],
    grant: &ResolvedMcpEventBinding<'_>,
    preference: McpDeliveryPreference,
) -> Result<String, McpHostError> {
    let server_supports = |mode: &str| {
        if advertised.is_empty() {
            mode == "poll"
        } else {
            advertised.iter().any(|m| m == mode)
        }
    };
    let candidates: &[&str] = match preference {
        McpDeliveryPreference::Poll => &["poll"],
        McpDeliveryPreference::Stream => &["stream"],
        McpDeliveryPreference::Auto => &["stream", "poll"],
    };
    for mode in candidates {
        if server_supports(mode) && grant.allows_delivery(mode) {
            return Ok((*mode).to_string());
        }
    }
    Err(McpHostError::UnsupportedCapability(format!(
        "no mutually supported delivery mode (requested={preference:?}, advertised={advertised:?})"
    )))
}

fn validate_arguments_against_schema(
    arguments: &Map<String, Value>,
    schema: Option<&Value>,
) -> Result<(), McpHostError> {
    let Some(schema_obj) = schema.and_then(Value::as_object) else {
        return Ok(());
    };
    if let Some(required) = schema_obj.get("required").and_then(Value::as_array) {
        for key in required.iter().filter_map(Value::as_str) {
            if !arguments.contains_key(key) {
                return Err(McpHostError::InvalidArguments(format!(
                    "missing required event argument '{key}'"
                )));
            }
        }
    }
    if schema_obj
        .get("additionalProperties")
        .and_then(Value::as_bool)
        == Some(false)
    {
        if let Some(props) = schema_obj.get("properties").and_then(Value::as_object) {
            for key in arguments.keys() {
                if !props.contains_key(key) {
                    return Err(McpHostError::InvalidArguments(format!(
                        "unexpected event argument '{key}'"
                    )));
                }
            }
        }
    }
    if let Some(props) = schema_obj.get("properties").and_then(Value::as_object) {
        for (key, value) in arguments {
            if let Some(prop_type) = props
                .get(key)
                .and_then(|p| p.get("type"))
                .and_then(Value::as_str)
            {
                let matches = match prop_type {
                    "string" => value.is_string(),
                    "integer" => value.is_i64() || value.is_u64(),
                    "number" => value.is_number(),
                    "boolean" => value.is_boolean(),
                    "array" => value.is_array(),
                    "object" => value.is_object(),
                    "null" => value.is_null(),
                    _ => true,
                };
                if !matches {
                    return Err(McpHostError::InvalidArguments(format!(
                        "event argument '{key}' does not match expected JSON Schema type '{prop_type}'"
                    )));
                }
            }
        }
    }
    Ok(())
}

fn canonical_json_object(map: &Map<String, Value>) -> String {
    fn canonicalize(value: &Value) -> Value {
        match value {
            Value::Object(obj) => {
                let sorted: BTreeMap<&String, Value> =
                    obj.iter().map(|(k, v)| (k, canonicalize(v))).collect();
                let mut out = Map::new();
                for (k, v) in sorted {
                    out.insert(k.clone(), v);
                }
                Value::Object(out)
            }
            Value::Array(arr) => Value::Array(arr.iter().map(canonicalize).collect()),
            other => other.clone(),
        }
    }
    serde_json::to_string(&canonicalize(&Value::Object(map.clone())))
        .unwrap_or_else(|_| "{}".into())
}

fn summary_from_binding(binding: InboxBinding) -> McpSubscriptionSummary {
    let parsed: Option<PersistedMcpSubscriptionConfig> =
        serde_json::from_value(binding.spec.config).ok();
    McpSubscriptionSummary {
        binding_id: binding.spec.binding_id,
        owner_agent_id: binding.spec.owner_agent_id,
        connector_id: parsed
            .as_ref()
            .map(|p| p.connector_id.clone())
            .unwrap_or_default(),
        event_name: parsed
            .as_ref()
            .map(|p| p.event_name.clone())
            .unwrap_or_default(),
        arguments: parsed
            .as_ref()
            .map(|p| p.arguments.clone())
            .unwrap_or_default(),
        delivery_mode: parsed
            .as_ref()
            .map(|p| p.delivery_mode.clone())
            .unwrap_or_else(|| "poll".to_string()),
        status: binding.spec.status,
        stop_reason: binding.stop_reason,
        generation: binding.generation,
        notify_policy: binding.spec.notify_policy,
        quiet_window_ms: binding.spec.quiet_window_ms,
        max_hold_ms: binding.spec.max_hold_ms,
        filters: parsed.as_ref().and_then(|p| p.filters.clone()),
        retire_on_terminal: parsed
            .as_ref()
            .map(|p| p.retire_on_terminal)
            .unwrap_or(true),
        expires_at: parsed.and_then(|p| p.expires_at),
        remote_checkpoint: binding.remote_checkpoint,
        gap_detected: binding.gap_detected,
        last_error: binding.last_error,
        created_at: binding.created_at,
        updated_at: binding.updated_at,
    }
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod business_keys_tests;
