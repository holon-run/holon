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
        credentials::build_connect_options, effective_exclusive_push_admission,
        load_effective_mcp_config, ActiveWorker, ExclusiveCollectionPath, McpHostError,
        McpSubscriptionSummary, PersistedExclusiveSubscriptionMetadata,
        PersistedMcpSubscriptionConfig,
    },
};
use chrono::Utc;
use holon_inbox::{BindingKind, BindingScope, BindingStatus, InboxError};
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

fn is_migratable_status(status: BindingStatus) -> bool {
    matches!(
        status,
        BindingStatus::Opening
            | BindingStatus::Active
            | BindingStatus::Degraded
            | BindingStatus::Paused
    )
}

fn is_invalid_cursor_error(last_error: Option<&str>) -> bool {
    last_error.is_some_and(|err| err.contains("INVALID_CURSOR"))
}

/// Explicitly establish a fresh live baseline (`cursor: None`) for a degraded
/// hosted stream/push subscription ONLY after a sanitized gap
/// (`gap_detected == true`) has been durably persisted in `inbox.db`.
///
/// Refuses healthy `Active` bindings, `INVALID_CURSOR` failures, legacy
/// Resolve/Collect bindings, poll-only bindings, and bindings whose gap
/// persistence failed. Serialized under `worker_lifecycle_lock` BEFORE reading
/// binding state so concurrent `resume`/`remove` cannot cause TOCTOU bypasses.
pub(crate) async fn reestablish_subscription_baseline(
    host: &RuntimeHost,
    agent_id: &str,
    binding_id: &str,
) -> Result<McpSubscriptionSummary, McpHostError> {
    let _lifecycle = host.inner.mcp_host.worker_lifecycle_lock.lock().await;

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
    if binding.spec.status != BindingStatus::Degraded {
        return Err(McpHostError::InvalidArguments(format!(
            "subscription '{binding_id}' must be degraded with a persisted gap before establishing a new baseline (status={:?})",
            binding.spec.status
        )));
    }
    if !binding.gap_detected {
        return Err(McpHostError::InvalidArguments(format!(
            "subscription '{binding_id}' has no persisted gap; refusing to establish a new baseline"
        )));
    }
    if is_invalid_cursor_error(binding.last_error.as_deref()) {
        return Err(McpHostError::InvalidArguments(format!(
            "subscription '{binding_id}' failed with INVALID_CURSOR; refusing to reset baseline"
        )));
    }
    let parsed: PersistedMcpSubscriptionConfig =
        serde_json::from_value(binding.spec.config.clone())
            .map_err(|_| McpHostError::InvalidArguments("invalid subscription config".into()))?;
    if parsed.exclusive.is_some() && !parsed.is_exclusive_push() {
        return Err(McpHostError::InvalidArguments(format!(
            "subscription '{binding_id}' is on legacy exclusive Collect; baseline reset is only valid for hosted streams"
        )));
    }
    if parsed.delivery_mode == "poll" {
        return Err(McpHostError::InvalidArguments(format!(
            "subscription '{binding_id}' uses poll delivery; stream baseline reset does not apply"
        )));
    }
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
                super::AUTHORIZATION_UNAVAILABLE.into(),
            ));
        }
    };
    if parsed.is_exclusive_push() {
        let trusted_provider = source_host::derive_trusted_provider_id(&inst);
        let policy = effective_exclusive_push_admission(host);
        let source = exclusive_identity::classify_exclusive_push_source(
            trusted_provider.as_deref(),
            &parsed.event_name,
        )
        .map_err(|e| e.into_host_error())?
        .ok_or_else(|| {
            McpHostError::UnsupportedCapability(
                "unknown source is not permitted on exclusive push path".into(),
            )
        })?;
        if !source.is_admitted(policy) {
            return Err(McpHostError::UnsupportedCapability(
                "standard push admission is disabled for this exclusive source".into(),
            ));
        }
    }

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

fn find_peer_connector_aliases_in_bindings(
    all_bindings: &[holon_inbox::InboxBinding],
    connector_id: &str,
    host_keys: &BTreeSet<String>,
) -> Vec<String> {
    let mut peers = BTreeSet::new();
    for binding in all_bindings {
        if !is_migratable_status(binding.spec.status) {
            continue;
        }
        let Ok(parsed) =
            serde_json::from_value::<PersistedMcpSubscriptionConfig>(binding.spec.config.clone())
        else {
            continue;
        };
        if parsed.connector_id == connector_id {
            continue;
        }
        if let Some(ref meta) = parsed.exclusive {
            if host_keys.contains(&meta.exclusive_host_key) {
                peers.insert(parsed.connector_id);
            }
        }
    }
    peers.into_iter().collect()
}

/// Explicitly migrate legacy Resolve/Collect bindings for `connector_id` to
/// standard Push (`#5619`):
/// 1. Perform ALL non-destructive preflight checks BEFORE stopping old Collect:
///    target classification, peer alias conflict check (persisted + live),
///    effective admission policy, host-side upstream identity verification
///    (`getMe` / `bot/v3/info`), host-key match, per-binding Push grants, and
///    Push plugin `discover` + `events/list` + schema probe (0 calls to
///    `events/resolve` / `events/collect`).
/// 2. Stop old Collect and confirm exit (fail closed if stop is unconfirmed).
/// 3. Preserve all committed entries and unsettled pending deliveries;
///    atomically update all target bindings in a single SQLite transaction
///    (preserving stripped `pollIntervalSecs` for rollback), then persist the
///    verified admission policy.
/// 4. Launch Push workers (idempotent on re-entry if an earlier attempt
///    converted DB configs before failing to start workers).
pub(crate) async fn migrate_exclusive_connector_to_push(
    host: &RuntimeHost,
    connector_id: &str,
) -> Result<ExclusiveMigrationReport, McpHostError> {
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

    let live_worker_ids: BTreeSet<String> = {
        let workers = host.inner.mcp_host.workers.lock().unwrap();
        workers
            .iter()
            .filter(|(_, w)| w.connector_id == connector_id && !w.handle.is_finished())
            .map(|(id, _)| id.clone())
            .collect()
    };

    let mut legacy_targets = Vec::new();
    let mut unstarted_push_targets = Vec::new();
    let mut prior_host_keys: BTreeSet<String> = BTreeSet::new();
    for binding in &all_bindings {
        if !is_migratable_status(binding.spec.status) {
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
        let Some(ref meta) = parsed.exclusive else {
            continue;
        };
        prior_host_keys.insert(meta.exclusive_host_key.clone());
        if parsed.is_exclusive_push() {
            if binding.spec.status != BindingStatus::Paused
                && !live_worker_ids.contains(&binding.spec.binding_id)
            {
                unstarted_push_targets.push((binding.clone(), parsed));
            }
            continue;
        }
        legacy_targets.push((binding.clone(), parsed));
    }

    if legacy_targets.is_empty() && unstarted_push_targets.is_empty() {
        return Err(McpHostError::InvalidArguments(format!(
            "no legacy exclusive Collect bindings found for connector '{connector_id}'"
        )));
    }

    // 1. Non-destructive preflight checks BEFORE stopping any running Collect host:
    //    (a) peer alias conflict check (persisted + live legacy manager)
    let peer_aliases =
        find_peer_connector_aliases_in_bindings(&all_bindings, connector_id, &prior_host_keys);
    if !peer_aliases.is_empty() {
        return Err(McpHostError::SourceConflict(format!(
            "cannot migrate connector '{connector_id}' while peer alias(es) [{}] share the same exclusive host key",
            peer_aliases.join(", ")
        )));
    }
    if let Some(manager) = host.inner.mcp_host.exclusive.existing_manager() {
        for raw_key in &prior_host_keys {
            let parsed_key = parse_host_key_for_stop(raw_key)?;
            let live_peers = manager
                .peer_connectors_for_host_key(&parsed_key, connector_id)
                .await;
            if !live_peers.is_empty() {
                return Err(McpHostError::SourceConflict(format!(
                    "cannot migrate connector '{connector_id}' while peer alias(es) [{}] remain attached to the shared legacy host",
                    live_peers.join(", ")
                )));
            }
        }
    }

    //    (b) installation eligibility & consistent source classification across all targets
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
    let mut source_kind: Option<ExclusivePushSourceKind> = None;
    for (_, sub_cfg) in legacy_targets.iter().chain(unstarted_push_targets.iter()) {
        let kind = exclusive_identity::classify_exclusive_push_source(
            trusted_provider.as_deref(),
            &sub_cfg.event_name,
        )
        .map_err(|e| e.into_host_error())?
        .ok_or_else(|| {
            McpHostError::UnsupportedCapability(format!(
                "binding event '{}' on connector '{connector_id}' is not a recognized exclusive Push source",
                sub_cfg.event_name
            ))
        })?;
        if let Some(prev) = source_kind {
            if prev != kind {
                return Err(McpHostError::InvalidArguments(format!(
                    "connector '{connector_id}' mixes incompatible exclusive source kinds"
                )));
            }
        } else {
            source_kind = Some(kind);
        }
    }
    let source_kind = source_kind.ok_or_else(|| {
        McpHostError::UnsupportedCapability(format!(
            "connector '{connector_id}' is not a recognized exclusive Push source"
        ))
    })?;

    //    (c) admission policy + side-effect-free host identity verification (getMe / bot/v3/info)
    let policy = effective_exclusive_push_admission(host);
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

    for prior_key in &prior_host_keys {
        if prior_key != verified.exclusive_host_key.as_str() {
            return Err(McpHostError::SourceConflict(
                "verified Push upstream identity does not match migrated legacy Collect host key"
                    .into(),
            ));
        }
    }

    // Re-check peer aliases against the freshly reloaded binding table for `verified.exclusive_host_key`.
    let fresh_bindings = host
        .with_inbox(|store| store.list_all_bindings_by_kind(BindingKind::McpSubscription))
        .await
        .map_err(McpHostError::Storage)?;
    let verified_key_set: BTreeSet<String> =
        [verified.exclusive_host_key.as_str().to_owned()].into();
    let verified_peers =
        find_peer_connector_aliases_in_bindings(&fresh_bindings, connector_id, &verified_key_set);
    if !verified_peers.is_empty() {
        return Err(McpHostError::SourceConflict(format!(
            "cannot migrate connector '{connector_id}' while peer alias(es) [{}] share verified exclusive host key",
            verified_peers.join(", ")
        )));
    }
    if let Some(manager) = host.inner.mcp_host.exclusive.existing_manager() {
        let live_peers = manager
            .peer_connectors_for_host_key(&verified.exclusive_host_key, connector_id)
            .await;
        if !live_peers.is_empty() {
            return Err(McpHostError::SourceConflict(format!(
                "cannot migrate connector '{connector_id}' while peer alias(es) [{}] remain attached to verified legacy host",
                live_peers.join(", ")
            )));
        }
    }

    //    (d) per-binding Push grants + prepare updated configs (stashing pollIntervalSecs)
    let mut prepared: Vec<(
        holon_inbox::InboxBinding,
        PersistedMcpSubscriptionConfig,
        serde_json::Value,
    )> = Vec::with_capacity(legacy_targets.len());
    let mut stripped_poll_params = 0usize;
    for (binding, mut sub_cfg) in legacy_targets {
        let stripped_poll_val = if source_kind == ExclusivePushSourceKind::Telegram {
            sub_cfg.arguments.remove("pollIntervalSecs")
        } else {
            None
        };
        if stripped_poll_val.is_some() {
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
            pre_migration_poll_interval_secs: stripped_poll_val,
        });
        let config_val =
            serde_json::to_value(&sub_cfg).map_err(|e| McpHostError::Storage(e.into()))?;
        prepared.push((binding, sub_cfg, config_val));
    }

    for (binding, sub_cfg) in &unstarted_push_targets {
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
    }

    //    (e) probe the NEW Push plugin via `discover` + `events/list` only
    //        (zero calls to `events/resolve` / `events/collect` / `events/stream`)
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
        for sub_cfg in prepared
            .iter()
            .map(|(_, c, _)| c)
            .chain(unstarted_push_targets.iter().map(|(_, c)| c))
        {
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

    // Preserve unsettled pending deliveries count before stopping old Collect.
    let target_ids: BTreeSet<(String, u64)> = prepared
        .iter()
        .map(|(b, _, _)| (b.spec.binding_id.clone(), b.generation))
        .chain(
            unstarted_push_targets
                .iter()
                .map(|(b, _)| (b.spec.binding_id.clone(), b.generation)),
        )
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

    //    (e) Reconcile & check any pre-existing StopUnconfirmed BEFORE stopping
    //        old Collect (matches rollback preflight ordering). Reconciles both
    //        StandardPush (server_host) and legacy Collect (source_host) slots
    //        non-destructively.
    if host
        .inner
        .mcp_host
        .exclusive_coordinator
        .is_stop_unconfirmed(&verified.exclusive_host_key)
    {
        let _ = host
            .inner
            .mcp_host
            .server_host
            .reconcile_exclusive_stop_unconfirmed(
                &host.inner.mcp_host.exclusive_coordinator,
                &verified.exclusive_host_key,
                stop_timeout,
            )
            .await;
    }
    if host
        .inner
        .mcp_host
        .exclusive_coordinator
        .is_stop_unconfirmed(&verified.exclusive_host_key)
    {
        if let Some(manager) = host.inner.mcp_host.exclusive.existing_manager() {
            manager
                .reconcile_host_stop(&verified.exclusive_host_key)
                .await;
        }
    }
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

    // 2. All preflight checks succeeded! Now stop old Collect and confirm exit.
    if !prepared.is_empty() {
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
    }

    // Re-check StopUnconfirmed after stop_host_confirmed in case stopping old
    // Collect itself timed out or failed to confirm.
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

    // Re-check authoritative in-memory admission right before mutating DB so a
    // concurrent operator revocation fails closed before any DB write.
    let live_policy = effective_exclusive_push_admission(host);
    let still_allowed = match source_kind {
        ExclusivePushSourceKind::Telegram => live_policy.allows_telegram(),
        ExclusivePushSourceKind::Feishu => live_policy.allows_feishu(),
    };
    if !still_allowed {
        return Err(McpHostError::GrantDenied(format!(
            "exclusive Push admission for {} was revoked during migration",
            source_kind.trusted_provider_id()
        )));
    }

    // 3. Atomically persist ALL updated Push configs in ONE SQLite transaction,
    //    preserving binding_generation, inbox_entries, and pending deliveries;
    //    only persist admission after DB commit succeeds (serialized under
    //    admission_lock against concurrent operator revocations).
    let mut migrated_bindings = Vec::with_capacity(prepared.len() + unstarted_push_targets.len());
    let mut to_start = Vec::new();
    if !prepared.is_empty() {
        let batch_specs: Vec<(String, String, u64, serde_json::Value, BindingStatus)> = prepared
            .iter()
            .map(|(binding, _, config_val)| {
                let next_status = if binding.spec.status == BindingStatus::Paused {
                    BindingStatus::Paused
                } else {
                    BindingStatus::Opening
                };
                (
                    binding.spec.owner_agent_id.clone(),
                    binding.spec.binding_id.clone(),
                    binding.generation,
                    config_val.clone(),
                    next_status,
                )
            })
            .collect();
        let updated_bindings = host
            .with_inbox(move |store| {
                let refs: Vec<(
                    BindingScope<'_>,
                    &serde_json::Value,
                    bool,
                    bool,
                    BindingStatus,
                )> = batch_specs
                    .iter()
                    .map(|(owner, bid, gen, val, status)| {
                        (
                            BindingScope {
                                owner_agent_id: owner.as_str(),
                                binding_id: bid.as_str(),
                                generation: *gen,
                            },
                            val,
                            true,
                            true,
                            *status,
                        )
                    })
                    .collect();
                store.update_mcp_subscription_configs_in_place_batch(&refs, Utc::now())
            })
            .await
            .map_err(McpHostError::Storage)?;

        for (updated, (_, sub_cfg, _)) in updated_bindings.into_iter().zip(prepared.into_iter()) {
            migrated_bindings.push(updated.spec.binding_id.clone());
            if updated.spec.status != BindingStatus::Paused {
                to_start.push((updated, sub_cfg));
            }
        }
    }

    // Persist authoritative in-memory admission policy to `$HOLON_HOME` under
    // `admission_lock` (fails closed if revoked concurrently; never overwrites
    // a concurrent revocation with a stale preflight snapshot).
    host.mcp_persist_exclusive_push_admission_if_allowed(source_kind)?;

    // Include any already-converted unstarted Push targets (idempotent re-entry).
    for (binding, sub_cfg) in unstarted_push_targets {
        migrated_bindings.push(binding.spec.binding_id.clone());
        to_start.push((binding, sub_cfg));
    }

    // Keep legacy pending delivery drainer alive so pre-migration committed
    // pending rows finish draining into agent inboxes.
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
/// 1. Perform ALL non-destructive preflight checks BEFORE stopping Push:
///    peer alias conflict checks (persisted + live legacy manager), legacy
///    installation check, `discover` + `events/list` + `exclusive_single_consumer`
///    classification + `events/resolve` + host-key match (without opening any
///    legacy collector loop), restoring any stashed `pollIntervalSecs`.
/// 2. Stop New Push workers & `McpServerHost` instance, fencing late callbacks.
/// 3. Confirm Push exit within `stop_confirm_timeout`; if unconfirmed, mark
///    `StopUnconfirmed` (with background confirmation watcher) and REFUSE to
///    start legacy Collect!
/// 4. Atomically restore persisted binding configs in one SQLite transaction
///    (preserving committed entries and pending deliveries) and re-attach to
///    `ExclusiveSourceHostManager` (idempotent on re-entry).
///
/// Note: rollback intentionally does not revoke the persisted opt-in admission
/// policy file because other connectors for the same source kind may still be
/// running on standard Push.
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

    let existing_manager = host.inner.mcp_host.exclusive.existing_manager();
    let mut push_targets = Vec::new();
    let mut unattached_collect_targets = Vec::new();
    let mut push_host_keys: BTreeSet<String> = BTreeSet::new();
    for binding in &all_bindings {
        if !is_migratable_status(binding.spec.status) {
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
        let Some(ref meta) = parsed.exclusive else {
            continue;
        };
        if parsed.is_exclusive_push() {
            push_host_keys.insert(meta.exclusive_host_key.clone());
            push_targets.push((binding.clone(), parsed));
        } else if binding.spec.status != BindingStatus::Paused {
            let already_attached = existing_manager
                .as_ref()
                .is_some_and(|mgr| mgr.has_attached_binding(&binding.spec.binding_id));
            if !already_attached {
                push_host_keys.insert(meta.exclusive_host_key.clone());
                unattached_collect_targets.push((binding.clone(), parsed));
            }
        }
    }
    if push_targets.is_empty() && unattached_collect_targets.is_empty() {
        return Err(McpHostError::InvalidArguments(format!(
            "no exclusive Push bindings found for connector '{connector_id}'"
        )));
    }

    // 1. Non-destructive preflight checks BEFORE stopping any active Push workers:
    //    (a) peer alias conflict check (persisted + live legacy manager)
    let peer_aliases =
        find_peer_connector_aliases_in_bindings(&all_bindings, connector_id, &push_host_keys);
    if !peer_aliases.is_empty() {
        return Err(McpHostError::SourceConflict(format!(
            "cannot roll back connector '{connector_id}' while peer alias(es) [{}] share the same exclusive host key",
            peer_aliases.join(", ")
        )));
    }
    let mut parsed_host_keys = Vec::with_capacity(push_host_keys.len());
    for raw_key in &push_host_keys {
        let key = parse_host_key_for_stop(raw_key)?;
        if let Some(ref manager) = existing_manager {
            let live_peers = manager
                .peer_connectors_for_host_key(&key, connector_id)
                .await;
            if !live_peers.is_empty() {
                return Err(McpHostError::SourceConflict(format!(
                    "cannot roll back connector '{connector_id}' while peer alias(es) [{}] remain attached to the shared legacy host",
                    live_peers.join(", ")
                )));
            }
        }
        let last_gen = host
            .inner
            .mcp_host
            .exclusive_coordinator
            .last_generation(&key);
        parsed_host_keys.push((key, last_gen));
    }

    //    (b) fail fast if a prior StopUnconfirmed is still unresolved (after
    //        trying to reconcile any finished stopping tombstone).
    for (key, _) in &parsed_host_keys {
        if host
            .inner
            .mcp_host
            .exclusive_coordinator
            .is_stop_unconfirmed(key)
        {
            let _ = host
                .inner
                .mcp_host
                .server_host
                .reconcile_exclusive_stop_unconfirmed(
                    &host.inner.mcp_host.exclusive_coordinator,
                    key,
                    stop_timeout,
                )
                .await;
        }
        if host
            .inner
            .mcp_host
            .exclusive_coordinator
            .is_stop_unconfirmed(key)
        {
            if let Some(ref manager) = existing_manager {
                manager.reconcile_host_stop(key).await;
            }
        }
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

    //    (c) verify restored connector installation matches legacy Resolve/Collect
    //        (side-effect-free discover + events/list + events/resolve BEFORE
    //        stopping active Push so an un-downgraded plugin never strands Push!)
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
    let mut resolved_push_targets = Vec::with_capacity(push_targets.len());
    let mut resolved_reattach_targets = Vec::with_capacity(unattached_collect_targets.len());
    let probe_res = async {
        let discovery = client.discover().await?;
        if !discovery.capabilities.events {
            return Err(McpHostError::UnsupportedCapability(format!(
                "rollback target '{connector_id}' does not advertise io.modelcontextprotocol/events"
            )));
        }
        for (binding, mut sub_cfg) in push_targets {
            // Restore any Telegram `pollIntervalSecs` stashed during migration.
            if let Some(poll_val) = sub_cfg
                .exclusive
                .as_ref()
                .and_then(|m| m.pre_migration_poll_interval_secs.clone())
            {
                sub_cfg
                    .arguments
                    .entry("pollIntervalSecs".to_owned())
                    .or_insert(poll_val);
            }
            let descriptor = find_event_descriptor(&mut client, &sub_cfg.event_name).await?;
            let known_exclusive =
                source_host::is_known_exclusive_provider(trusted_provider.as_deref());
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
            let will_attach = binding.spec.status != BindingStatus::Paused;
            if will_attach {
                match super::exclusive_dispatch::check_agent_alive(
                    host,
                    &binding.spec.owner_agent_id,
                ) {
                    Ok(true) => {}
                    Ok(false) => {
                        return Err(McpHostError::GrantDenied(format!(
                            "owner agent '{}' for binding '{}' is not active",
                            binding.spec.owner_agent_id, binding.spec.binding_id
                        )));
                    }
                    Err(()) => {
                        return Err(McpHostError::SourceUnavailable(
                            "subscription authorization check unavailable".into(),
                        ));
                    }
                }
            }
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
            if will_attach {
                let compat = source_host::installation_compatibility_digest(
                    &installation,
                    &serde_json::Map::new(),
                );
                host.inner
                    .mcp_host
                    .exclusive
                    .check_host_compatibility(host, &validated, &compat)
                    .await
                    .map_err(|err| match err {
                        source_host::SourceHostError::StopConfirmationFailed => {
                            McpHostError::SourceConflict(err.to_string())
                        }
                        other => map_source_host_error(other),
                    })?;
            }
            resolved_push_targets.push((binding, sub_cfg, legacy_delivery, validated));
        }

        // Validate previously-converted unattached legacy targets too, including
        // grant/delivery-mode compatibility, owner liveness, host compatibility,
        // and strict exclusive_host_key identity match (idempotent re-entry).
        for (binding, sub_cfg) in unattached_collect_targets {
            let descriptor = find_event_descriptor(&mut client, &sub_cfg.event_name).await?;
            let known_exclusive =
                source_host::is_known_exclusive_provider(trusted_provider.as_deref());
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
            let will_attach = binding.spec.status != BindingStatus::Paused;
            if will_attach {
                match super::exclusive_dispatch::check_agent_alive(
                    host,
                    &binding.spec.owner_agent_id,
                ) {
                    Ok(true) => {}
                    Ok(false) => {
                        return Err(McpHostError::GrantDenied(format!(
                            "owner agent '{}' for binding '{}' is not active",
                            binding.spec.owner_agent_id, binding.spec.binding_id
                        )));
                    }
                    Err(()) => {
                        return Err(McpHostError::SourceUnavailable(
                            "subscription authorization check unavailable".into(),
                        ));
                    }
                }
            }
            let delivery_ok = descriptor_supports_mode(&descriptor.delivery, &sub_cfg.delivery_mode)
                && resolved_grant.allows_delivery(&sub_cfg.delivery_mode);
            if !delivery_ok {
                return Err(McpHostError::GrantDenied(format!(
                    "binding '{}' delivery mode '{}' is not permitted on rollback target",
                    binding.spec.binding_id, sub_cfg.delivery_mode
                )));
            }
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
                        "rollback target verified identity does not match persisted collect host key"
                            .into(),
                    ));
                }
            }
            let compat = source_host::installation_compatibility_digest(
                &installation,
                &serde_json::Map::new(),
            );
            host.inner
                .mcp_host
                .exclusive
                .check_host_compatibility(host, &validated, &compat)
                .await
                .map_err(|err| match err {
                    source_host::SourceHostError::StopConfirmationFailed => {
                        McpHostError::SourceConflict(err.to_string())
                    }
                    other => map_source_host_error(other),
                })?;
            resolved_reattach_targets.push((binding, sub_cfg, validated));
        }

        // R5-S5: Cross-target consistency check across all targets that will
        // be attached on rollback (detects conflicting intake metadata on the
        // same stream_key BEFORE stopping Push or mutating inbox.db).
        let mut seen_streams: BTreeMap<
            source_host::StreamKey,
            (uxc_mcp::EventRecoveryMode, String, String),
        > = BTreeMap::new();
        for validated in resolved_push_targets
            .iter()
            .filter(|(b, _, _, _)| b.spec.status != BindingStatus::Paused)
            .map(|(_, _, _, v)| v)
            .chain(resolved_reattach_targets.iter().map(|(_, _, v)| v))
        {
            let sig = (
                validated.recovery_mode,
                validated.intake_scope_digest.clone(),
                validated.canonical_intake_arguments.clone(),
            );
            if let Some(prev) = seen_streams.get(&validated.stream_key) {
                if prev != &sig {
                    return Err(McpHostError::SourceConflict(format!(
                        "rollback targets conflict on shared stream '{}' intake metadata",
                        validated.stream_key
                    )));
                }
            } else {
                seen_streams.insert(validated.stream_key.clone(), sig);
            }
        }
        Ok(())
    }
    .await;
    let _ = client.close().await;
    probe_res?;

    // 2. Legacy target is verified! Fence active Push lease generation(s), stop
    //    all Push workers and instances for `connector_id`, and confirm exit.
    for (key, last_gen) in &mut parsed_host_keys {
        let cur_gen = host
            .inner
            .mcp_host
            .exclusive_coordinator
            .last_generation(key);
        *last_gen = cur_gen;
        if cur_gen > 0 {
            host.inner
                .mcp_host
                .exclusive_coordinator
                .fence_active_lease(key, cur_gen);
        }
    }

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
    let deadline = tokio::time::Instant::now() + stop_timeout;
    let mut timed_out_workers = Vec::new();
    for mut worker in removed_workers {
        if tokio::time::timeout_at(deadline, &mut worker.handle)
            .await
            .is_err()
        {
            timed_out_workers.push(worker.handle);
        }
    }
    let all_stopped = timed_out_workers.is_empty();
    let (instance_confirmed, pending_instance_keys) = host
        .inner
        .mcp_host
        .server_host
        .evict_connector_confirmed_with_pending(connector_id, stop_timeout)
        .await;

    if !all_stopped || !instance_confirmed {
        let mut marked_keys = Vec::new();
        for (key, gen) in &parsed_host_keys {
            if *gen > 0
                && host
                    .inner
                    .mcp_host
                    .exclusive_coordinator
                    .mark_stop_unconfirmed(key, *gen, ExclusiveCollectorMode::StandardPush, None)
            {
                marked_keys.push((key.clone(), *gen));
            }
        }
        if !marked_keys.is_empty() {
            let bg_coordinator = host.inner.mcp_host.exclusive_coordinator.clone();
            let bg_server_host = host.inner.mcp_host.server_host.clone();
            let bg_shutdown = host.inner.mcp_host.shutdown_token.clone();
            tokio::spawn(async move {
                for handle in timed_out_workers {
                    tokio::select! {
                        _ = bg_shutdown.cancelled() => return,
                        _ = handle => {}
                    }
                }
                loop {
                    tokio::select! {
                        _ = bg_shutdown.cancelled() => return,
                        confirmed = bg_server_host.wait_stopping_keys_confirmed(
                            &pending_instance_keys,
                            stop_timeout,
                        ) => {
                            if confirmed {
                                break;
                            }
                        }
                    }
                }
                for (key, gen) in marked_keys {
                    let _ = bg_coordinator
                        .wait_until_confirmable_and_confirm(&key, gen, &bg_shutdown)
                        .await;
                }
            });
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
            let _ = host
                .inner
                .mcp_host
                .server_host
                .reconcile_exclusive_stop_unconfirmed(
                    &host.inner.mcp_host.exclusive_coordinator,
                    key,
                    stop_timeout,
                )
                .await;
        }
        if host
            .inner
            .mcp_host
            .exclusive_coordinator
            .is_stop_unconfirmed(key)
        {
            if let Some(ref manager) = existing_manager {
                manager.reconcile_host_stop(key).await;
            }
        }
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

    let preserved_pending_deliveries = {
        let ids: BTreeSet<(String, u64)> = resolved_push_targets
            .iter()
            .map(|(b, _, _, _)| (b.spec.binding_id.clone(), b.generation))
            .chain(
                resolved_reattach_targets
                    .iter()
                    .map(|(b, _, _)| (b.spec.binding_id.clone(), b.generation)),
            )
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

    let host_key_str = resolved_push_targets
        .first()
        .map(|(_, _, _, v)| v.exclusive_host_key.as_str().to_owned())
        .or_else(|| {
            resolved_reattach_targets
                .first()
                .map(|(_, _, v)| v.exclusive_host_key.as_str().to_owned())
        })
        .ok_or_else(|| McpHostError::InvalidArguments("no rollback targets resolved".into()))?;

    // 3. Atomically restore ALL Push binding configs in ONE SQLite transaction,
    //    then re-attach active bindings to ExclusiveSourceHostManager.
    let mut rolled_back_bindings =
        Vec::with_capacity(resolved_push_targets.len() + resolved_reattach_targets.len());
    let mut attach_requests = Vec::new();
    let mut attach_meta = BTreeMap::new();

    if !resolved_push_targets.is_empty() {
        let mut prepared_cfgs = Vec::with_capacity(resolved_push_targets.len());
        let mut batch_specs = Vec::with_capacity(resolved_push_targets.len());
        for (binding, mut sub_cfg, legacy_delivery, validated) in resolved_push_targets {
            let next_status = if binding.spec.status == BindingStatus::Paused {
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
            batch_specs.push((
                binding.spec.owner_agent_id.clone(),
                binding.spec.binding_id.clone(),
                binding.generation,
                config_val,
                next_status,
            ));
            prepared_cfgs.push(sub_cfg);
        }

        let updated_bindings = host
            .with_inbox(move |store| {
                let refs: Vec<(
                    BindingScope<'_>,
                    &serde_json::Value,
                    bool,
                    bool,
                    BindingStatus,
                )> = batch_specs
                    .iter()
                    .map(|(owner, bid, gen, val, status)| {
                        (
                            BindingScope {
                                owner_agent_id: owner.as_str(),
                                binding_id: bid.as_str(),
                                generation: *gen,
                            },
                            val,
                            true,
                            true,
                            *status,
                        )
                    })
                    .collect();
                store.update_mcp_subscription_configs_in_place_batch(&refs, Utc::now())
            })
            .await
            .map_err(McpHostError::Storage)?;

        for (updated, sub_cfg) in updated_bindings.into_iter().zip(prepared_cfgs.into_iter()) {
            rolled_back_bindings.push(updated.spec.binding_id.clone());
            if updated.spec.status != BindingStatus::Paused {
                let req = build_attach_request(&updated, &sub_cfg, &installation)
                    .map_err(map_source_host_error)?;
                attach_meta.insert(
                    updated.spec.binding_id.clone(),
                    (updated.spec.owner_agent_id.clone(), updated.generation),
                );
                attach_requests.push(req);
            }
        }
    }

    // Re-attach any already-converted Collect targets missing from manager.
    for (binding, sub_cfg, _) in resolved_reattach_targets {
        rolled_back_bindings.push(binding.spec.binding_id.clone());
        let req = build_attach_request(&binding, &sub_cfg, &installation)
            .map_err(map_source_host_error)?;
        attach_meta.insert(
            binding.spec.binding_id.clone(),
            (binding.spec.owner_agent_id.clone(), binding.generation),
        );
        attach_requests.push(req);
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

pub(super) fn parse_host_key_for_stop(
    raw: &str,
) -> Result<source_host::ExclusiveHostKey, McpHostError> {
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
