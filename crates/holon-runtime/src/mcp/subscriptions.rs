//! `BindingKind::McpSubscription` supervisor (`poll` + `stream` workers),
//! `_meta["io.holon.inbox"]` wake-gate normalization, and auto-retirement.

use super::{
    credentials::build_connect_options, diagnosis, load_effective_mcp_config, ActiveWorker,
    ExclusiveCollectionPath, McpDeliveryPreference, McpHostError, McpSubscriptionAddRequest,
    McpSubscriptionAddResult, McpSubscriptionDiagnosticItem, McpSubscriptionRemoveResult,
    McpSubscriptionSummary, PersistedExclusiveSubscriptionMetadata, PersistedMcpSubscriptionConfig,
};
use crate::host::RuntimeHost;
use chrono::{DateTime, TimeDelta, Utc};
use holon_client::wire::ExclusiveEventSourcesStatus;
use holon_config::{
    persisted_config_path, with_persisted_config_read_lock, ConnectorInstanceConfigFile,
    McpBindingError, McpDeliveryCapability, ResolvedMcpEventBinding,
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
use tracing::warn;
use uxc_mcp::{
    EventDescriptor, EventItem, ListEventsParams, McpClient, McpError, PollEventsParams,
};

pub(crate) const LEGACY_EXCLUSIVE_MIGRATION_REQUIRED: &str = "legacy exclusive Resolve/Collect configuration is no longer supported (events/resolve and events/collect were removed); upgrade to a standard Push plugin and run explicit migration";

fn is_legacy_exclusive_binding(
    sub_cfg: &PersistedMcpSubscriptionConfig,
    trusted_provider: Option<&str>,
) -> bool {
    !sub_cfg.is_exclusive_push()
        && (sub_cfg.exclusive.is_some()
            || source_host::is_known_exclusive_provider(trusted_provider))
}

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
pub mod exclusive_identity;
pub mod exclusive_lease;
pub mod exclusive_migration;
mod replayable_stream;
pub mod server_host;
pub mod source_host;
pub(crate) use exclusive_dispatch::{ExclusiveBindingDoctorContext, ExclusiveDispatcher};
pub(crate) use replayable_stream::ReplayableStreams;
pub(crate) use server_host::McpServerHost;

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
    let exclusive_push_policy = crate::mcp::effective_exclusive_push_admission(host);

    let canonical_args_json = canonical_json_object(&request.arguments);
    let binding_id = mcp_subscription_binding_id(
        agent_id,
        &connector_id,
        &request.event_name,
        &canonical_args_json,
    );
    let existing_active_cfg = {
        let check_owner = agent_id.to_string();
        let check_bid = binding_id.clone();
        host.with_inbox(move |store| store.get_binding(&check_owner, &check_bid))
            .await
            .map_err(McpHostError::Storage)?
            .filter(|binding| {
                binding.spec.kind == BindingKind::McpSubscription
                    && matches!(
                        binding.spec.status,
                        BindingStatus::Opening
                            | BindingStatus::Active
                            | BindingStatus::Degraded
                            | BindingStatus::Paused
                    )
            })
            .and_then(|binding| {
                serde_json::from_value::<PersistedMcpSubscriptionConfig>(binding.spec.config).ok()
            })
    };
    if let Some(ref existing_cfg) = existing_active_cfg {
        if is_legacy_exclusive_binding(existing_cfg, trusted_provider.as_deref()) {
            return Err(McpHostError::SourceConflict(format!(
                "existing binding '{binding_id}' uses removed legacy exclusive configuration; run explicit migration to standard Push instead of overwriting or resetting cursor"
            )));
        }
    }
    let existing_active_delivery_mode = existing_active_cfg
        .filter(|cfg| cfg.exclusive.is_none())
        .map(|cfg| cfg.delivery_mode);

    // Connect and verify server capability + EventDescriptor + inputSchema
    // before admitting or modifying any inbox binding (zero legacy
    // events/resolve or events/collect RPCs).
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

        match path {
            source_host::ConsumptionPath::ExclusiveStandardPush => {
                let source_kind = exclusive_identity::classify_exclusive_push_source(
                    trusted_provider.as_deref(),
                    &request.event_name,
                )
                .map_err(|e| e.into_host_error())?
                .ok_or_else(|| {
                    McpHostError::UnsupportedCapability(format!(
                        "event '{}' on connector '{connector_id}' is not a recognized exclusive Push source",
                        request.event_name
                    ))
                })?;
                if !source_kind.is_admitted(exclusive_push_policy) {
                    return Err(McpHostError::UnsupportedCapability(
                        "standard push admission is disabled for this exclusive source".to_owned(),
                    ));
                }
                if matches!(request.delivery, Some(McpDeliveryPreference::Poll)) {
                    return Err(McpHostError::UnsupportedCapability(
                        "exclusive standard push source does not support poll delivery; do not downgrade to poll".to_owned(),
                    ));
                }
                if !descriptor_supports_persisted_mode(&descriptor.delivery, "push") {
                    return Err(McpHostError::UnsupportedCapability(format!(
                        "exclusive source '{}' does not advertise standard push delivery (advertised={:?}); upgrade to a standard Push plugin and run explicit migration",
                        request.event_name, descriptor.delivery
                    )));
                }
                let delivery_mode = select_delivery_mode(
                    &descriptor.delivery,
                    &resolved,
                    McpDeliveryPreference::Stream,
                )?;
                Ok::<(String, Option<exclusive_identity::ExclusivePushSourceKind>, bool), McpHostError>((
                    delivery_mode,
                    Some(source_kind),
                    false,
                ))
            }
            source_host::ConsumptionPath::ReplayableExistingPath => {
                let delivery_mode = match (existing_active_delivery_mode.as_deref(), request.delivery) {
                    (Some(persisted_mode), None | Some(McpDeliveryPreference::Auto)) => {
                        if !resolved.allows_delivery(persisted_mode) {
                            return Err(McpHostError::GrantDenied(format!(
                                "persisted delivery mode '{persisted_mode}' is no longer granted"
                            )));
                        }
                        if !descriptor_supports_persisted_mode(&descriptor.delivery, persisted_mode) {
                            return Err(McpHostError::UnsupportedCapability(format!(
                                "persisted delivery mode '{persisted_mode}' for event '{}' is no longer advertised by the MCP server (advertised={:?})",
                                request.event_name, descriptor.delivery
                            )));
                        }
                        persisted_mode.to_owned()
                    }
                    _ => select_delivery_mode(
                        &descriptor.delivery,
                        &resolved,
                        request.delivery.unwrap_or_default(),
                    )?,
                };
                let verified_replayable_stream = matches!(
                    replayable_stream::verify_replayable_stream_semantics(&discovery, &descriptor),
                    replayable_stream::ReplayableVerification::VerifiedCursorReplay
                );
                Ok((delivery_mode, None, verified_replayable_stream))
            }
        }
    }
    .await;
    let _ = client.close().await;
    let (delivery_mode, exclusive_push_kind, verified_replayable_stream) = discovery_result?;

    // For exclusive standard Push sources, verify upstream identity directly
    // from trusted config + current-generation credentials and check shared
    // exclusive lease compatibility BEFORE admitting binding.
    let exclusive_push_metadata = if let Some(source_kind) = exclusive_push_kind {
        let verified = exclusive_identity::verify_exclusive_push_identity(
            &host.config().home_dir,
            &connector_id,
            &installation,
            host.inner.mcp_host.credential_lock.clone(),
            source_kind,
            exclusive_push_policy,
        )
        .await
        .map_err(|e| e.into_host_error())?;

        let tuning = host.inner.mcp_host.server_host.tuning();
        let spec = server_host::keys::derive_server_instance_spec(
            &host.config().home_dir,
            &cfg,
            agent_id,
            &connector_id,
            &installation,
            host.inner.mcp_host.credential_lock.clone(),
            &tuning.isolation_context,
        )
        .await?;
        if verified.credential_revision != spec.credential_revision {
            return Err(McpHostError::SourceUnavailable(
                "exclusive connector credentials rotated during verification; retry".to_owned(),
            ));
        }
        host.inner
            .mcp_host
            .exclusive_coordinator
            .check_standard_push_compatibility(&verified.exclusive_host_key, &spec.key)
            .map_err(|err| McpHostError::SourceConflict(err.to_string()))?;

        Some(PersistedExclusiveSubscriptionMetadata {
            exclusive_host_key: verified.exclusive_host_key.as_str().to_owned(),
            stream_key: format!(
                "push:v1:{}:{}:{}",
                verified.trusted_provider_id, verified.environment, verified.principal_id
            ),
            trusted_provider_id: verified.trusted_provider_id,
            recovery_mode: source_kind.recovery_mode_label().to_owned(),
            intake_scope_digest: "push".to_owned(),
            collection_path: Some(ExclusiveCollectionPath::StandardPush),
            pre_migration_poll_interval_secs: None,
            pre_migration_stream_key: None,
        })
    } else {
        None
    };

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

    let mut persisted_cfg = PersistedMcpSubscriptionConfig {
        connector_id: connector_id.clone(),
        event_name: request.event_name.clone(),
        arguments: request.arguments.clone(),
        delivery_mode: delivery_mode.clone(),
        retire_on_terminal: request.retire_on_terminal.unwrap_or(true),
        expires_at,
        filters: request.filters,
        exclusive: exclusive_push_metadata,
    };

    let ensure_owner = agent_id.to_string();
    let ensure_binding_id = binding_id.clone();
    let trusted_provider_for_persist = trusted_provider.clone();
    let notify_policy = request.policy.unwrap_or(NotifyPolicy::Coalesced);
    let quiet_window_ms = request.quiet_window_ms.unwrap_or(0);
    let max_hold_ms = request.max_hold_ms.unwrap_or(0);

    let ensured = host
        .with_inbox(move |store| {
            if let Some(existing) = store
                .get_binding(&ensure_owner, &ensure_binding_id)?
                .filter(|binding| binding.spec.kind == BindingKind::McpSubscription)
            {
                if let Ok(existing_cfg) =
                    serde_json::from_value::<PersistedMcpSubscriptionConfig>(existing.spec.config)
                {
                    if matches!(
                        existing.spec.status,
                        BindingStatus::Opening
                            | BindingStatus::Active
                            | BindingStatus::Degraded
                            | BindingStatus::Paused
                    ) && is_legacy_exclusive_binding(
                        &existing_cfg,
                        trusted_provider_for_persist.as_deref(),
                    ) {
                        return Err(InboxError::Invalid(
                            "legacy exclusive binding requires explicit migration",
                        ));
                    }
                    preserve_migrated_exclusive_push_metadata(
                        existing.spec.status,
                        &existing_cfg,
                        &mut persisted_cfg,
                    );
                }
            }
            let config_value = serde_json::to_value(&persisted_cfg)
                .map_err(|_| InboxError::Invalid("failed to serialize subscription config"))?;
            let options = McpSubscriptionOptions {
                notify_policy,
                quiet_window_ms,
                max_hold_ms,
                config: config_value,
            };
            store.ensure_mcp_subscription_binding(&ensure_owner, &ensure_binding_id, options, now)
        })
        .await
        .map_err(|err| {
            if matches!(
                err.downcast_ref::<InboxError>(),
                Some(InboxError::Invalid(
                    "legacy exclusive binding requires explicit migration"
                ))
            ) {
                McpHostError::SourceConflict(format!(
                    "existing binding '{binding_id}' uses removed legacy exclusive configuration; run explicit migration to standard Push instead of overwriting or resetting cursor"
                ))
            } else {
                McpHostError::Storage(err)
            }
        })?;

    ensure_worker_running_with_coalesce(host, ensured.binding.clone(), verified_replayable_stream)
        .await;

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

/// When re-adding an already migrated Standard Push subscription for the exact
/// same verified upstream source and filters, preserve its migration metadata
/// (`intake_scope_digest`, `pre_migration_poll_interval_secs`,
/// `pre_migration_stream_key`) so `ensure_mcp_subscription_binding` keeps the
/// existing `generation`, `remote_checkpoint`, `gap_detected`, and unsettled
/// historical pending deliveries intact. Real source changes (different verified
/// `exclusive_host_key` / `stream_key` / `trusted_provider_id` / `recovery_mode`),
/// filter changes, or recreated `Paused`/`Revoked` bindings intentionally keep
/// fresh metadata so generation isolation still triggers.
pub(super) fn preserve_migrated_exclusive_push_metadata(
    existing_status: BindingStatus,
    existing_cfg: &PersistedMcpSubscriptionConfig,
    next_cfg: &mut PersistedMcpSubscriptionConfig,
) {
    if !matches!(
        existing_status,
        BindingStatus::Opening | BindingStatus::Active | BindingStatus::Degraded
    ) {
        return;
    }
    if existing_cfg.connector_id != next_cfg.connector_id
        || existing_cfg.event_name != next_cfg.event_name
        || existing_cfg.arguments != next_cfg.arguments
        || existing_cfg.delivery_mode != next_cfg.delivery_mode
        || existing_cfg.filters.clone().unwrap_or_default()
            != next_cfg.filters.clone().unwrap_or_default()
    {
        return;
    }
    let (Some(existing_meta), Some(next_meta)) =
        (existing_cfg.exclusive.as_ref(), next_cfg.exclusive.as_mut())
    else {
        return;
    };
    if !existing_cfg.is_exclusive_push()
        || existing_meta.collection_path != next_meta.collection_path
        || existing_meta.exclusive_host_key != next_meta.exclusive_host_key
        || existing_meta.stream_key != next_meta.stream_key
        || existing_meta.trusted_provider_id != next_meta.trusted_provider_id
        || existing_meta.recovery_mode != next_meta.recovery_mode
    {
        return;
    }
    next_meta.intake_scope_digest = existing_meta.intake_scope_digest.clone();
    next_meta.pre_migration_poll_interval_secs =
        existing_meta.pre_migration_poll_interval_secs.clone();
    next_meta.pre_migration_stream_key = existing_meta.pre_migration_stream_key.clone();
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
    let inst = match authorize_subscription(host, agent_id, &parsed) {
        Ok(inst) if inst.enabled && inst.transport.launch_permitted() => inst,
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
    };
    let trusted_provider = source_host::derive_trusted_provider_id(&inst);
    if is_legacy_exclusive_binding(&parsed, trusted_provider.as_deref()) {
        return Err(McpHostError::UnsupportedCapability(
            LEGACY_EXCLUSIVE_MIGRATION_REQUIRED.into(),
        ));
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
        let mut active_bindings = Vec::new();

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
                active_bindings.push(binding);
                continue;
            };
            let installation = cfg
                .as_ref()
                .and_then(|c| c.instances.get(&sub_cfg.connector_id));
            let trusted_provider = installation.and_then(source_host::derive_trusted_provider_id);
            if is_legacy_exclusive_binding(&sub_cfg, trusted_provider.as_deref()) {
                // Reject removed legacy Resolve/Collect configurations BEFORE
                // collection, preserving committed entries, checkpoints, gaps,
                // and unsettled pending deliveries until explicit migration.
                record_health_degraded(
                    &host,
                    &binding.spec.owner_agent_id,
                    &binding.spec.binding_id,
                    binding.generation,
                    LEGACY_EXCLUSIVE_MIGRATION_REQUIRED,
                    Some(McpSubscriptionFailureKind::InvalidConfiguration),
                )
                .await;
                continue;
            }
            active_bindings.push(binding);
        }

        for binding in active_bindings {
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
    host.inner.mcp_host.server_host.shutdown().await;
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
    let stop_confirm_timeout = host
        .inner
        .mcp_host
        .server_host
        .tuning()
        .stop_confirm_timeout;
    let (stop_confirmed, pending_instance_keys) = host
        .inner
        .mcp_host
        .server_host
        .evict_connector_confirmed_with_pending(connector_id, stop_confirm_timeout)
        .await;

    let bindings = host
        .with_inbox(|store| store.list_all_bindings_by_kind(BindingKind::McpSubscription))
        .await
        .map_err(McpHostError::Storage)?;

    if !stop_confirmed {
        let mut unconfirmed_keys = Vec::new();
        for binding in &bindings {
            if let Ok(parsed) = serde_json::from_value::<PersistedMcpSubscriptionConfig>(
                binding.spec.config.clone(),
            ) {
                if parsed.connector_id == connector_id && parsed.is_exclusive_push() {
                    if let Some(ref meta) = parsed.exclusive {
                        if let Ok(host_key) =
                            exclusive_migration::parse_host_key_for_stop(&meta.exclusive_host_key)
                        {
                            let last_gen = host
                                .inner
                                .mcp_host
                                .exclusive_coordinator
                                .last_generation(&host_key);
                            if last_gen > 0
                                && host
                                    .inner
                                    .mcp_host
                                    .exclusive_coordinator
                                    .mark_stop_unconfirmed(
                                        &host_key,
                                        last_gen,
                                        exclusive_lease::ExclusiveCollectorMode::StandardPush,
                                        None,
                                    )
                            {
                                unconfirmed_keys.push((host_key, last_gen));
                            }
                        }
                    }
                    if matches!(
                        binding.spec.status,
                        BindingStatus::Opening | BindingStatus::Active | BindingStatus::Degraded
                    ) {
                        record_health_degraded(
                            host,
                            &binding.spec.owner_agent_id,
                            &binding.spec.binding_id,
                            binding.generation,
                            "previous exclusive push instance stop is unconfirmed; refusing to restart connector subscription",
                            Some(McpSubscriptionFailureKind::UpstreamConflict),
                        )
                        .await;
                    }
                }
            }
        }
        if !unconfirmed_keys.is_empty() {
            let bg_server_host = host.inner.mcp_host.server_host.clone();
            let bg_coord = host.inner.mcp_host.exclusive_coordinator.clone();
            let bg_shutdown = host.inner.mcp_host.shutdown_token.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = bg_shutdown.cancelled() => return,
                        confirmed = bg_server_host.wait_stopping_keys_confirmed(
                            &pending_instance_keys,
                            stop_confirm_timeout,
                        ) => {
                            if confirmed {
                                break;
                            }
                        }
                    }
                }
                for (host_key, gen) in unconfirmed_keys {
                    let _ = bg_coord
                        .wait_until_confirmable_and_confirm(&host_key, gen, &bg_shutdown)
                        .await;
                }
            });
        }
        return Err(McpHostError::SourceConflict(format!(
            "failed to confirm stop for connector '{connector_id}'; refusing to restart subscriptions"
        )));
    }

    // R4-B2 / R5-S1 / R5-S3 / R5-S4: When restarting an enabled connector
    // (outside shutdown), reconcile and enforce any pre-existing
    // `StopUnconfirmed` exclusive slot (Push or legacy Collect) before
    // spawning replacement workers. Never mutate Paused/Revoked bindings.
    if connector_enabled && !host.inner.mcp_host.shutdown_token.is_cancelled() {
        let mut exclusive_host_keys = std::collections::BTreeSet::new();
        for binding in &bindings {
            if !matches!(
                binding.spec.status,
                BindingStatus::Opening | BindingStatus::Active | BindingStatus::Degraded
            ) {
                continue;
            }
            if let Ok(parsed) = serde_json::from_value::<PersistedMcpSubscriptionConfig>(
                binding.spec.config.clone(),
            ) {
                if parsed.connector_id == connector_id {
                    if let Some(ref meta) = parsed.exclusive {
                        if let Ok(host_key) =
                            exclusive_migration::parse_host_key_for_stop(&meta.exclusive_host_key)
                        {
                            exclusive_host_keys.insert(host_key);
                        }
                    }
                }
            }
        }
        let mut unresolved_stop_keys = Vec::new();
        for host_key in &exclusive_host_keys {
            if host
                .inner
                .mcp_host
                .exclusive_coordinator
                .is_stop_unconfirmed(host_key)
            {
                let _ = host
                    .inner
                    .mcp_host
                    .server_host
                    .reconcile_exclusive_stop_unconfirmed(
                        &host.inner.mcp_host.exclusive_coordinator,
                        host_key,
                        stop_confirm_timeout,
                    )
                    .await;
            }
            if host
                .inner
                .mcp_host
                .exclusive_coordinator
                .is_stop_unconfirmed(host_key)
            {
                let last_gen = host
                    .inner
                    .mcp_host
                    .exclusive_coordinator
                    .last_generation(host_key);
                unresolved_stop_keys.push((host_key.clone(), last_gen));
            }
        }
        if !unresolved_stop_keys.is_empty() {
            // R5-S4: ONLY for slots transiently in `StandardPush { holders > 0, unconfirmed_exits > 0 }`,
            // spawn a shutdown-bounded watcher that first confirms its `instance_key`
            // stopping tombstone exited, then waits for surviving holder guards to drop
            // before clearing. Never blindly clears an already-`StopUnconfirmed` slot.
            let draining_push_keys: Vec<_> = unresolved_stop_keys
                .iter()
                .filter_map(|(host_key, _)| {
                    host.inner
                        .mcp_host
                        .exclusive_coordinator
                        .draining_push_holders_info(host_key)
                        .map(|(gen, inst_key)| (host_key.clone(), gen, inst_key))
                })
                .collect();
            if !draining_push_keys.is_empty() {
                let bg_server_host = host.inner.mcp_host.server_host.clone();
                let bg_coord = host.inner.mcp_host.exclusive_coordinator.clone();
                let bg_shutdown = host.inner.mcp_host.shutdown_token.clone();
                tokio::spawn(async move {
                    for (host_key, gen, inst_key) in draining_push_keys {
                        let keys = [inst_key];
                        loop {
                            tokio::select! {
                                _ = bg_shutdown.cancelled() => return,
                                confirmed = bg_server_host.wait_stopping_keys_confirmed(
                                    &keys,
                                    stop_confirm_timeout,
                                ) => {
                                    if confirmed {
                                        break;
                                    }
                                }
                            }
                        }
                        let _ = bg_coord
                            .wait_until_confirmable_and_confirm(&host_key, gen, &bg_shutdown)
                            .await;
                    }
                });
            }
            for binding in &bindings {
                if !matches!(
                    binding.spec.status,
                    BindingStatus::Opening | BindingStatus::Active | BindingStatus::Degraded
                ) {
                    continue;
                }
                if let Ok(parsed) = serde_json::from_value::<PersistedMcpSubscriptionConfig>(
                    binding.spec.config.clone(),
                ) {
                    if parsed.connector_id == connector_id && parsed.exclusive.is_some() {
                        record_health_degraded(
                            host,
                            &binding.spec.owner_agent_id,
                            &binding.spec.binding_id,
                            binding.generation,
                            "previous exclusive collector stop is unconfirmed; refusing to restart connector subscription",
                            Some(McpSubscriptionFailureKind::UpstreamConflict),
                        )
                        .await;
                    }
                }
            }
            return Err(McpHostError::SourceConflict(format!(
                "previous exclusive collector stop is unconfirmed for connector '{connector_id}'; refusing to restart subscriptions"
            )));
        }
    }

    let cfg = load_effective_mcp_config(host).ok();
    let installation = cfg
        .as_ref()
        .and_then(|c| c.instances.get(connector_id))
        .cloned();
    let trusted_provider = installation
        .as_ref()
        .and_then(source_host::derive_trusted_provider_id);

    let mut candidates = Vec::new();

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
        if is_legacy_exclusive_binding(&parsed, trusted_provider.as_deref()) {
            if connector_enabled && !host.inner.mcp_host.shutdown_token.is_cancelled() {
                record_health_degraded(
                    host,
                    &binding.spec.owner_agent_id,
                    &binding.spec.binding_id,
                    binding.generation,
                    LEGACY_EXCLUSIVE_MIGRATION_REQUIRED,
                    Some(McpSubscriptionFailureKind::InvalidConfiguration),
                )
                .await;
            }
        } else {
            candidates.push(binding);
        }
    }

    let mut restarted = 0usize;
    if !connector_enabled || host.inner.mcp_host.shutdown_token.is_cancelled() {
        return Ok((stopped, restarted));
    }

    for binding in candidates {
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

    // Reject persisted legacy exclusive Resolve/Collect subscriptions before
    // collection, while explicitly persisted exclusive StandardPush bindings
    // run through `McpServerHost` (never `replayable_stream`).
    let mut allow_coalesced = allow_coalesced;
    if let Some(sub_cfg) = parsed_cfg.as_ref() {
        if sub_cfg.is_exclusive_push() {
            allow_coalesced = false;
        } else {
            let cfg = load_effective_mcp_config(host).ok();
            let installation = cfg
                .as_ref()
                .and_then(|c| c.instances.get(&sub_cfg.connector_id));
            let trusted_provider = installation.and_then(source_host::derive_trusted_provider_id);
            if is_legacy_exclusive_binding(sub_cfg, trusted_provider.as_deref()) {
                let existing = {
                    let mut workers = host.inner.mcp_host.workers.lock().unwrap();
                    workers.remove(&binding_id)
                };
                if let Some(existing) = existing {
                    existing.cancel.cancel();
                    let _ = existing.handle.await;
                }
                record_health_degraded(
                    host,
                    &owner_agent_id,
                    &binding_id,
                    generation,
                    LEGACY_EXCLUSIVE_MIGRATION_REQUIRED,
                    Some(McpSubscriptionFailureKind::InvalidConfiguration),
                )
                .await;
                return false;
            }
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

    match McpDeliveryCapability::from_mode(&parsed.delivery_mode) {
        Some(McpDeliveryCapability::Stream) => {
            run_stream_worker(host, owner_agent_id, binding_id, generation, parsed, cancel).await;
        }
        Some(McpDeliveryCapability::Poll) => {
            run_poll_worker(host, owner_agent_id, binding_id, generation, parsed, cancel).await;
        }
        None => {
            record_health_degraded(
                &host,
                &owner_agent_id,
                &binding_id,
                generation,
                "unsupported persisted MCP delivery mode",
                Some(McpSubscriptionFailureKind::InvalidConfiguration),
            )
            .await;
        }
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
    server_host::run_hosted_poll_worker(
        host,
        owner_agent_id,
        binding_id,
        generation,
        sub_cfg,
        cancel,
    )
    .await;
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
    server_host::run_hosted_stream_worker(
        host,
        owner_agent_id,
        binding_id,
        generation,
        sub_cfg,
        cancel,
    )
    .await;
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

enum PollFence {
    Replayable(replayable_stream::Fence),
    Hosted(server_host::HostedPollFence),
}

enum McpBatchProgress {
    Poll {
        cursor: Option<String>,
        truncated: bool,
        fence: Option<PollFence>,
    },
    Stream {
        checkpoint: Option<String>,
        gap_detected: Option<bool>,
        activate_opening: bool,
        fence: Option<server_host::StreamFence>,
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
                    } => match fence {
                        Some(PollFence::Replayable(fence)) => {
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
                        }
                        Some(PollFence::Hosted(fence)) => {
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
                        }
                        None => store.ingest_poll_page(
                            scope,
                            &incoming,
                            cursor.as_deref(),
                            truncated,
                            now,
                        )?,
                    },
                    McpBatchProgress::Stream {
                        checkpoint,
                        gap_detected,
                        activate_opening,
                        fence,
                    } => {
                        let progress = BatchProgress {
                            remote_checkpoint: checkpoint.as_deref(),
                            gap_detected,
                        };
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
                            // Lock order: persisted config -> credential store
                            // lock -> exclusive host-key commit fence -> SQLite tx.
                            let (_credential_guard, _exclusive_commit_guard) =
                                fence.lock_identity(&auth_host, &installation)?;
                            store.ingest_stream_batch_if_current(
                                scope,
                                &incoming,
                                progress,
                                activate_opening,
                                &fence.config,
                                now,
                            )?
                        } else if activate_opening {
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
                | InboxError::BindingInactive(BindingStatus::Revoked | BindingStatus::Paused)
                | InboxError::Invalid("stream worker cancelled"),
            ) => Err(CommitError::StopWorker),
            Some(InboxError::Invalid(
                "poll identity changed"
                | "stream identity changed"
                | "stale poll request"
                | "stale stream batch",
            )) => Err(CommitError::IdentityChanged),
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
    record_health_degraded_with_gap(
        host,
        owner_agent_id,
        binding_id,
        generation,
        error_message,
        evidence,
        false,
    )
    .await;
}

async fn record_health_degraded_with_gap(
    host: &RuntimeHost,
    owner_agent_id: &str,
    binding_id: &str,
    generation: u64,
    error_message: &str,
    evidence: Option<McpSubscriptionFailureKind>,
    gap_detected: bool,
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
            store.set_mcp_subscription_failure_with_gap(
                scope,
                &sanitized,
                evidence,
                gap_detected,
                Utc::now(),
            )
        })
        .await;
}

/// Durably persist a sanitized gap (`gap_detected = 1`, `status = degraded`,
/// preserving old `remote_checkpoint`) and propagate any storage failure so
/// callers NEVER skip gap recording or advance to a fresh baseline on DB error.
pub(super) async fn persist_binding_gap(
    host: &RuntimeHost,
    owner_agent_id: &str,
    binding_id: &str,
    generation: u64,
    error_message: &str,
    evidence: Option<McpSubscriptionFailureKind>,
) -> Result<(), anyhow::Error> {
    let owner = owner_agent_id.to_string();
    let bid = binding_id.to_string();
    let sanitized = truncate_chars(error_message, 200);
    host.with_inbox(move |store| {
        let scope = BindingScope {
            owner_agent_id: &owner,
            binding_id: &bid,
            generation,
        };
        store
            .set_mcp_subscription_failure_with_gap(scope, &sanitized, evidence, true, Utc::now())
            .map(|_| ())
    })
    .await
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

fn map_source_host_error(error: source_host::SourceHostError) -> McpHostError {
    use source_host::SourceHostError;
    match error {
        SourceHostError::LegacyExclusiveProtocolRemoved { .. }
        | SourceHostError::UnsupportedContractVersion { .. }
        | SourceHostError::InvalidConsumptionDeclaration(_) => {
            McpHostError::UnsupportedCapability(error.to_string())
        }
        SourceHostError::InvalidVerifiedIdentity { .. } => {
            McpHostError::InvalidArguments(error.to_string())
        }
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
        Ok(source_host::ConsumptionPath::ExclusiveStandardPush) => Err(format!(
            "exclusive event '{event_name}' must run on the admitted standard Push path; upgrade plugin and run explicit migration"
        )),
        Err(err) => Err(err.to_string()),
    }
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

pub(super) fn descriptor_supports_mode(advertised: &[String], mode: &str) -> bool {
    if advertised.is_empty() {
        mode == "poll"
    } else {
        advertised.iter().any(|m| m == mode)
    }
}

pub(super) fn descriptor_supports_persisted_mode(
    advertised: &[String],
    persisted_mode: &str,
) -> bool {
    match McpDeliveryCapability::from_mode(persisted_mode) {
        Some(McpDeliveryCapability::Poll) => descriptor_supports_mode(advertised, "poll"),
        Some(McpDeliveryCapability::Stream) => {
            descriptor_supports_mode(advertised, "push")
                || descriptor_supports_mode(advertised, "stream")
        }
        None => false,
    }
}

fn select_delivery_mode(
    advertised: &[String],
    grant: &ResolvedMcpEventBinding<'_>,
    preference: McpDeliveryPreference,
) -> Result<String, McpHostError> {
    let candidates: &[&str] = match preference {
        McpDeliveryPreference::Poll => &["poll"],
        McpDeliveryPreference::Stream => &["push", "stream"],
        McpDeliveryPreference::Auto => &["push", "stream", "poll"],
    };
    for mode in candidates {
        if descriptor_supports_mode(advertised, mode) && grant.allows_delivery(mode) {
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
