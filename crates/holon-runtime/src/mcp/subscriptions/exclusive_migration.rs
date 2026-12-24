//! Explicit baseline re-establishment and explicit legacy-to-Push migration
//! for exclusive MCP event sources (`#5619`, `#5620`).
//!
//! Legacy `events/resolve` and `events/collect` calls and in-process Collect
//! rollback have been removed in the formal candidate. Restoring the legacy
//! Resolve/Collect path is only possible by stopping the new Holon process and
//! running a matching older Holon + plugin release; the new process never
//! probes legacy RPCs.

use super::{
    authorize_subscription, descriptor_supports_mode,
    exclusive_identity::{self, ExclusivePushSourceKind},
    find_event_descriptor, map_source_host_error, server_host, source_host, summary_from_binding,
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
use uxc_mcp::McpClient;

/// Secret-free summary returned by an explicit legacy -> Push migration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExclusiveMigrationReport {
    pub connector_id: String,
    pub exclusive_host_key: String,
    pub migrated_bindings: Vec<String>,
    pub stripped_poll_params: usize,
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
            "subscription '{binding_id}' is on legacy exclusive Collect; run explicit migration before establishing a stream baseline"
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

/// Explicitly migrate persisted legacy Resolve/Collect (or legacy poll)
/// exclusive bindings for `connector_id` to standard Push (`#5619`, `#5620`):
/// 1. Perform ALL non-destructive preflight checks BEFORE mutating `inbox.db`:
///    target classification, peer alias conflict check, installation
///    eligibility, effective admission policy, host-side upstream identity
///    verification (`getMe` / `bot/v3/info`), host-key match, per-binding Push
///    grants, `StopUnconfirmed` reconciliation, and Push plugin `discover` +
///    `events/list` + schema probe (0 calls to `events/resolve` /
///    `events/collect` / `events/stream`).
/// 2. Preserve all committed entries, binding generation, and unsettled pending
///    deliveries (`pre_migration_stream_key` preserved so historical pending
///    rows drain cleanly); atomically update all target bindings in a single
///    SQLite transaction (recording `gap_detected = true` and clearing the
///    incompatible legacy cursor explicitly, never silently).
/// 3. Launch Push workers (idempotent on re-entry if an earlier attempt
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

    let cfg = load_effective_mcp_config(host)?;
    let installation = cfg.instances.get(connector_id).cloned().ok_or_else(|| {
        McpHostError::SourceUnavailable(format!("unknown connector '{connector_id}'"))
    })?;
    let trusted_provider = source_host::derive_trusted_provider_id(&installation);
    let known_exclusive_provider =
        source_host::is_known_exclusive_provider(trusted_provider.as_deref());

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
        if let Some(ref meta) = parsed.exclusive {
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
        } else if known_exclusive_provider {
            legacy_targets.push((binding.clone(), parsed));
        }
    }

    if legacy_targets.is_empty() && unstarted_push_targets.is_empty() {
        return Err(McpHostError::InvalidArguments(format!(
            "no legacy exclusive Collect bindings found for connector '{connector_id}'"
        )));
    }

    // 1. Non-destructive preflight checks:
    //    (a) peer alias conflict check on persisted prior host keys
    let peer_aliases =
        find_peer_connector_aliases_in_bindings(&all_bindings, connector_id, &prior_host_keys);
    if !peer_aliases.is_empty() {
        return Err(McpHostError::SourceConflict(format!(
            "cannot migrate connector '{connector_id}' while peer alias(es) [{}] share the same exclusive host key",
            peer_aliases.join(", ")
        )));
    }

    //    (b) installation eligibility & consistent source classification across all targets
    if !installation.enabled || !installation.transport.launch_permitted() {
        return Err(McpHostError::GrantDenied(format!(
            "connector '{connector_id}' is disabled or not approved for launch"
        )));
    }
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

    //    (d) per-binding Push grants + prepare updated configs (stashing pollIntervalSecs
    //        and preserving legacy stream_key so unsettled pending deliveries keep draining)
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
        let pre_migration_stream_key = sub_cfg.exclusive.as_ref().map(|m| {
            m.pre_migration_stream_key
                .clone()
                .unwrap_or_else(|| m.stream_key.clone())
        });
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
            pre_migration_stream_key,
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
                        "migration target event '{}' still declares legacy consumption metadata; upgrade to a standard Push plugin before migrating",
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

    // Preserve unsettled pending deliveries count.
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

    //    (f) Reconcile & check any pre-existing StopUnconfirmed BEFORE mutating DB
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

    // 2. Atomically persist ALL updated Push configs in ONE SQLite transaction,
    //    preserving binding_generation, inbox_entries, and pending deliveries.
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
    // `admission_lock` (fails closed if revoked concurrently).
    host.mcp_persist_exclusive_push_admission_if_allowed(source_kind)?;

    // Include any already-converted unstarted Push targets (idempotent re-entry).
    for (binding, sub_cfg) in unstarted_push_targets {
        migrated_bindings.push(binding.spec.binding_id.clone());
        to_start.push((binding, sub_cfg));
    }

    // Keep pending delivery drainer alive so pre-migration committed pending
    // rows finish draining into agent inboxes.
    host.inner.mcp_host.exclusive.ensure_drainer_started(host);
    host.inner.mcp_host.exclusive.notify_drain();

    // 3. Launch Push workers (each acquires the shared StandardPush lease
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
