//! Explicit baseline re-establishment, isolated Collect -> Push migration, and
//! confirmed-stop rollback for exclusive MCP event sources (`#5619`).

use super::{
    authorize_subscription, build_attach_request, descriptor_supports_mode,
    exclusive_identity::{self, ExclusivePushSourceKind},
    exclusive_lease::ExclusiveCollectorMode,
    find_event_descriptor, map_resolve_client_error, map_source_host_error, record_health_degraded,
    server_host, source_host, source_host_failure_kind, summary_from_binding,
    validate_arguments_against_schema, AuthorizationError,
};
use crate::{
    host::RuntimeHost,
    mcp::{
        credentials::build_connect_options, load_effective_mcp_config, ActiveWorker,
        ExclusiveCollectionPath, McpHostError, McpSubscriptionSummary,
        PersistedExclusiveSubscriptionMetadata, PersistedMcpSubscriptionConfig,
    },
};
use chrono::Utc;
use holon_inbox::{
    BindingKind, BindingScope, BindingStatus, InboxError, McpSubscriptionFailureKind,
};
use std::collections::{BTreeMap, BTreeSet};
use uxc_mcp::{McpClient, ResolveEventParams};

/// Secret-free summary returned by an explicit Collect -> Push migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExclusiveMigrationReport {
    pub connector_id: String,
    pub exclusive_host_key: String,
    pub migrated_bindings: Vec<String>,
    pub stripped_poll_params: usize,
    pub preserved_pending_deliveries: u64,
}

/// Secret-free summary returned by an explicit Push -> Collect rollback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExclusiveRollbackReport {
    pub connector_id: String,
    pub exclusive_host_key: String,
    pub rolled_back_bindings: Vec<String>,
    pub preserved_pending_deliveries: u64,
}

/// Explicitly establish a fresh live baseline (`cursor: None`) for a degraded
/// subscription ONLY after a sanitized gap (`gap_detected == true`) has been
/// durably persisted in `inbox.db`.
///
/// Refuses to reset `INVALID_CURSOR` or bindings whose gap persistence failed.
pub(crate) async fn reestablish_subscription_baseline(
    host: &RuntimeHost,
    agent_id: &str,
    binding_id: &str,
) -> Result<McpSubscriptionSummary, McpHostError> {
    let owner = agent_id.to_owned();
    let bid = binding_id.to_owned();
    let binding = host
        .with_inbox(move |store| store.get_binding(&owner, &bid))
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
    if binding.spec.status == BindingStatus::Revoked {
        return Err(McpHostError::InvalidArguments(format!(
            "subscription '{binding_id}' is revoked"
        )));
    }
    if !binding.gap_detected {
        return Err(McpHostError::InvalidArguments(format!(
            "subscription '{binding_id}' has no persisted gap; refusing to establish a new baseline"
        )));
    }
    let parsed: PersistedMcpSubscriptionConfig =
        serde_json::from_value(binding.spec.config.clone())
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
                super::AUTHORIZATION_UNAVAILABLE.into(),
            ));
        }
    }

    let _lifecycle = host.inner.mcp_host.worker_lifecycle_lock.lock().await;
    let existing = {
        let mut workers = host.inner.mcp_host.workers.lock().unwrap();
        workers.remove(binding_id)
    };
    if let Some(worker) = existing {
        worker.cancel.cancel();
        let _ = worker.handle.await;
    }

    let cancel = host.inner.mcp_host.shutdown_token.child_token();
    let worker_cancel = cancel.clone();
    let worker_host = host.clone();
    let worker_owner = binding.spec.owner_agent_id.clone();
    let worker_bid = binding.spec.binding_id.clone();
    let worker_gen = binding.generation;
    let worker_cfg = parsed.clone();
    let handle = tokio::spawn(async move {
        server_host::run_hosted_stream_worker_with_baseline(
            worker_host,
            worker_owner,
            worker_bid,
            worker_gen,
            worker_cfg,
            worker_cancel,
            true,
        )
        .await;
    });
    {
        let mut workers = host.inner.mcp_host.workers.lock().unwrap();
        workers.insert(
            binding.spec.binding_id.clone(),
            ActiveWorker {
                owner_agent_id: binding.spec.owner_agent_id.clone(),
                connector_id: parsed.connector_id,
                generation: binding.generation,
                config_snapshot: binding.spec.config.clone(),
                cancel,
                handle,
            },
        );
    }

    Ok(summary_from_binding(binding))
}

/// Explicitly migrate legacy Resolve/Collect bindings for `connector_id` to
/// standard Push (`#5619`):
/// 1. Stop old Collect and confirm exit (fail closed if stop is unconfirmed).
/// 2. Preserve all committed entries and unsettled pending deliveries.
/// 3. Release old exclusive lease.
/// 4. Re-verify upstream identity (getMe / bot/v3/info), authorization, and
///    Push plugin compatibility (0 calls to `events/resolve` / `events/collect`).
/// 5. Strip inapplicable polling parameters (`pollIntervalSecs`) and record a
///    sanitized gap for incompatible legacy cursors.
/// 6. Start Push workers (each acquires the shared exclusive Push lease before
///    opening its independent `events/stream`).
pub(crate) async fn migrate_exclusive_connector_to_push(
    host: &RuntimeHost,
    connector_id: &str,
) -> Result<ExclusiveMigrationReport, McpHostError> {
    let _lifecycle = host.inner.mcp_host.worker_lifecycle_lock.lock().await;

    let all_bindings = host
        .with_inbox(|store| store.list_all_bindings_by_kind(BindingKind::McpSubscription))
        .await
        .map_err(McpHostError::Storage)?;

    let mut targets = Vec::new();
    let mut prior_host_keys: BTreeSet<String> = BTreeSet::new();
    for binding in all_bindings {
        if binding.spec.status == BindingStatus::Revoked {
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
        if parsed.is_exclusive_push() {
            continue;
        }
        if let Some(ref meta) = parsed.exclusive {
            prior_host_keys.insert(meta.exclusive_host_key.clone());
        }
        targets.push((binding, parsed));
    }
    if targets.is_empty() {
        return Err(McpHostError::InvalidArguments(format!(
            "no legacy exclusive Collect bindings found for connector '{connector_id}'"
        )));
    }

    // Preserve unsettled pending deliveries count before stopping old Collect.
    let target_ids: BTreeSet<(String, u64)> = targets
        .iter()
        .map(|(b, _)| (b.spec.binding_id.clone(), b.generation))
        .collect();
    let preserved_pending_deliveries = {
        let ids = target_ids.clone();
        host.with_inbox(move |store| {
            let summaries = store.summarize_pending_source_deliveries(None, None)?;
            Ok(summaries
                .into_iter()
                .filter(|s| ids.contains(&(s.binding_id.clone(), s.binding_generation)))
                .map(|s| s.pending_count)
                .sum::<u64>())
        })
        .await
        .map_err(McpHostError::Storage)?
    };

    // 1. Stop old Collect and confirm exit BEFORE releasing lease or starting Push.
    if let Some(manager) = host.inner.mcp_host.exclusive.existing_manager() {
        for raw_key in &prior_host_keys {
            let parsed_key = parse_host_key_for_stop(raw_key)?;
            manager
                .stop_host_confirmed(&parsed_key)
                .await
                .map_err(map_source_host_error)?;
        }
        let report = manager
            .reload_connector(connector_id, false, Vec::new())
            .await;
        if let Some((_, err)) = report.failed.into_iter().next() {
            return Err(map_source_host_error(err));
        }
    }

    // 2. Re-verify connector config, admission policy, identity, grants, and
    //    Push plugin compatibility (zero calls to events/resolve or events/collect).
    let cfg = load_effective_mcp_config(host)?;
    let installation = cfg.instances.get(connector_id).cloned().ok_or_else(|| {
        McpHostError::SourceUnavailable(format!("unknown connector '{connector_id}'"))
    })?;
    if !installation.enabled || !installation.transport.launch_permitted() {
        return Err(McpHostError::GrantDenied(format!(
            "connector '{connector_id}' is disabled or not approved for launch"
        )));
    }
    let trusted_provider = source_host::derive_trusted_provider_id(&installation);
    let source_kind = exclusive_identity::classify_exclusive_push_source(
        trusted_provider.as_deref(),
        &targets[0].1.event_name,
    )
    .map_err(|e| e.into_host_error())?
    .ok_or_else(|| {
        McpHostError::UnsupportedCapability(format!(
            "connector '{connector_id}' is not a recognized exclusive Push source"
        ))
    })?;

    let policy = host
        .inner
        .mcp_host
        .server_host
        .tuning()
        .exclusive_push_admission;
    let verified = exclusive_identity::verify_exclusive_push_identity(
        &host.config().home_dir,
        connector_id,
        &installation,
        host.inner.mcp_host.credential_lock.clone(),
        source_kind,
        policy,
    )
    .await
    .map_err(|e| e.into_host_error())?;

    if host
        .inner
        .mcp_host
        .exclusive_coordinator
        .is_stop_unconfirmed(&verified.exclusive_host_key)
    {
        return Err(McpHostError::SourceConflict(
            "previous exclusive collector stop is unconfirmed; refusing to start push".into(),
        ));
    }

    for prior_key in &prior_host_keys {
        if prior_key != verified.exclusive_host_key.as_str() {
            return Err(McpHostError::SourceConflict(
                "verified Push upstream identity does not match migrated legacy Collect host key"
                    .into(),
            ));
        }
    }

    // Re-check per-binding authorization and strip inapplicable poll arguments.
    let mut prepared: Vec<(
        holon_inbox::InboxBinding,
        PersistedMcpSubscriptionConfig,
        bool,
    )> = Vec::with_capacity(targets.len());
    let mut stripped_poll_params = 0usize;
    for (binding, mut sub_cfg) in targets {
        let mut stripped = false;
        if source_kind == ExclusivePushSourceKind::Telegram
            && sub_cfg.arguments.remove("pollIntervalSecs").is_some()
        {
            stripped = true;
            stripped_poll_params += 1;
        }
        let resolved = cfg.resolve_event_binding(
            &binding.spec.owner_agent_id,
            Some(connector_id),
            &sub_cfg.event_name,
            &sub_cfg.arguments,
        )?;
        if !resolved.allows_delivery("push") {
            return Err(McpHostError::GrantDenied(format!(
                "binding '{}' is not authorized for push delivery",
                binding.spec.binding_id
            )));
        }
        sub_cfg.delivery_mode = "push".to_owned();
        let prev_digest = sub_cfg
            .exclusive
            .as_ref()
            .map(|m| m.intake_scope_digest.clone())
            .unwrap_or_else(|| "push".to_owned());
        sub_cfg.exclusive = Some(PersistedExclusiveSubscriptionMetadata {
            exclusive_host_key: verified.exclusive_host_key.as_str().to_owned(),
            stream_key: format!(
                "push:v1:{}:{}:{}",
                verified.trusted_provider_id, verified.environment, verified.principal_id
            ),
            trusted_provider_id: verified.trusted_provider_id.clone(),
            recovery_mode: source_kind.recovery_mode_label().to_owned(),
            intake_scope_digest: prev_digest,
            collection_path: Some(ExclusiveCollectionPath::StandardPush),
        });
        prepared.push((binding, sub_cfg, stripped));
    }

    // Probe the NEW Push plugin via `events/list` only (never `events/resolve`).
    let connect_options = build_connect_options(
        &host.config().home_dir,
        connector_id,
        &installation,
        host.inner.mcp_host.credential_lock.clone(),
    )
    .await?;
    let mut client = McpClient::connect(connect_options).await?;
    let probe_res = async {
        let discovery = client.discover().await?;
        if !discovery.capabilities.events {
            return Err(McpHostError::UnsupportedCapability(format!(
                "MCP installation '{connector_id}' does not advertise io.modelcontextprotocol/events"
            )));
        }
        let mut descriptor_cache = BTreeMap::new();
        for (_, sub_cfg, _) in &prepared {
            if !descriptor_cache.contains_key(&sub_cfg.event_name) {
                let desc = find_event_descriptor(&mut client, &sub_cfg.event_name).await?;
                if desc.consumption_declaration().is_err()
                    || matches!(desc.consumption_declaration(), Ok(Some(_)))
                {
                    return Err(McpHostError::UnsupportedCapability(format!(
                        "migration target event '{}' still declares legacy consumption metadata; upgrade plugin before migrating",
                        sub_cfg.event_name
                    )));
                }
                if !descriptor_supports_mode(&desc.delivery, "push") {
                    return Err(McpHostError::UnsupportedCapability(format!(
                        "migration target event '{}' does not advertise push delivery",
                        sub_cfg.event_name
                    )));
                }
                descriptor_cache.insert(sub_cfg.event_name.clone(), desc);
            }
            let desc = &descriptor_cache[&sub_cfg.event_name];
            validate_arguments_against_schema(&sub_cfg.arguments, desc.input_schema.as_ref())?;
        }
        Ok(())
    }
    .await;
    let _ = client.close().await;
    probe_res?;

    // 3. Persist updated Push configs in place, preserving binding_generation,
    //    inbox_entries, and pending deliveries; record gap for incompatible
    //    legacy Collect cursor and clear remote_checkpoint for clean Push baseline.
    let mut migrated_bindings = Vec::with_capacity(prepared.len());
    let mut to_start = Vec::new();
    for (binding, sub_cfg, _) in prepared {
        let was_paused = binding.spec.status == BindingStatus::Paused;
        let next_status = if was_paused {
            BindingStatus::Paused
        } else {
            BindingStatus::Opening
        };
        let config_val =
            serde_json::to_value(&sub_cfg).map_err(|e| McpHostError::Storage(e.into()))?;
        let owner = binding.spec.owner_agent_id.clone();
        let bid = binding.spec.binding_id.clone();
        let gen = binding.generation;
        let updated = host
            .with_inbox(move |store| {
                store.update_mcp_subscription_config_in_place(
                    BindingScope {
                        owner_agent_id: &owner,
                        binding_id: &bid,
                        generation: gen,
                    },
                    &config_val,
                    true,
                    true,
                    next_status,
                    Utc::now(),
                )
            })
            .await
            .map_err(McpHostError::Storage)?;
        migrated_bindings.push(updated.spec.binding_id.clone());
        if !was_paused {
            to_start.push((updated, sub_cfg));
        }
    }

    // Keep legacy pending delivery drainer alive so pre-migration committed
    // pending rows finish draining into agent inboxes!
    host.inner.mcp_host.exclusive.ensure_drainer_started(host);
    host.inner.mcp_host.exclusive.notify_drain();

    // 4. Launch Push workers (each acquires the shared StandardPush lease
    //    before opening its independent `events/stream`).
    for (binding, sub_cfg) in to_start {
        let cancel = host.inner.mcp_host.shutdown_token.child_token();
        let worker_cancel = cancel.clone();
        let worker_host = host.clone();
        let owner = binding.spec.owner_agent_id.clone();
        let bid = binding.spec.binding_id.clone();
        let gen = binding.generation;
        let cfg_snapshot = binding.spec.config.clone();
        let handle = tokio::spawn(server_host::run_hosted_stream_worker(
            worker_host,
            owner.clone(),
            bid.clone(),
            gen,
            sub_cfg,
            worker_cancel,
        ));
        let mut workers = host.inner.mcp_host.workers.lock().unwrap();
        workers.insert(
            bid,
            ActiveWorker {
                owner_agent_id: owner,
                connector_id: connector_id.to_owned(),
                generation: gen,
                config_snapshot: cfg_snapshot,
                cancel,
                handle,
            },
        );
    }

    Ok(ExclusiveMigrationReport {
        connector_id: connector_id.to_owned(),
        exclusive_host_key: verified.exclusive_host_key.as_str().to_owned(),
        migrated_bindings,
        stripped_poll_params,
        preserved_pending_deliveries,
    })
}

/// Explicitly roll back standard Push bindings for `connector_id` to a matching
/// legacy Resolve/Collect plugin version (`#5619`):
/// 1. Stop New Push workers & `McpServerHost` instance FIRST, fencing late
///    callbacks from the stopped Push generation.
/// 2. Confirm Push exit within `stop_confirm_timeout`; if unconfirmed, mark
///    `StopUnconfirmed` and REFUSE to start legacy Collect!
/// 3. Verify the restored connector installation points to a compatible legacy
///    Resolve/Collect plugin (`exclusive_single_consumer` + `events/resolve`).
/// 4. Restore persisted binding configs in place (preserving committed entries
///    and pending deliveries) and re-attach to `ExclusiveSourceHostManager`.
pub(crate) async fn rollback_exclusive_connector_to_collect(
    host: &RuntimeHost,
    connector_id: &str,
) -> Result<ExclusiveRollbackReport, McpHostError> {
    let _lifecycle = host.inner.mcp_host.worker_lifecycle_lock.lock().await;
    let stop_timeout = host
        .inner
        .mcp_host
        .server_host
        .tuning()
        .stop_confirm_timeout;

    let all_bindings = host
        .with_inbox(|store| store.list_all_bindings_by_kind(BindingKind::McpSubscription))
        .await
        .map_err(McpHostError::Storage)?;

    let mut targets = Vec::new();
    let mut push_host_keys: BTreeSet<String> = BTreeSet::new();
    for binding in all_bindings {
        if binding.spec.status == BindingStatus::Revoked {
            continue;
        }
        let Ok(parsed) =
            serde_json::from_value::<PersistedMcpSubscriptionConfig>(binding.spec.config.clone())
        else {
            continue;
        };
        if parsed.connector_id != connector_id || !parsed.is_exclusive_push() {
            continue;
        }
        if let Some(ref meta) = parsed.exclusive {
            push_host_keys.insert(meta.exclusive_host_key.clone());
        }
        targets.push((binding, parsed));
    }
    if targets.is_empty() {
        return Err(McpHostError::InvalidArguments(format!(
            "no exclusive Push bindings found for connector '{connector_id}'"
        )));
    }

    // Fence active Push lease generation(s) immediately so late callbacks
    // cannot commit during teardown.
    let mut parsed_host_keys = Vec::with_capacity(push_host_keys.len());
    for raw_key in &push_host_keys {
        let key = parse_host_key_for_stop(raw_key)?;
        let last_gen = host
            .inner
            .mcp_host
            .exclusive_coordinator
            .last_generation(&key);
        if last_gen > 0 {
            host.inner
                .mcp_host
                .exclusive_coordinator
                .fence_active_lease(&key, last_gen);
        }
        parsed_host_keys.push((key, last_gen));
    }

    // 1. Stop all Push workers for `connector_id` and confirm exit.
    let removed_workers: Vec<ActiveWorker> = {
        let mut workers = host.inner.mcp_host.workers.lock().unwrap();
        let keys: Vec<String> = workers
            .iter()
            .filter(|(_, w)| w.connector_id == connector_id)
            .map(|(k, _)| k.clone())
            .collect();
        keys.into_iter()
            .filter_map(|k| workers.remove(&k))
            .collect()
    };
    for worker in &removed_workers {
        worker.cancel.cancel();
    }
    let mut all_stopped = true;
    for mut worker in removed_workers {
        if tokio::time::timeout(stop_timeout, &mut worker.handle)
            .await
            .is_err()
        {
            all_stopped = false;
        }
    }
    let instance_confirmed = host
        .inner
        .mcp_host
        .server_host
        .evict_connector_confirmed(connector_id, stop_timeout)
        .await;

    if !all_stopped || !instance_confirmed {
        for (key, gen) in &parsed_host_keys {
            host.inner
                .mcp_host
                .exclusive_coordinator
                .mark_stop_unconfirmed(key, (*gen).max(1), ExclusiveCollectorMode::StandardPush);
        }
        return Err(McpHostError::SourceConflict(
            "failed to confirm standard push stop; refusing to start legacy collect rollback"
                .into(),
        ));
    }
    for (key, _) in &parsed_host_keys {
        if host
            .inner
            .mcp_host
            .exclusive_coordinator
            .is_stop_unconfirmed(key)
        {
            return Err(McpHostError::SourceConflict(
                "standard push stop is unconfirmed; refusing to start legacy collect rollback"
                    .into(),
            ));
        }
    }

    // 2. Verify restored connector installation matches legacy Resolve/Collect.
    let cfg = load_effective_mcp_config(host)?;
    let installation = cfg.instances.get(connector_id).cloned().ok_or_else(|| {
        McpHostError::SourceUnavailable(format!("unknown connector '{connector_id}'"))
    })?;
    if !installation.enabled || !installation.transport.launch_permitted() {
        return Err(McpHostError::GrantDenied(format!(
            "connector '{connector_id}' is disabled or not approved for launch"
        )));
    }
    let trusted_provider = source_host::derive_trusted_provider_id(&installation);
    let provider_id =
        source_host::derive_exclusive_provider_id(&installation).map_err(map_source_host_error)?;

    let connect_options = build_connect_options(
        &host.config().home_dir,
        connector_id,
        &installation,
        host.inner.mcp_host.credential_lock.clone(),
    )
    .await?;
    let mut client = McpClient::connect(connect_options).await?;
    let mut resolved_targets = Vec::with_capacity(targets.len());
    let probe_res = async {
        let discovery = client.discover().await?;
        if !discovery.capabilities.events {
            return Err(McpHostError::UnsupportedCapability(format!(
                "rollback target '{connector_id}' does not advertise io.modelcontextprotocol/events"
            )));
        }
        for (binding, sub_cfg) in targets {
            let descriptor = find_event_descriptor(&mut client, &sub_cfg.event_name).await?;
            let known_exclusive = source_host::is_known_exclusive_source(
                trusted_provider.as_deref(),
                &sub_cfg.event_name,
            );
            let path = source_host::classify_consumption_declaration(&descriptor, known_exclusive)
                .map_err(map_source_host_error)?;
            let source_host::ConsumptionPath::ExclusiveSingleConsumer { recovery } = path else {
                return Err(McpHostError::UnsupportedCapability(format!(
                    "rollback target '{}' does not declare exclusive_single_consumer",
                    sub_cfg.event_name
                )));
            };
            let resolved_grant = cfg.resolve_event_binding(
                &binding.spec.owner_agent_id,
                Some(connector_id),
                &sub_cfg.event_name,
                &sub_cfg.arguments,
            )?;
            let legacy_delivery = if descriptor_supports_mode(&descriptor.delivery, "poll")
                && resolved_grant.allows_delivery("poll")
            {
                "poll".to_owned()
            } else if descriptor_supports_mode(&descriptor.delivery, "stream")
                && resolved_grant.allows_delivery("stream")
            {
                "stream".to_owned()
            } else if descriptor_supports_mode(&descriptor.delivery, "push")
                && resolved_grant.allows_delivery("push")
            {
                "push".to_owned()
            } else {
                return Err(McpHostError::GrantDenied(format!(
                    "binding '{}' has no compatible legacy delivery mode on rollback target",
                    binding.spec.binding_id
                )));
            };
            let mut resolve_params = ResolveEventParams::new(sub_cfg.event_name.clone());
            resolve_params.arguments = sub_cfg.arguments.clone();
            source_host::validate_resolve_params(&resolve_params).map_err(map_source_host_error)?;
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
            if let Some(ref prev_meta) = sub_cfg.exclusive {
                if prev_meta.exclusive_host_key != validated.exclusive_host_key.as_str() {
                    return Err(McpHostError::SourceConflict(
                        "rollback target verified identity does not match stopped push host key"
                            .into(),
                    ));
                }
            }
            resolved_targets.push((binding, sub_cfg, legacy_delivery, validated));
        }
        Ok(())
    }
    .await;
    let _ = client.close().await;
    probe_res?;

    let preserved_pending_deliveries = {
        let ids: BTreeSet<(String, u64)> = resolved_targets
            .iter()
            .map(|(b, _, _, _)| (b.spec.binding_id.clone(), b.generation))
            .collect();
        host.with_inbox(move |store| {
            let summaries = store.summarize_pending_source_deliveries(None, None)?;
            Ok(summaries
                .into_iter()
                .filter(|s| ids.contains(&(s.binding_id.clone(), s.binding_generation)))
                .map(|s| s.pending_count)
                .sum::<u64>())
        })
        .await
        .map_err(McpHostError::Storage)?
    };

    let host_key_str = resolved_targets[0].3.exclusive_host_key.as_str().to_owned();

    // 3. Restore binding configs in place and re-attach to ExclusiveSourceHostManager.
    let mut rolled_back_bindings = Vec::with_capacity(resolved_targets.len());
    let mut attach_requests = Vec::new();
    let mut attach_meta = BTreeMap::new();
    for (binding, mut sub_cfg, legacy_delivery, validated) in resolved_targets {
        let was_paused = binding.spec.status == BindingStatus::Paused;
        let next_status = if was_paused {
            BindingStatus::Paused
        } else {
            BindingStatus::Active
        };
        sub_cfg.delivery_mode = legacy_delivery;
        sub_cfg.exclusive = Some(super::exclusive_dispatch::metadata_from_validated(
            &validated,
        ));
        let config_val =
            serde_json::to_value(&sub_cfg).map_err(|e| McpHostError::Storage(e.into()))?;
        let owner = binding.spec.owner_agent_id.clone();
        let bid = binding.spec.binding_id.clone();
        let gen = binding.generation;
        let updated = host
            .with_inbox(move |store| {
                store.update_mcp_subscription_config_in_place(
                    BindingScope {
                        owner_agent_id: &owner,
                        binding_id: &bid,
                        generation: gen,
                    },
                    &config_val,
                    true,
                    true,
                    next_status,
                    Utc::now(),
                )
            })
            .await
            .map_err(McpHostError::Storage)?;
        rolled_back_bindings.push(updated.spec.binding_id.clone());
        if !was_paused {
            let req = build_attach_request(&updated, &sub_cfg, &installation)
                .map_err(map_source_host_error)?;
            attach_meta.insert(
                updated.spec.binding_id.clone(),
                (updated.spec.owner_agent_id.clone(), updated.generation),
            );
            attach_requests.push(req);
        }
    }

    if !attach_requests.is_empty() {
        let manager = host.inner.mcp_host.exclusive.manager(host);
        let cancel = host.inner.mcp_host.shutdown_token.child_token();
        for req in attach_requests {
            let bid = req.binding_id.clone();
            if let Err(err) = manager.attach_subscription(req, cancel.clone()).await {
                if let Some((owner, gen)) = attach_meta.get(&bid) {
                    record_health_degraded(
                        host,
                        owner,
                        &bid,
                        *gen,
                        &err.to_string(),
                        source_host_failure_kind(&err),
                    )
                    .await;
                }
                return Err(map_source_host_error(err));
            }
        }
        host.inner.mcp_host.exclusive.ensure_drainer_started(host);
        host.inner.mcp_host.exclusive.notify_drain();
    }

    Ok(ExclusiveRollbackReport {
        connector_id: connector_id.to_owned(),
        exclusive_host_key: host_key_str,
        rolled_back_bindings,
        preserved_pending_deliveries,
    })
}

fn parse_host_key_for_stop(raw: &str) -> Result<source_host::ExclusiveHostKey, McpHostError> {
    let parts: Vec<&str> = raw.split(':').collect();
    if parts.len() != 6 || parts[0] != "host" || parts[1] != "v1" {
        return Err(McpHostError::InvalidArguments(
            "persisted exclusive_host_key is malformed".into(),
        ));
    }
    let provider = percent_decode_segment(parts[2])?;
    let env = percent_decode_segment(parts[3])?;
    let kind = percent_decode_segment(parts[4])?;
    let principal = percent_decode_segment(parts[5])?;
    source_host::ExclusiveHostKey::from_verified_parts(&provider, &env, &kind, &principal)
        .map_err(map_source_host_error)
}

fn percent_decode_segment(encoded: &str) -> Result<String, McpHostError> {
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err(McpHostError::InvalidArguments(
                    "malformed percent-encoding in exclusive_host_key".into(),
                ));
            }
            let hi = hex_nibble(bytes[i + 1])?;
            let lo = hex_nibble(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out)
        .map_err(|_| McpHostError::InvalidArguments("non-UTF8 exclusive_host_key segment".into()))
}

fn hex_nibble(byte: u8) -> Result<u8, McpHostError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        _ => Err(McpHostError::InvalidArguments(
            "invalid hex escape in exclusive_host_key".into(),
        )),
    }
}
