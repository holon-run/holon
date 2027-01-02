//! Single-flight agent deletion cleanup coordinator.
//!
//! Drives an [`AgentDeletionJob`] through its ordered phases from `Fence` to
//! `Finalize`. Each phase is idempotent: re-running a phase that has already
//! been completed is a safe no-op. On transient failure the job is marked
//! `RetryableFailed` with an actionable `last_error` and persisted retry
//! deadline; a subsequent retry resumes from the failed phase. Failures that a
//! retry cannot resolve stop in the `NeedsAttention` state, which requires an
//! operator decision instead.
//!
//! The coordinator is triggered:
//! - by a coalesced wake after deletion admission;
//! - on daemon startup for crash recovery;
//! - by persisted retry deadlines and a periodic safety sweep.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use sha2::{Digest, Sha256};
use tracing::{debug, info, warn};

use crate::host::RuntimeHost;
pub mod resources;
use crate::runtime::join_once::JoinOnce;
use crate::system::WorkspaceProjectionKind;
use crate::types::deletion_failure::{classify_deletion_failure, deletion_failure_message};
use crate::types::deletion_failure::{mark_ownership_unresolved, DeletionFailureClass};
use crate::types::*;
pub use resources::DeletionResourcesFilter;

#[path = "deletion_archive.rs"]
mod archive;

mod scheduling_maintenance;
mod task_maintenance;
/// Authorization selects a policy, independent of the request's tool/CLI surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentDeletionPolicy {
    PreserveProtectedResources,
    DeleteAgentData,
}

impl From<AgentDeletionMode> for AgentDeletionPolicy {
    fn from(mode: AgentDeletionMode) -> Self {
        match mode {
            AgentDeletionMode::ParentCleanup => Self::PreserveProtectedResources,
            AgentDeletionMode::Delete | AgentDeletionMode::CleanupRepair => Self::DeleteAgentData,
        }
    }
}

/// Interval between periodic deletion coordinator safety/observation sweeps.
/// Deletion admission wakes the coordinator directly and retries use persisted
/// deadlines, so this cadence only bounds low-priority scans.
const DELETION_SWEEP_INTERVAL: Duration = Duration::from_secs(60);
const DELETION_BATCH_LIMIT: usize = 16;
const DELETION_RETRY_BASE: Duration = Duration::from_millis(250);
const DELETION_RETRY_CAP: Duration = Duration::from_secs(30);
/// Retry budget for failures that stay retryable. With the 30s cap this is
/// roughly half an hour of retrying before the job turns terminal, so a
/// persistent non-transient failure cannot re-run every 30s forever.
pub(crate) const DELETION_MAX_ATTEMPTS: u32 = 50;
/// Legacy cleanup status; it is not itself proof of a worktree generation.
pub(crate) const WORKTREE_REMOVAL_INTENT: &str = "removing";

/// Live Git state of a registered worktree needed for reclaim decisions.
#[derive(Debug)]
struct WorktreeReclaimState {
    dirty: bool,
    locked: bool,
    git_identity: Option<RegisteredWorktreeGitIdentity>,
}

/// Git identity of the worktree currently occupying the registered path,
/// compared against the durable registration before removal (#4770 rule 4).
#[derive(Debug)]
struct RegisteredWorktreeGitIdentity {
    git_common_dir: Option<std::path::PathBuf>,
    git_dir: Option<std::path::PathBuf>,
    branch_ref: Option<String>,
    detached: bool,
}
const DELETION_COORDINATOR_ERROR_DELAY: Duration = Duration::from_secs(1);
pub(crate) const LEGACY_DELETION_REPAIR_BATCH_LIMIT: usize = 16;

/// Minimum spacing between legacy deletion residue drain steps while a scan
/// pass still has batches. This bounds residue repair to a fixed background
/// budget; draining through a near-zero sweep reset would re-run every
/// coordinator duty in a continuous hot loop (#3884).
const LEGACY_RESIDUE_DRAIN_INTERVAL: Duration = Duration::from_millis(200);

#[derive(Debug, Default)]
pub(crate) struct LegacyDeletionRepairScanOutcome {
    pub(crate) scanned: usize,
    pub(crate) created: usize,
    pub(crate) ambiguous: usize,
    pub(crate) cursor: Option<String>,
}

// A metadata ACK can outlive the phase caller. Do not overwrite its durable
// job checkpoint while publication or the transaction outcome is unresolved.
#[derive(Debug)]
struct DeletionMetadataPending;

impl std::fmt::Display for DeletionMetadataPending {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("deletion metadata requires reconciliation")
    }
}

impl std::error::Error for DeletionMetadataPending {}

fn deletion_reconciliation_error(error: anyhow::Error) -> anyhow::Error {
    use crate::runtime::mutation_owner::MutationOwnerError;

    if matches!(
        error.downcast_ref::<MutationOwnerError>(),
        Some(MutationOwnerError::NeedsReconcile(_) | MutationOwnerError::Replaced)
    ) || crate::runtime_db::persistence_certainty(&error)
        == Some(crate::runtime_db::PersistenceCertainty::Indeterminate)
    {
        error.context(DeletionMetadataPending)
    } else {
        error
    }
}

impl RuntimeHost {
    async fn commit_deletion_identity_metadata<T: Send + 'static>(
        &self,
        agent_id: String,
        expected_incarnation: Option<u64>,
        scopes: Vec<String>,
        persist: impl FnOnce(&RuntimeHost) -> Result<(T, AgentIdentityRecord)> + Send + 'static,
    ) -> Result<T> {
        self.commit_deletion_metadata(
            agent_id,
            expected_incarnation,
            scopes,
            Vec::new(),
            false,
            persist,
        )
        .await
    }

    /// Reserve `validation_scopes` alongside `agent_id` in sorted order for
    /// serialization and transaction validation, while admitting only `agent_id`
    /// into the metadata identity-change ACK group.
    async fn commit_deletion_identity_metadata_with_validation_scopes<T: Send + 'static>(
        &self,
        agent_id: String,
        expected_incarnation: Option<u64>,
        validation_scopes: Vec<String>,
        persist: impl FnOnce(&RuntimeHost) -> Result<(T, AgentIdentityRecord)> + Send + 'static,
    ) -> Result<T> {
        self.commit_deletion_metadata(
            agent_id,
            expected_incarnation,
            Vec::new(),
            validation_scopes,
            false,
            persist,
        )
        .await
    }

    async fn commit_deletion_metadata<T: Send + 'static>(
        &self,
        agent_id: String,
        expected_incarnation: Option<u64>,
        mut scopes: Vec<String>,
        validation_scopes: Vec<String>,
        require_unloaded: bool,
        persist: impl FnOnce(&RuntimeHost) -> Result<(T, AgentIdentityRecord)> + Send + 'static,
    ) -> Result<T> {
        let mut all_scopes = scopes.clone();
        all_scopes.extend(validation_scopes);
        all_scopes.push(agent_id.clone());
        all_scopes.sort();
        all_scopes.dedup();
        scopes.push(agent_id.clone());
        scopes.sort();
        scopes.dedup();
        let target_only_ack = scopes.len() == 1 && all_scopes.len() > 1;
        let host = self.clone();
        self.run_owned_external_mutation(async move {
            let bootstrap_lock = host.agent_bootstrap_lock(&agent_id);
            let _bootstrap = bootstrap_lock.lock().await;
            let mut reservations = host
                .reserve_agent_mutations(&all_scopes)
                .await
                .map_err(deletion_reconciliation_error)?;
            let _home_guard = host.inner.agent_home_cleanup_lock.lock().await;
            let target = reservations
                .iter()
                .position(|reservation| reservation.agent_id() == agent_id)
                .context("deletion target owner is missing")?;
            let (ack_reservations, target_in_ack) = if target_only_ack {
                (&mut reservations[target..target + 1], 0)
            } else {
                (&mut reservations[..], target)
            };
            let mut facts = host.external_identity_facts(ack_reservations)?;
            if let Some(expected_incarnation) = expected_incarnation {
                anyhow::ensure!(
                    facts[target_in_ack]
                        .identity
                        .as_ref()
                        .is_some_and(|identity| { identity.incarnation == expected_incarnation }),
                    "deletion target identity incarnation changed"
                );
            }
            if require_unloaded {
                anyhow::ensure!(
                    host.try_get_loaded_runtime(&agent_id).await.is_none(),
                    "deletion maintenance requires the original unloaded boundary"
                );
            }
            // Admitted cleanup may have published prepared domains after the
            // deletion fence. The original job/phase transaction below must
            // qualify its authority; only its exact metadata ACK invalidates
            // those views. A rejected SQL attempt retains the original root.
            let mut committed_value = None;
            let result = host
                .commit_external_metadata(ack_reservations, crate::ids::audit_event_id(), || {
                    let (value, identity) = persist(&host)?;
                    facts[target_in_ack].identity = Some(Arc::new(identity));
                    committed_value = Some(value);
                    Ok(((), facts))
                })
                .await;
            match result {
                Ok(()) => Ok(committed_value.expect("metadata ACK must retain its result")),
                Err(error) if committed_value.is_some() => {
                    // Install the exact ACK in this scope; never repeat the phase SQL.
                    if host
                        .reconcile_external_mutations(ack_reservations)
                        .await
                        .is_ok()
                    {
                        Ok(committed_value.expect("known metadata ACK must retain its result"))
                    } else {
                        Err(error.context(DeletionMetadataPending))
                    }
                }
                Err(error)
                    if crate::runtime_db::persistence_certainty(&error)
                        != Some(
                            crate::runtime_db::PersistenceCertainty::DefinitelyNotCommitted,
                        ) =>
                {
                    Err(error.context(DeletionMetadataPending))
                }
                Err(error) => Err(error),
            }
        })
        .await
    }

    /// Spawn the background deletion coordinator task.
    ///
    /// The coordinator periodically sweeps for actionable deletion jobs and
    /// drives them to completion. It is cancelled during graceful shutdown.
    pub fn spawn_daemon_deletion_coordinator(&self) {
        if tokio::runtime::Handle::try_current().is_err() {
            debug!("deletion coordinator not spawned: no Tokio runtime");
            return;
        }
        let mut coordinator = self.inner.daemon_deletion_handle.lock().unwrap();
        if coordinator.is_some() {
            return;
        }
        let host = self.clone();
        let handle = tokio::spawn(async move {
            host.run_daemon_deletion_coordinator().await;
        });
        *coordinator = Some(handle);
    }

    async fn run_daemon_deletion_coordinator(self) {
        let mut startup_recovery_complete = false;
        let mut sweep = tokio::time::interval(DELETION_SWEEP_INTERVAL);
        sweep.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut deletion: Option<JoinOnce<Result<()>>> = None;
        let mut retirement: Option<JoinOnce<Result<()>>> = None;
        let mut idle_cursor = None;
        let mut orphan_cursor = None;
        let mut reminder_cursor = None;
        let mut residue_drain_at: Option<tokio::time::Instant> = None;
        let mut reminder_scan: Option<
            JoinOnce<Result<crate::runtime_db::reclamation_reminders::ReminderScan>>,
        > = None;
        let mut reminders: Option<JoinOnce<Result<Option<String>>>> = None;
        let mut trash_sweep: Option<JoinOnce<()>> = None;
        loop {
            let retry_delay = self
                .next_deletion_coordinator_delay()
                .unwrap_or(DELETION_COORDINATOR_ERROR_DELAY)
                .max(Duration::from_millis(1));
            tokio::select! {
                _ = self.inner.daemon_deletion_token.cancelled() => break,
                _ = sweep.tick() => {
                    if !startup_recovery_complete {
                        match self.runtime_db().agent_deletions().recover_running_jobs(Utc::now()) {
                            Ok(recovered) => {
                                startup_recovery_complete = true;
                                self.dispatch_deletion_resources(None);
                                info!(recovered, "deletion startup recovery complete");
                            }
                            Err(error) => { warn!(%error, "deletion startup recovery failed"); sweep.reset_after(DELETION_COORDINATOR_ERROR_DELAY); continue; }
                        }
                    }
                    residue_drain_at = self.scan_legacy_deletion_residue_step().await;
                    if trash_sweep.is_none() {
                        let host = self.clone();
                        trash_sweep = Some(JoinOnce::new(tokio::spawn(async move {
                            // Removals run off the coordinator so a large
                            // orphan tree cannot stall shutdown admission.
                            match host.sweep_orphan_agent_home_trash().await {
                                Ok(removed) => {
                                    if removed > 0 {
                                        info!(removed, "orphan agent home trash sweep complete");
                                    }
                                }
                                Err(error) => warn!(%error, "orphan agent home trash sweep failed"),
                            }
                        })));
                    }
                    let now = Utc::now();
                    // Orphan supervision detection stays on the 60s coordinator sweep,
                    // independent of the 24h ordinary parent reminder schedule and
                    // independent of `reminders_enabled`.
                    match self.runtime_db().scan_orphaned_subagent_supervisions(orphan_cursor.as_deref(), DELETION_BATCH_LIMIT, now) {
                        Ok(outcome) => {
                            orphan_cursor = outcome.cursor;
                            if outcome.changed > 0 {
                                debug!(observed=outcome.observed, changed=outcome.changed, "orphaned subagent supervisions updated");
                            }
                        }
                        Err(error) => warn!(%error, "orphaned subagent supervision scan failed"),
                    }
                    let config = self.config();
                    let enabled = config.stored_config.runtime.reclamation.reminders_enabled.unwrap_or(true);
                    if enabled && reminder_scan.is_none() {
                        match self.runtime_db().subagent_reminder_scan_is_due(now) {
                            Ok(true) => {
                                let host = self.clone();
                                reminder_scan = Some(JoinOnce::new(tokio::spawn(async move {
                                    host.run_due_subagent_reminder_scan_round_at(DELETION_BATCH_LIMIT, now).await
                                })));
                            }
                            Ok(false) => {}
                            Err(error) => warn!(%error, "subagent reminder daily schedule check failed"),
                        }
                    }
                    // Operator abnormal notices (orphaned supervisions and repeated
                    // parent cleanup failures) always run on the 60s sweep; ordinary
                    // parent reminders inside this batch check `reminders_enabled`.
                    if reminders.is_none() {
                        let host = self.clone();
                        let cursor = reminder_cursor.take();
                        reminders = Some(JoinOnce::new(tokio::spawn(async move {
                            host.process_subagent_reminder_batch_at(cursor, now).await
                        })));
                    }
                    if retirement.is_none() {
                        let grace = Duration::from_secs(config.stored_config.runtime.reclamation.idle_grace_seconds.unwrap_or(600).max(1));
                        match self.scan_idle_runtime_candidates(&mut idle_cursor, DELETION_BATCH_LIMIT, grace, config.stored_config.runtime.reclamation.idle_retirement_enabled.unwrap_or(false)).await {
                            Ok(candidates) => if let Some((agent_id, generation)) = candidates.into_iter().next() {
                                let host = self.clone();
                                retirement = Some(JoinOnce::new(tokio::spawn(async move { host.try_retire_idle_runtime(&agent_id, generation).await })));
                            },
                            Err(error) => warn!(%error, "idle runtime observation failed"),
                        }
                    }
                    if deletion.is_none() { deletion = Some(JoinOnce::new(self.spawn_deletion_batch())); }
                }
                _ = async { tokio::time::sleep_until(residue_drain_at.unwrap()).await }, if residue_drain_at.is_some() => {
                    // Paced continuation of the legacy residue scan pass; it
                    // must not reset the shared sweep interval (#3884).
                    residue_drain_at = self.scan_legacy_deletion_residue_step().await;
                }
                _ = self.inner.daemon_deletion_notify.notified(), if startup_recovery_complete => {
                    if deletion.is_none() { deletion = Some(JoinOnce::new(self.spawn_deletion_batch())); }
                }
                _ = tokio::time::sleep(retry_delay), if startup_recovery_complete && deletion.is_none() => {
                    deletion = Some(JoinOnce::new(self.spawn_deletion_batch()));
                }
                result = async { deletion.as_mut().unwrap().await }, if deletion.is_some() => {
                    deletion = None;
                    if !matches!(result, Ok(Ok(()))) { warn!(?result, "deletion batch failed"); }
                    if self.runtime_db().agent_deletions().due_jobs(Utc::now(), 1).is_ok_and(|jobs| !jobs.is_empty()) { deletion = Some(JoinOnce::new(self.spawn_deletion_batch())); }
                }
                result = async { reminder_scan.as_mut().unwrap().await }, if reminder_scan.is_some() => {
                    reminder_scan = None;
                    match result {
                        Ok(Ok(outcome)) => {
                            if outcome.changed > 0 || outcome.staged_outbox > 0 {
                                debug!(
                                    observed = outcome.observed,
                                    changed = outcome.changed,
                                    staged_outbox = outcome.staged_outbox,
                                    "daily subagent reminder scan round completed"
                                );
                            }
                            if outcome.staged_outbox > 0 && reminders.is_none() {
                                let host = self.clone();
                                let cursor = reminder_cursor.take();
                                let now = Utc::now();
                                reminders = Some(JoinOnce::new(tokio::spawn(async move {
                                    host.process_subagent_reminder_batch_at(cursor, now).await
                                })));
                            }
                        }
                        other => warn!(?other, "daily subagent reminder scan round failed"),
                    }
                }
                result = async { reminders.as_mut().unwrap().await }, if reminders.is_some() => {
                    reminders = None;
                    match result { Ok(Ok(cursor)) => reminder_cursor = cursor, other => warn!(?other, "subagent reminder batch deferred") }
                }
                result = async { retirement.as_mut().unwrap().await }, if retirement.is_some() => {
                    retirement = None;
                    if !matches!(result, Ok(Ok(()))) { debug!(?result, "idle retirement deferred"); }
                }
                _ = async { trash_sweep.as_mut().unwrap().await }, if trash_sweep.is_some() => {
                    trash_sweep = None;
                }
            }
        }
        // Do not detach phase work or drop a closed runtime gate on shutdown.
        if let Some(job) = deletion {
            let _ = job.await;
        }
        if let Some(job) = reminder_scan {
            let _ = job.await;
        }
        if let Some(job) = reminders {
            let _ = job.await;
        }
        if let Some(job) = retirement {
            let _ = job.await;
        }
        if let Some(job) = trash_sweep {
            let _ = job.await;
        }
    }

    pub(crate) async fn run_due_subagent_reminder_scan_round_at(
        &self,
        page_limit: usize,
        now: chrono::DateTime<Utc>,
    ) -> Result<crate::runtime_db::reclamation_reminders::ReminderScan> {
        let mut total = crate::runtime_db::reclamation_reminders::ReminderScan::default();
        loop {
            if self.inner.daemon_deletion_token.is_cancelled() {
                break;
            }
            let enabled = self
                .config()
                .stored_config
                .runtime
                .reclamation
                .reminders_enabled
                .unwrap_or(true);
            let page = self
                .runtime_db()
                .scan_subagent_reminder_page(page_limit, now, enabled)?;
            if !page.ran {
                total.next_due_at = page.next_due_at;
                break;
            }
            total.ran = true;
            total.observed += page.observed;
            total.changed += page.changed;
            total.staged_outbox += page.staged_outbox;
            total.has_more = page.has_more;
            total.cursor = page.cursor;
            total.next_due_at = page.next_due_at;
            if !page.has_more {
                break;
            }
            tokio::task::yield_now().await;
        }
        Ok(total)
    }

    pub(crate) async fn process_subagent_reminder_batch_at(
        &self,
        cursor: Option<String>,
        now: chrono::DateTime<Utc>,
    ) -> Result<Option<String>> {
        // Orphaned supervision and repeatedly blocked cleanup notices target the
        // operator and remain active even when ordinary parent reminders are
        // disabled or between daily discovery rounds.
        let operator = self.config().default_agent_id.clone();
        if let Some(brief) = self
            .runtime_db()
            .orphan_cleanup_notice(&operator, DELETION_BATCH_LIMIT)?
        {
            self.persist_cold_brief_evidence(brief.clone()).await?;
            self.runtime_db()
                .acknowledge_subagent_reminder(&brief.id, now)?;
        }
        if !self
            .config()
            .stored_config
            .runtime
            .reclamation
            .reminders_enabled
            .unwrap_or(true)
        {
            return Ok(cursor);
        }
        let messages = self
            .runtime_db()
            .pending_subagent_reminders(cursor.as_deref(), DELETION_BATCH_LIMIT)?;
        let next = if messages.len() == DELETION_BATCH_LIMIT {
            messages.last().map(|m| m.agent_id.clone())
        } else {
            None
        };
        for message in messages {
            if self.inner.daemon_deletion_token.is_cancelled()
                || !self
                    .config()
                    .stored_config
                    .runtime
                    .reclamation
                    .reminders_enabled
                    .unwrap_or(true)
            {
                break;
            }
            if !self
                .runtime_db()
                .subagent_reminder_is_current(&message, now)?
            {
                continue;
            }
            // Reuse the durable ID when activation/enqueue crosses idle retirement.
            for _ in 0..3 {
                let runtime = self.get_or_create_agent(&message.agent_id).await?;
                match runtime.enqueue(message.clone()).await {
                    Ok(_) => {
                        self.runtime_db()
                            .acknowledge_subagent_reminder(&message.id, now)?;
                        break;
                    }
                    Err(error)
                        if crate::runtime_error::describe_runtime_error(&error).code
                            == "runtime_instance_retiring" =>
                    {
                        continue
                    }
                    Err(error) => {
                        debug!(parent=%message.agent_id,%error,"subagent reminder deferred");
                        break;
                    }
                }
            }
        }
        Ok(next)
    }

    fn spawn_deletion_batch(&self) -> tokio::task::JoinHandle<Result<()>> {
        let host = self.clone();
        let executor = tokio::runtime::Handle::current();
        // Existing phases include synchronous filesystem/SQLite operations.
        // Keep their owned worker from stalling scans and shutdown admission.
        tokio::task::spawn_blocking(move || executor.block_on(host.process_due_deletion_batch()))
    }

    pub(crate) fn notify_deletion_coordinator(&self) {
        self.inner.daemon_deletion_notify.notify_one();
    }

    fn next_deletion_coordinator_delay(&self) -> Result<Duration> {
        let Some(next_attempt_at) = self.runtime_db().agent_deletions().earliest_retry_at()? else {
            return Ok(DELETION_SWEEP_INTERVAL);
        };
        Ok((next_attempt_at - Utc::now())
            .to_std()
            .unwrap_or(Duration::ZERO))
    }

    /// Run one legacy deletion residue batch and return the deadline for the
    /// next paced drain step while the scan pass still has batches. Errors
    /// defer back to the regular sweep cadence instead of tightening it.
    async fn scan_legacy_deletion_residue_step(&self) -> Option<tokio::time::Instant> {
        match self.scan_legacy_deletion_residue_batch().await {
            Ok(outcome) => {
                if outcome.created > 0 || outcome.ambiguous > 0 {
                    info!(
                        scanned = outcome.scanned,
                        created = outcome.created,
                        ambiguous = outcome.ambiguous,
                        "legacy deletion scan completed"
                    );
                }
                outcome
                    .cursor
                    .map(|_| tokio::time::Instant::now() + LEGACY_RESIDUE_DRAIN_INTERVAL)
            }
            Err(error) => {
                warn!(%error, "legacy deletion scan failed");
                None
            }
        }
    }

    pub(crate) async fn scan_legacy_deletion_residue_batch(
        &self,
    ) -> Result<LegacyDeletionRepairScanOutcome> {
        let batch = self
            .runtime_db()
            .agent_identities()
            .next_legacy_deletion_scan_batch(LEGACY_DELETION_REPAIR_BATCH_LIMIT)?;
        let mut outcome = LegacyDeletionRepairScanOutcome {
            scanned: batch.identities.len(),
            cursor: batch.cursor.clone(),
            ..LegacyDeletionRepairScanOutcome::default()
        };
        let mut existing_jobs = std::collections::BTreeMap::new();
        let mut unverified_completed_ids = Vec::new();
        for identity in &batch.identities {
            if identity.agent_id == self.config().default_agent_id {
                continue;
            }
            let existing_job = self
                .runtime_db()
                .agent_deletions()
                .latest_for_agent(&identity.agent_id);
            match &existing_job {
                Ok(Some(job))
                    if identity.status == AgentRegistryStatus::Deleted
                        && job.status == AgentDeletionStatus::Completed
                        && job.residue_verified_at.is_none() =>
                {
                    unverified_completed_ids.push(identity.agent_id.clone());
                }
                Ok(_) => {}
                Err(_) => {
                    // Defer returning this decode/read error until the ordered
                    // admission pass reaches this identity, so earlier valid
                    // entries in the batch still persist their side effects.
                    existing_jobs.insert(identity.agent_id.clone(), existing_job);
                    break;
                }
            }
            existing_jobs.insert(identity.agent_id.clone(), existing_job);
        }
        let mut batch_verifications = if unverified_completed_ids.is_empty() {
            std::collections::BTreeMap::new()
        } else {
            crate::runtime_db::agent_deletion_cleanup::verify_private_history_cleared_batch(
                self.runtime_db(),
                &unverified_completed_ids,
            )?
        };

        for identity in &batch.identities {
            if identity.agent_id == self.config().default_agent_id {
                continue;
            }
            let existing_job = match existing_jobs.remove(&identity.agent_id) {
                Some(result) => result?,
                None => self
                    .runtime_db()
                    .agent_deletions()
                    .latest_for_agent(&identity.agent_id)?,
            };
            if existing_job.as_ref().is_some_and(|job| {
                matches!(
                    job.status,
                    AgentDeletionStatus::Pending
                        | AgentDeletionStatus::Running
                        | AgentDeletionStatus::RetryableFailed
                        | AgentDeletionStatus::NeedsAttention
                        | AgentDeletionStatus::Quarantined
                        | AgentDeletionStatus::Abandoned
                )
            }) {
                continue;
            }
            match identity.status {
                AgentRegistryStatus::Deleted => {
                    // Completed jobs split three ways (#4711): pipeline- or
                    // scanner-verified jobs skip the multi-table assert so
                    // idle rounds stop paying the periodic slow read;
                    // marker-less legacy jobs verify once and then persist the
                    // marker; a failed verification falls through to create a
                    // cleanup repair, preserving the reverse discovery path.
                    let mut failed_completed_repair = None;
                    match existing_job
                        .as_ref()
                        .filter(|job| job.status == AgentDeletionStatus::Completed)
                    {
                        Some(job) if job.residue_verified_at.is_some() => continue,
                        Some(job) => {
                            let verify_res = batch_verifications
                                .remove(&identity.agent_id)
                                .unwrap_or_else(|| {
                                    crate::runtime_db::agent_deletion_cleanup::assert_private_history_cleared(
                                        self.runtime_db(),
                                        &identity.agent_id,
                                    )
                                });
                            match verify_res {
                                Ok(()) => {
                                    let mut verified = job.clone();
                                    verified.residue_verified_at = Some(Utc::now());
                                    self.runtime_db().agent_deletions().update(&verified)?;
                                    continue;
                                }
                                Err(err) => {
                                    if job.mode == AgentDeletionMode::CleanupRepair {
                                        failed_completed_repair = Some((job.clone(), err));
                                    }
                                }
                            }
                        }
                        None => {}
                    }
                    let target = identity.clone();
                    let (_, _, created) = self
                        .commit_deletion_identity_metadata(
                            target.agent_id.clone(),
                            Some(target.incarnation),
                            Vec::new(),
                            move |host| {
                                let result = host.runtime_db().agent_deletions().begin(
                                    &target.agent_id,
                                    target.revision,
                                    "legacy_residue_scanner",
                                    false,
                                )?;
                                Ok((result.clone(), result.0))
                            },
                        )
                        .await
                        .with_context(|| {
                            format!(
                                "admitting cleanup repair for deleted agent {}",
                                identity.agent_id
                            )
                        })?;
                    if created {
                        // Admission is durable even if later scan work fails.
                        self.notify_deletion_coordinator();
                    } else if let Some((mut completed_repair, verify_err)) = failed_completed_repair
                    {
                        // A same-incarnation Completed `CleanupRepair` whose proof is
                        // missing or not yet purged (and which was not already the
                        // one-shot explicit recreation repair) is left untouched so
                        // explicit `create` can re-validate incarnation and ownership
                        // in its writer transaction and admit at most one repair
                        // (#5788, #5792). Never park, create a nested job, or fake
                        // `residue_verified_at`.
                        let defer_to_explicit_recreation = verify_err
                            .downcast_ref::<crate::runtime_db::agent_deletion_cleanup::RepairableCleanupProofError>()
                            .is_some()
                            && completed_repair.requested_by
                                != crate::runtime_db::repositories::RECREATION_PROOF_REPAIR_REQUESTER
                            && completed_repair.expected_identity_revision == identity.revision
                            && completed_repair.created_at >= identity.created_at;
                        // `ensure_agent_deletion_tx` refuses to auto-spawn a nested
                        // `CleanupRepair` on top of an already-Completed `CleanupRepair`.
                        // Park the failed repair for operator attention unless the
                        // verification read hit a transient SQLite busy/locked or I/O
                        // error, or is deferred to explicit recreation above.
                        let is_transient_storage = verify_err.chain().any(|cause| {
                            cause.downcast_ref::<std::io::Error>().is_some()
                                || matches!(
                                    cause.downcast_ref::<rusqlite::Error>(),
                                    Some(rusqlite::Error::SqliteFailure(
                                        rusqlite::ffi::Error {
                                            code: rusqlite::ffi::ErrorCode::DatabaseBusy
                                                | rusqlite::ffi::ErrorCode::DatabaseLocked,
                                            ..
                                        },
                                        _
                                    ))
                                )
                        });
                        if !defer_to_explicit_recreation && !is_transient_storage {
                            let now = Utc::now();
                            completed_repair.park_for_attention_with_cleanup_state(
                                AgentDeletionFailureKind::TerminalInvariant,
                                deletion_failure_message(&verify_err),
                                now,
                                true,
                            );
                            self.runtime_db()
                                .agent_deletions()
                                .update(&completed_repair)?;
                        }
                    }
                    outcome.created += usize::from(created);
                }
                AgentRegistryStatus::Deleting => {
                    if existing_job.is_none()
                        && self.emit_legacy_deletion_ambiguity(
                            &identity,
                            "deleting_identity_without_job",
                            serde_json::json!({}),
                        )?
                    {
                        outcome.ambiguous += 1;
                    }
                }
                AgentRegistryStatus::Active => {
                    if identity.kind != AgentKind::Child
                        || identity.ownership() != AgentOwnership::ParentSupervised
                    {
                        continue;
                    }
                    let Some(relations) = self
                        .runtime_db()
                        .agent_canonical_relations()
                        .latest(&identity.agent_id)?
                    else {
                        if self.emit_legacy_deletion_ambiguity(
                            &identity,
                            "canonical_relations_missing",
                            serde_json::json!({
                                "legacy_parent_agent_id": identity.parent_agent_id,
                                "legacy_delegated_from_task_id": identity.delegated_from_task_id,
                            }),
                        )? {
                            outcome.ambiguous += 1;
                        }
                        continue;
                    };
                    if relations.resolution != AgentCanonicalResolution::Resolved {
                        if self.emit_legacy_deletion_ambiguity(
                            &identity,
                            "canonical_relations_unresolved",
                            serde_json::json!({
                                "resolution": relations.resolution,
                                "issues": relations.issues,
                            }),
                        )? {
                            outcome.ambiguous += 1;
                        }
                        continue;
                    }
                    let Some(lineage) = relations.lineage.as_ref() else {
                        if self.emit_legacy_deletion_ambiguity(
                            &identity,
                            "canonical_lineage_missing",
                            serde_json::json!({}),
                        )? {
                            outcome.ambiguous += 1;
                        }
                        continue;
                    };
                    let Some(supervision) = relations.supervision.as_ref() else {
                        if self.emit_legacy_deletion_ambiguity(
                            &identity,
                            "canonical_supervision_missing",
                            serde_json::json!({}),
                        )? {
                            outcome.ambiguous += 1;
                        }
                        continue;
                    };
                    let Some(durability) = relations.durability.as_ref() else {
                        if self.emit_legacy_deletion_ambiguity(
                            &identity,
                            "canonical_durability_missing",
                            serde_json::json!({}),
                        )? {
                            outcome.ambiguous += 1;
                        }
                        continue;
                    };
                    let Some(attachment) = relations.lifecycle_attachment.as_ref() else {
                        if self.emit_legacy_deletion_ambiguity(
                            &identity,
                            "canonical_lifecycle_attachment_missing",
                            serde_json::json!({}),
                        )? {
                            outcome.ambiguous += 1;
                        }
                        continue;
                    };
                    if durability.durability != AgentCanonicalDurability::Ephemeral
                        || attachment.attachment != AgentLifecycleAttachment::SupervisionAttached
                    {
                        continue;
                    }
                    if lineage.parent_agent_id != supervision.supervisor_agent_id
                        || supervision.state != AgentSupervisionState::Active
                    {
                        if self.emit_legacy_deletion_ambiguity(
                            &identity,
                            "canonical_parent_supervision_conflict",
                            serde_json::json!({
                                "lineage_parent_agent_id": lineage.parent_agent_id,
                                "supervisor_agent_id": supervision.supervisor_agent_id,
                                "supervision_state": supervision.state,
                            }),
                        )? {
                            outcome.ambiguous += 1;
                        }
                        continue;
                    }
                    let Some(task_id) = supervision.delegated_from_task_id.as_deref() else {
                        if self.emit_legacy_deletion_ambiguity(
                            &identity,
                            "delegated_task_missing",
                            serde_json::json!({
                                "supervisor_agent_id": supervision.supervisor_agent_id,
                            }),
                        )? {
                            outcome.ambiguous += 1;
                        }
                        continue;
                    };
                    let Some(task) = self.runtime_db().tasks().latest(task_id)? else {
                        if self.emit_legacy_deletion_ambiguity(
                            &identity,
                            "delegated_task_record_missing",
                            serde_json::json!({
                                "task_id": task_id,
                                "supervisor_agent_id": supervision.supervisor_agent_id,
                            }),
                        )? {
                            outcome.ambiguous += 1;
                        }
                        continue;
                    };
                    if task.agent_id != supervision.supervisor_agent_id {
                        if self.emit_legacy_deletion_ambiguity(
                            &identity,
                            "delegated_task_owner_conflict",
                            serde_json::json!({
                                "task_id": task.id,
                                "task_owner_agent_id": task.agent_id,
                                "supervisor_agent_id": supervision.supervisor_agent_id,
                            }),
                        )? {
                            outcome.ambiguous += 1;
                        }
                        continue;
                    }
                    if task.kind == TaskKind::ActorInvocation {
                        continue;
                    }
                    if !task.kind.is_child_agent() {
                        if self.emit_legacy_deletion_ambiguity(
                            &identity,
                            "delegated_task_kind_conflict",
                            serde_json::json!({
                                "task_id": task.id,
                                "task_kind": task.kind,
                            }),
                        )? {
                            outcome.ambiguous += 1;
                        }
                        continue;
                    }
                    if !is_legacy_repair_terminal_task(&task) {
                        continue;
                    }
                    if !legacy_task_deletes_child_on_terminal(&task) {
                        continue;
                    }
                    let target = identity.clone();
                    let parent_agent_id = supervision.supervisor_agent_id.clone();
                    let command_task_id = task_id.to_string();
                    match self.commit_deletion_identity_metadata_with_validation_scopes(
                        target.agent_id.clone(),
                        Some(target.incarnation),
                        vec![parent_agent_id.clone()],
                        move |host| {
                            let result = host.runtime_db().agent_deletions()
                                .begin_terminal_ephemeral_child(
                                    &target.agent_id,
                                    &parent_agent_id,
                                    &command_task_id,
                                    "legacy_residue_scanner",
                                )?;
                            Ok((result.clone(), result.0))
                        },
                    ).await {
                        Ok((_, _, created)) => {
                            if created {
                                self.notify_deletion_coordinator();
                                self.drain_retired_runtime(&identity.agent_id, identity.incarnation).await?;
                                outcome.created += 1;
                            }
                        }
                        Err(error)
                            if crate::runtime_db::repositories::
                                is_terminal_child_deletion_admission_rejected(&error) =>
                        {
                            if self.emit_legacy_deletion_ambiguity(
                                &identity,
                                "terminal_child_admission_rejected",
                                serde_json::json!({
                                    "task_id": task_id,
                                    "error": error.to_string(),
                                }),
                            )? {
                                outcome.ambiguous += 1;
                            }
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
        }
        self.runtime_db()
            .agent_identities()
            .commit_legacy_deletion_scan_batch(&batch)?;
        Ok(outcome)
    }

    /// Remove orphaned `*.deleting_trash` directories under the agents root.
    ///
    /// A trash directory is created only by [`RuntimeHost::deletion_phase_home`]
    /// renaming an agent home right before removal. When trash removal fails
    /// and the deletion job finalizes anyway (older builds), or an unexpected
    /// crash leaves trash behind, no database record points at the leftover
    /// directory anymore, so this filesystem-level sweep is the only recovery
    /// path. Names are matched by suffix only: agent ids may contain `.`, so a
    /// trash name cannot be reversed into a reliable agent id. A candidate
    /// whose exact name belongs to a registered non-deleted identity is a
    /// live home whose legacy id collides with the reserved suffix, not
    /// trash, and is skipped.
    pub(crate) async fn sweep_orphan_agent_home_trash(&self) -> Result<usize> {
        let agents_root = self.config().data_dir.join("agents");
        let entries = std::fs::read_dir(&agents_root)
            .with_context(|| format!("reading agents root {}", agents_root.display()))?;
        let mut removed = 0usize;
        for entry in entries {
            let entry =
                entry.with_context(|| format!("reading agents root {}", agents_root.display()))?;
            let file_name = entry.file_name();
            if !file_name.to_string_lossy().ends_with(".deleting_trash") {
                continue;
            }
            if file_name.to_str().is_none() {
                // Runtime-created trash names are UTF-8; leave anything
                // else for an operator instead of deleting silently.
                warn!(entry = %entry.path().display(), "skipping non-UTF-8 agent home trash name");
                continue;
            }
            let trash_dir = entry.path();
            match self.remove_orphan_agent_home_trash(&trash_dir).await {
                Ok(true) => {
                    removed += 1;
                    info!(trash = %trash_dir.display(), "removed orphan agent home trash");
                }
                Ok(false) => {}
                Err(error) => {
                    warn!(trash = %trash_dir.display(), %error, "failed to remove orphan agent home trash")
                }
            }
        }
        Ok(removed)
    }

    pub(crate) async fn remove_orphan_agent_home_trash(&self, trash_dir: &Path) -> Result<bool> {
        // Enumeration is not ownership evidence. Recheck under the same fence
        // as deletion admission and Home rename/removal, including legacy aliases.
        let _home_guard = self.inner.agent_home_cleanup_lock.lock().await;
        let agents_root = self.config().data_dir.join("agents");
        let Some(name) = trash_dir.file_name().and_then(|name| name.to_str()) else {
            return Ok(false);
        };
        if !name.ends_with(".deleting_trash")
            || self.registered_home_claimant(name)?.is_some()
            || self
                .registered_trash_alias_claimant(trash_dir, None)?
                .is_some()
        {
            return Ok(false);
        }
        ensure_deletable_agent_home(trash_dir, &agents_root)?;
        match std::fs::remove_dir_all(trash_dir) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error).with_context(|| {
                format!("removing orphan agent home trash {}", trash_dir.display())
            }),
        }
    }

    /// Whether `name` belongs to a registered non-deleted agent identity.
    ///
    /// `*.deleting_trash` names can collide with legacy agent ids created
    /// before the suffix was reserved; such a directory is a live home, not
    /// trash, and must never be removed as trash.
    fn registered_home_claimant(&self, name: &str) -> Result<Option<AgentIdentityRecord>> {
        Ok(match self.runtime_db().agent_identities().latest(name)? {
            Some(identity) if identity.status != AgentRegistryStatus::Deleted => Some(identity),
            _ => None,
        })
    }

    /// Home removal and orphan sweeping use the same full/legacy ownership test.
    fn registered_trash_alias_claimant(
        &self,
        trash_dir: &Path,
        excluded_agent_id: Option<&str>,
    ) -> Result<Option<AgentIdentityRecord>> {
        let agents_root = self.config().data_dir.join("agents");
        Ok(self
            .runtime_db()
            .agent_identities()
            .latest_all()?
            .into_iter()
            .find(|identity| {
                identity.status != AgentRegistryStatus::Deleted
                    && Some(identity.agent_id.as_str()) != excluded_agent_id
                    && (agents_root.join(format!("{}.deleting_trash", identity.agent_id))
                        == trash_dir
                        || self
                            .agent_data_dir(&identity.agent_id)
                            .with_extension("deleting_trash")
                            == trash_dir)
            }))
    }

    fn emit_legacy_deletion_ambiguity(
        &self,
        identity: &AgentIdentityRecord,
        reason_code: &str,
        details: serde_json::Value,
    ) -> Result<bool> {
        let data = serde_json::json!({
            "agent_id": identity.agent_id,
            "identity_status": identity.status,
            "identity_revision": identity.revision,
            "incarnation": identity.incarnation,
            "reason_code": reason_code,
            "details": details,
        });
        let mut hasher = Sha256::new();
        hasher.update(b"legacy_deletion_repair_ambiguity");
        hasher.update([0]);
        hasher.update(identity.agent_id.as_bytes());
        hasher.update([0]);
        hasher.update(identity.incarnation.to_le_bytes());
        hasher.update(identity.revision.to_le_bytes());
        hasher.update(reason_code.as_bytes());
        hasher.update(serde_json::to_vec(&data)?);
        let digest = format!("{:x}", hasher.finalize());
        let mut event = AuditEvent::legacy("legacy_deletion_repair_ambiguous", data);
        event.id = format!("event_{}", &digest[..15]);
        event.created_at = identity.updated_at;
        if self
            .runtime_db()
            .audit_events()
            .has_event_by_id(&event.id)?
        {
            return Ok(false);
        }
        self.runtime_db()
            .audit_events()
            .append(Some(&identity.agent_id), &event)?;
        Ok(true)
    }

    async fn process_due_deletion_batch(&self) -> Result<()> {
        let jobs = self
            .runtime_db()
            .agent_deletions()
            .due_jobs(Utc::now(), DELETION_BATCH_LIMIT)?;
        for job in jobs {
            if self.inner.daemon_deletion_token.is_cancelled() {
                break;
            }
            let _ = self.execute_deletion_job(job).await;
        }
        Ok(())
    }

    /// Drive a single deletion job through its remaining phases.
    pub(crate) async fn execute_deletion_job(&self, mut job: AgentDeletionJob) -> Result<()> {
        if let Some(fresh) = self
            .runtime_db()
            .agent_deletions()
            .latest_for_agent(&job.agent_id)?
        {
            let now = Utc::now();
            let actionable = fresh.status == AgentDeletionStatus::Pending
                || (fresh.status == AgentDeletionStatus::RetryableFailed
                    && fresh.next_attempt_at.is_none_or(|deadline| deadline <= now));
            if !actionable {
                debug!(
                    agent_id = %job.agent_id,
                    status = ?fresh.status,
                    "deletion job is not due"
                );
                return Ok(());
            }
            job = fresh;
        }
        let agent_id = job.agent_id.clone();
        info!(
            agent_id = %agent_id,
            deletion_id = %job.deletion_id,
            phase = ?job.phase,
            status = ?job.status,
            "executing deletion job"
        );

        // Legacy jobs can have advanced past Quiesce without ever settling or
        // purging private history. Persist a restart at the cancellation gate,
        // rather than skipping the new contract. A completed purge must not
        // replay writers (including the Quiesce audit) and recreate residue.
        // A pending resume must stop on changed settlement evidence, not
        // rewind into phases that could repair or overwrite that evidence.
        let resume = job.phase == AgentDeletionPhase::Workspace
            && job.workspace_resume.as_ref().is_some_and(|receipt| {
                receipt.consumed_at.is_none() && receipt.invalidated_at.is_none()
            });
        let active_reverify = job.phase == AgentDeletionPhase::Workspace
            && job.workspace_reverify.as_ref().is_some_and(|receipt| {
                receipt.consumed_at.is_none() && receipt.invalidated_at.is_none()
            });
        let mut recovery_failure: Option<(anyhow::Error, bool)> = None;
        if !resume && !active_reverify {
            let _ =
                crate::runtime_db::agent_deletion_repair::rehome_proven_post_purge_target_audits(
                    self.runtime_db(),
                    &agent_id,
                )?;
            let has_command_leases = job
                .force_delete_audit
                .as_ref()
                .is_some_and(|audit| !audit.command_leases.is_empty());
            use crate::runtime_db::agent_deletion_cleanup::DeletionPhaseRecoveryCheck;
            match crate::runtime_db::agent_deletion_cleanup::check_deletion_phase_recovery(
                self.runtime_db(),
                &agent_id,
                job.phase,
                job.mode,
                has_command_leases,
            ) {
                Ok(DeletionPhaseRecoveryCheck::Ready) => {}
                Ok(DeletionPhaseRecoveryCheck::LegacyRestartRequired { reason }) => {
                    debug!(
                        agent_id,
                        %reason,
                        "restarting deletion without current cleanup proof"
                    );
                    job.phase = if job.mode == AgentDeletionMode::CleanupRepair {
                        AgentDeletionPhase::Quiesce
                    } else {
                        AgentDeletionPhase::Fence
                    };
                }
                Ok(DeletionPhaseRecoveryCheck::ResumeAtIndex { reason }) => {
                    debug!(
                        agent_id = %agent_id,
                        %reason,
                        "cleanup repair resumes at the private history purge phase"
                    );
                    job.phase = AgentDeletionPhase::Index;
                }
                Ok(DeletionPhaseRecoveryCheck::Blocked { error }) => {
                    recovery_failure = Some((mark_ownership_unresolved(error), true));
                }
                Err(error) => {
                    recovery_failure = Some((error, false));
                }
            }
        }
        job.status = AgentDeletionStatus::Running;
        job.attempts = job.attempts.saturating_add(1);
        job.last_error = None;
        job.failure_kind = None;
        job.required_input = None;
        job.workspace_conflict = None;
        job.next_attempt_at = None;
        let claim_at = Utc::now();
        job.updated_at = claim_at;
        if !self
            .runtime_db()
            .agent_deletions()
            .claim_due(&job, claim_at)?
        {
            debug!(agent_id = %job.agent_id, "deletion job claim lost");
            return Ok(());
        }
        if let Some((err, blocked)) = recovery_failure {
            let phase = job.phase;
            let error_msg = deletion_failure_message(&err);
            warn!(
                agent_id = %agent_id,
                phase = ?phase,
                blocked,
                error = %error_msg,
                "deletion recovery check halted phase progression"
            );
            let now = Utc::now();
            let residue_retained = self.observed_quarantine_residue_retained(&job);
            let private_history_cleanup_started = self
                .runtime_db()
                .transaction(|tx| {
                    crate::runtime_db::agent_deletion_cleanup::private_history_cleanup_started_tx(
                        tx, &agent_id,
                    )
                })
                .unwrap_or_else(|_| job.phase.is_irreversible_cleanup_started());
            settle_deletion_failure(
                &mut job,
                &err,
                error_msg,
                now,
                residue_retained,
                private_history_cleanup_started,
            )?;
            self.runtime_db().agent_deletions().update(&job)?;
            if job.status == AgentDeletionStatus::NeedsAttention || job.status.is_terminal() {
                if let Ok(Some(identity)) = self.agent_identity_record(&agent_id) {
                    self.refresh_agent_list_identity(&identity);
                }
            }
            return Err(anyhow!(
                "deletion job for {agent_id} failed at phase {phase:?}: {err}"
            ));
        }

        // Execute each phase from the current one onward.
        let phases = AgentDeletionPhase::ALL;
        let start_idx = phases.iter().position(|p| *p == job.phase).unwrap_or(0);
        for phase in &phases[start_idx..] {
            // Skip if we've already advanced past this phase.
            if job.phase > *phase {
                continue;
            }

            #[cfg(any(test, feature = "http-test-support"))]
            let hook_result = match self.current_deletion_coordinator_phase_hook() {
                Some(hook) => hook.on_phase(&agent_id, *phase).await,
                None => Ok(()),
            };
            #[cfg(not(any(test, feature = "http-test-support")))]
            let hook_result: Result<()> = Ok(());

            let result = if let Err(err) = hook_result {
                Err(err)
            } else if resume && *phase == AgentDeletionPhase::Workspace {
                match self.consume_workspace_resume(&job).await {
                    Ok(advanced) => {
                        // Consumption and the Workspace checkpoint committed together.
                        job = advanced;
                        continue;
                    }
                    Err(error) => {
                        if let Some(receipt) = &mut job.workspace_resume {
                            receipt.invalidated_at = Some(Utc::now());
                        }
                        Err(mark_ownership_unresolved(error))
                    }
                }
            } else if *phase == AgentDeletionPhase::Workspace {
                let policy = AgentDeletionPolicy::from(job.mode);
                match self.deletion_phase_workspace(&mut job, policy).await {
                    Ok((
                        conflict_consumed_at,
                        reverify_consumed_at,
                        policy_migration_consumed_at,
                    )) if conflict_consumed_at.is_some()
                        || reverify_consumed_at.is_some()
                        || policy_migration_consumed_at.is_some() =>
                    {
                        let mut updated = job.clone();
                        if let Some(consumed_at) = conflict_consumed_at {
                            updated.mark_unconsumed_conflict_resolutions_consumed(consumed_at);
                        }
                        if let Some(consumed_at) = reverify_consumed_at {
                            if let Some(receipt) = &mut updated.workspace_reverify {
                                receipt.consumed_at = Some(consumed_at);
                            }
                        }
                        if let Some(consumed_at) = policy_migration_consumed_at {
                            if let Some(receipt) = &mut updated.policy_migration {
                                receipt.consumed_at = Some(consumed_at);
                            }
                        }
                        Ok(Some(updated))
                    }
                    Ok(_) => Ok(None),
                    Err(err) => Err(err),
                }
            } else if *phase == AgentDeletionPhase::Finalize {
                self.deletion_phase_finalize(&job).await.map(Some)
            } else {
                self.execute_deletion_phase(&agent_id, *phase, &mut job)
                    .await
                    .map(|_| None)
            };
            match result {
                Ok(finalized_job) => {
                    if let Some(finalized_job) = finalized_job {
                        job = finalized_job;
                    }
                    // Advance to next phase (fast-forwarding past Quiesce..=Archive
                    // if Fence just finished on an already-purged incarnation).
                    if *phase == AgentDeletionPhase::Fence {
                        if let Ok(
                            crate::runtime_db::agent_deletion_cleanup::DeletionPhaseRecoveryCheck::ResumeAtIndex { .. },
                        ) = crate::runtime_db::agent_deletion_cleanup::check_deletion_phase_recovery(
                            self.runtime_db(),
                            &agent_id,
                            AgentDeletionPhase::Quiesce,
                            job.mode,
                            false,
                        ) {
                            job.phase = AgentDeletionPhase::Index;
                            job.updated_at = Utc::now();
                            self.runtime_db().agent_deletions().update(&job)?;
                            continue;
                        }
                    }
                    if let Some(next) = phase.next() {
                        job.phase = next;
                        job.updated_at = Utc::now();
                        self.runtime_db().agent_deletions().update(&job)?;
                    }
                }
                Err(err) => {
                    if err.downcast_ref::<DeletionMetadataPending>().is_some() {
                        // Requeue only this exact Running checkpoint. Finalize
                        // may already have ACKed Completed; never overwrite it or
                        // treat a job read as an identity mutation receipt.
                        let now = Utc::now();
                        if job.attempts >= DELETION_MAX_ATTEMPTS {
                            // The metadata-pending requeue path bypasses the
                            // settle budget; park the exhausted checkpoint for
                            // operator attention instead of rescheduling it
                            // forever (#4711).
                            let parked = self
                                .runtime_db()
                                .agent_deletions()
                                .park_metadata_pending_exhausted(
                                    &job,
                                    &deletion_failure_message(&err),
                                    now,
                                );
                            match parked {
                                Ok(true) => {
                                    warn!(
                                        agent_id = %agent_id,
                                        deletion_id = %job.deletion_id,
                                        attempts = job.attempts,
                                        "deletion metadata checkpoint exhausted its retry budget; parked for operator attention"
                                    );
                                    if let Ok(Some(identity)) =
                                        self.agent_identity_record(&agent_id)
                                    {
                                        self.refresh_agent_list_identity(&identity);
                                    }
                                }
                                Ok(false) => warn!(
                                    agent_id = %agent_id,
                                    deletion_id = %job.deletion_id,
                                    "deletion metadata checkpoint advanced before budget park; leaving persisted state untouched"
                                ),
                                Err(park_error) => {
                                    return Err(err.context(format!(
                                        "could not park exhausted pending deletion metadata checkpoint: {park_error:#}"
                                    )));
                                }
                            }
                            return Err(err);
                        }
                        let deadline =
                            now + chrono::Duration::from_std(deletion_retry_delay(&job))?;
                        if let Err(checkpoint_error) = self
                            .runtime_db()
                            .agent_deletions()
                            .requeue_metadata_pending(
                                &job,
                                &deletion_failure_message(&err),
                                now,
                                deadline,
                            )
                        {
                            return Err(err.context(format!(
                                "could not requeue pending deletion metadata checkpoint: {checkpoint_error:#}"
                            )));
                        }
                        return Err(err);
                    }
                    let error_msg = deletion_failure_message(&err);
                    warn!(
                        agent_id = %agent_id,
                        phase = ?phase,
                        error = %error_msg,
                        "deletion phase failed"
                    );
                    let now = Utc::now();
                    if *phase == AgentDeletionPhase::Workspace
                        && (crate::types::deletion_failure::is_ownership_unresolved(&err)
                            || crate::types::deletion_failure::workspace_conflict_diagnostic(&err)
                                .is_some())
                    {
                        job.invalidate_unconsumed_conflict_resolutions(now);
                        if let Some(receipt) = &mut job.workspace_reverify {
                            if receipt.consumed_at.is_none() && receipt.invalidated_at.is_none() {
                                receipt.invalidated_at = Some(now);
                            }
                        }
                        if let Some(receipt) = &mut job.policy_migration {
                            if receipt.consumed_at.is_none() && receipt.invalidated_at.is_none() {
                                receipt.invalidated_at = Some(now);
                            }
                        }
                    }
                    let residue_retained = self.observed_quarantine_residue_retained(&job);
                    let private_history_cleanup_started = self.runtime_db().transaction(|tx| {
                        crate::runtime_db::agent_deletion_cleanup::private_history_cleanup_started_tx(
                            tx, &agent_id,
                        )
                    })?;
                    settle_deletion_failure(
                        &mut job,
                        &err,
                        error_msg,
                        now,
                        residue_retained,
                        private_history_cleanup_started,
                    )?;
                    self.runtime_db().agent_deletions().update(&job)?;
                    if job.status == AgentDeletionStatus::NeedsAttention || job.status.is_terminal()
                    {
                        if let Ok(Some(identity)) = self.agent_identity_record(&agent_id) {
                            self.refresh_agent_list_identity(&identity);
                        }
                    }
                    return Err(anyhow!(
                        "deletion job for {agent_id} failed at phase {phase:?}: {err}"
                    ));
                }
            }
        }

        // All phases completed.
        if job.status != AgentDeletionStatus::Completed {
            let now = Utc::now();
            job.status = AgentDeletionStatus::Completed;
            job.next_attempt_at = None;
            job.completed_at = Some(now);
            job.updated_at = now;
            self.runtime_db().agent_deletions().update(&job)?;
        }

        info!(
            agent_id = %agent_id,
            deletion_id = %job.deletion_id,
            "deletion job completed"
        );
        Ok(())
    }

    async fn execute_deletion_phase(
        &self,
        agent_id: &str,
        phase: AgentDeletionPhase,
        job: &mut AgentDeletionJob,
    ) -> Result<()> {
        let policy = AgentDeletionPolicy::from(job.mode);
        match phase {
            AgentDeletionPhase::Fence => {
                if let Some(audit) = &job.force_delete_audit {
                    if !audit.command_leases.is_empty() {
                        self.verify_deletion_command_exit(audit, &mut job.execution_blockers)?;
                    }
                }
                self.deletion_phase_fence(agent_id, policy).await
            }
            AgentDeletionPhase::Quiesce => self.deletion_phase_quiesce(agent_id, job, policy).await,
            AgentDeletionPhase::Ingress => self.deletion_phase_ingress(agent_id, job).await,
            AgentDeletionPhase::Scheduler => self.deletion_phase_scheduler(agent_id).await,
            AgentDeletionPhase::Workspace => {
                unreachable!("workspace uses the handoff-aware path")
            }
            AgentDeletionPhase::Archive => self.deletion_phase_archive(agent_id, job).await,
            AgentDeletionPhase::Index => self.deletion_phase_index(agent_id).await,
            AgentDeletionPhase::Home => self.deletion_phase_home(job, policy).await,
            AgentDeletionPhase::Finalize => {
                unreachable!("finalize uses the atomic repository path")
            }
        }
    }

    fn verify_deletion_command_exit(
        &self,
        audit: &crate::types::AgentForceDeleteAudit,
        blockers: &mut Vec<crate::types::ForceDeleteExecutionBlocker>,
    ) -> Result<()> {
        blockers.clear();
        let mut retained = self
            .inner
            .deletion_commands
            .lock()
            .expect("deletion commands poisoned");
        self.runtime_db().transaction(|tx| {
            for (task, lease) in &audit.command_leases {
                let receipt_id = format!("command_exit:{}:{lease}", audit.deletion_id);
                if tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM audit_events WHERE agent_id IS NULL
                     AND kind='agent_deletion_command_exited' AND audit_event_id=?1)",
                    [&receipt_id],
                    |r| r.get::<_, bool>(0),
                )? {
                    continue;
                }
                let blocker = match retained.get(lease) {
                    None => Some(("unknown_execution", "original monitor unavailable")),
                    Some(command) if !command.exited(&audit.target_agent_id, audit.target_incarnation, task) =>
                        Some(("live_execution", "waiting for original command monitor and process group exit")),
                    Some(_) => None,
                };
                if let Some((kind, message)) = blocker {
                    blockers.push(crate::types::ForceDeleteExecutionBlocker {
                        agent_id: audit.target_agent_id.clone(),
                        incarnation: audit.target_incarnation,
                        task_id: Some(task.clone()),
                        task_status: None,
                        turn_id: None,
                        run_id: None,
                        attempt_id: None,
                        kind: kind.into(),
                        message: message.into(),
                        recovery_steps: vec!["Verify exit of the original command and process group before retrying.".into()],
                    });
                    anyhow::bail!("{kind}: {message}");
                }
                let mut event = crate::types::AuditEvent::legacy("agent_deletion_command_exited", serde_json::json!({
                    "agent_id":audit.target_agent_id,"incarnation":audit.target_incarnation,
                    "deletion_id":audit.deletion_id,"task_id":task,"lease_id":lease
                }));
                event.id = receipt_id;
                crate::runtime_db::evidence::append_audit_event_tx(tx, None, &event)?;
            }
            Ok(())
        })?;
        for lease in audit.command_leases.values() {
            if let Some(command) = retained.get(lease) {
                command.hand_off_to_deletion()?;
                retained.remove(lease);
            }
        }
        Ok(())
    }

    /// Wait for the deletion admission's identity publication before draining
    /// the runtime. The coordinator can see the committed job before its ACK.
    async fn deletion_phase_fence(
        &self,
        agent_id: &str,
        policy: AgentDeletionPolicy,
    ) -> Result<()> {
        let scope = self
            .agent_identity_record(agent_id)?
            .ok_or_else(|| anyhow!("agent {agent_id} identity not found"))?;
        let reservations = self
            .reserve_mutation_scopes(&[(scope.agent_id, scope.incarnation)])
            .await
            .map_err(deletion_reconciliation_error)?;
        let identity = self
            .agent_identity_record(agent_id)?
            .ok_or_else(|| anyhow!("agent {agent_id} identity not found"))?;
        anyhow::ensure!(
            identity.incarnation == scope.incarnation,
            "deletion target identity incarnation changed"
        );
        if identity.status != AgentRegistryStatus::Deleting {
            return Err(anyhow!(
                "agent {agent_id} identity is {:?}, expected Deleting",
                identity.status
            ));
        }
        // The runtime drain can require the same reservation to finish.
        drop(reservations);
        if policy == AgentDeletionPolicy::PreserveProtectedResources {
            self.finish_idle_runtime_exit(agent_id, None).await
        } else {
            // Later cleanup has identity-fenced, unloaded job authority. A failed
            // drain must not advance into those phases while a commit is unresolved.
            self.drain_retired_runtime(agent_id, identity.incarnation)
                .await
        }
    }

    /// Quiesce: terminalize active tasks, cancel wait conditions and timers.
    /// If cascade_supervised_children is set, drive attached supervised
    /// children through deletion first.
    async fn deletion_phase_quiesce(
        &self,
        agent_id: &str,
        job: &AgentDeletionJob,
        policy: AgentDeletionPolicy,
    ) -> Result<()> {
        if policy == AgentDeletionPolicy::PreserveProtectedResources {
            self.runtime_db().transaction(|tx| {
                if let Some(blocker) =
                    crate::runtime_db::reclamation::parent_cleanup_blocker_tx(tx, agent_id)?
                {
                    let is_unknown_state = blocker == "unknown_runtime_state";
                    let err = anyhow!("agent_cleanup_blocked: {blocker}");
                    if is_unknown_state {
                        return Err(mark_ownership_unresolved(err));
                    }
                    return Err(err);
                }
                Ok(())
            })?;
        }
        // Retention timers and pending wakes cannot outlive either policy.
        self.cancel_deletion_timers(agent_id, job, Utc::now())
            .await?;
        // Cascade attached supervised children first.
        if job.cascade_supervised_children {
            self.cascade_supervised_children_deletion(agent_id, job)
                .await?;
        }

        let now = Utc::now();

        // Safe cleanup must not enter the destructive per-Task cancellation path.
        let tasks_count = match policy {
            AgentDeletionPolicy::PreserveProtectedResources => 0,
            AgentDeletionPolicy::DeleteAgentData => {
                self.terminalize_deletion_tasks(agent_id, job, now).await?
            }
        };
        if tasks_count > 0 {
            debug!(agent_id, count = tasks_count, "terminalized active tasks");
        }

        // Settlement cancels active and triggered waits atomically with its proof.
        let waits_count = self
            .runtime_db()
            .wait_conditions()
            .unresolved_for_agent(agent_id)?
            .len();

        let identity = self
            .agent_identity_record(agent_id)?
            .ok_or_else(|| anyhow!("deletion identity not found"))?;
        crate::runtime_db::agent_deletion_cleanup::settle_execution(
            self.runtime_db(),
            agent_id,
            identity.incarnation,
            now,
        )?;

        // Attribute deletion control-plane quiescence audit to host scope
        // (`agent_id = None`) so the deletion pipeline itself never appends new
        // private per-agent `audit_events` rows.
        let _ = self.runtime_db().audit_events().append(
            None,
            &AuditEvent::legacy(
                "deletion_quiesce",
                serde_json::json!({
                    "agent_id": agent_id,
                    "tasks_cancelled": tasks_count,
                    "waits_cancelled": waits_count,
                    "execution_settled": true,
                }),
            ),
        );

        Ok(())
    }

    /// Ingress: revoke all active external triggers for the agent.
    async fn deletion_phase_ingress(&self, agent_id: &str, job: &AgentDeletionJob) -> Result<()> {
        let revoked_count = self
            .revoke_deletion_triggers(agent_id, job, Utc::now())
            .await?;
        if revoked_count > 0 {
            debug!(agent_id, count = revoked_count, "revoked external triggers");
        }
        Ok(())
    }

    /// Scheduler: terminalize durable work that could participate in future
    /// scheduler promotion or dispatch.
    async fn deletion_phase_scheduler(&self, agent_id: &str) -> Result<()> {
        let storage = self.agent_storage(&self.config().default_agent_id)?;
        let terminalizing_work_items = self
            .runtime_db()
            .work_items()
            .latest_for_agent(agent_id, usize::MAX)?
            .into_iter()
            .filter(|work_item| work_item.state != WorkItemState::Completed)
            .collect::<Vec<_>>();
        let now = Utc::now();
        for existing in &terminalizing_work_items {
            let completing = if existing.state == WorkItemState::Open {
                let mut completing = existing.clone();
                completing.revision = existing.revision.saturating_add(1);
                completing.state = WorkItemState::Completing;
                completing.blocked_by = None;
                completing.parked_at = None;
                completing.recheck_at = None;
                completing.recheck_consumed_at = None;
                completing.completion_intent = Some(WorkItemCompletionIntent {
                    work_item_id: existing.id.clone(),
                    source_activation_id: None,
                    source_message_id: None,
                    source_turn_id: None,
                    expected_work_revision: existing.revision,
                    report_requirement: CompletionReportRequirement::Required,
                    report_state: CompletionReportState::Pending,
                    result_brief_id: None,
                    created_at: now,
                    updated_at: now,
                });
                completing.updated_at = now;
                self.commit_deletion_work_item_transition(
                    &crate::runtime_db::transitions::WorkItemTransitionCommand {
                        agent_id: agent_id.to_string(),
                        mutation: crate::runtime_db::transitions::WorkItemMutation::Update {
                            record: completing.clone(),
                            expected_revision: existing.revision,
                        },
                        agent_state: None,
                        brief_evidence: Vec::new(),
                        audit_events: vec![AuditEvent::legacy(
                            "work_item_completion_intent_recorded_for_agent_deletion",
                            serde_json::json!({
                                "agent_id": agent_id,
                                "work_item_id": completing.id,
                                "revision": completing.revision,
                                "reason": "agent_deleted",
                            }),
                        )],
                        index_changes: storage.index_changes_for_work_item(&completing)?,
                        notify_scheduler: true,
                        fault: None,
                    },
                )?;
                completing
            } else {
                existing.clone()
            };
            let mut completion_intent = completing.completion_intent.clone().ok_or_else(|| {
                anyhow!(
                    "completing work item {} is missing completion intent",
                    completing.id
                )
            })?;
            let mut brief = BriefRecord::new(
                agent_id,
                BriefKind::Result,
                "Agent deleted before work completed",
                completion_intent.source_message_id.clone(),
                None,
            );
            brief.work_item_id = Some(completing.id.clone());
            brief.workspace_id = completing.workspace_id.clone();
            brief.turn_id = completion_intent.source_turn_id.clone();
            completion_intent.report_state = CompletionReportState::Bound;
            completion_intent.result_brief_id = Some(brief.id.clone());
            completion_intent.updated_at = now;
            let mut completed = completing.clone();
            completed.revision = completing.revision.saturating_add(1);
            completed.state = WorkItemState::Completed;
            completed.blocked_by = None;
            completed.parked_at = None;
            completed.recheck_at = None;
            completed.recheck_consumed_at = None;
            completed.result_brief_id = Some(brief.id.clone());
            completed.result_summary = Some("Agent deleted before work completed".into());
            completed.completion_intent = Some(completion_intent);
            completed.updated_at = now;
            self.commit_deletion_work_item_transition(
                &crate::runtime_db::transitions::WorkItemTransitionCommand {
                    agent_id: agent_id.to_string(),
                    mutation: crate::runtime_db::transitions::WorkItemMutation::Update {
                        record: completed.clone(),
                        expected_revision: completing.revision,
                    },
                    agent_state: None,
                    brief_evidence: vec![brief],
                    audit_events: vec![AuditEvent::legacy(
                        "work_item_completed_for_agent_deletion",
                        serde_json::json!({
                            "agent_id": agent_id,
                            "work_item_id": completed.id,
                            "revision": completed.revision,
                            "reason": "agent_deleted",
                        }),
                    )],
                    index_changes: storage.index_changes_for_work_item(&completed)?,
                    notify_scheduler: true,
                    fault: None,
                },
            )?;
        }
        if terminalizing_work_items.is_empty() {
            let command = self.deletion_focus_transition(agent_id)?;
            self.runtime_db()
                .transitions()
                .commit_agent_deletion_work_item(&command)?;
        }
        debug!(
            agent_id,
            work_items_completed = terminalizing_work_items.len(),
            "scheduler phase terminalized incomplete work items"
        );
        Ok(())
    }

    fn deletion_focus_transition(
        &self,
        agent_id: &str,
    ) -> Result<crate::runtime_db::transitions::WorkItemFocusTransitionCommand> {
        use crate::runtime_db::transitions::{AgentStateMutation, WorkItemFocusTransitionCommand};
        let expected = self.runtime_db().agent_states().latest(agent_id)?;
        let mut state = expected
            .clone()
            .unwrap_or_else(|| AgentState::new(agent_id));
        state.status = AgentStatus::Stopped;
        state.pending = 0;
        state.sleeping_until = None;
        state.pending_wake_hint = None;
        state.inbox_wake = None;
        state.current_work_item_id = None;
        state.current_turn_work_item_id = None;
        state.current_execution_binding = None;
        state.current_run_id = None;
        state.current_turn_id = None;
        state.current_turn_operator_binding_id = None;
        state.current_turn_operator_reply_route_id = None;
        let active = self
            .runtime_db()
            .work_item_continuations()
            .active_for_agent(agent_id)?;
        let now = Utc::now();
        let continuations = active
            .iter()
            .cloned()
            .map(|mut frame| {
                frame.state = WorkItemContinuationState::Cancelled;
                frame.updated_at = now;
                frame.cancelled_at = Some(now);
                frame.resolution_reason = Some("agent_deleted".into());
                frame
            })
            .collect();
        Ok(WorkItemFocusTransitionCommand {
            agent_id: agent_id.into(),
            work_items: Vec::new(),
            wait_conditions: Vec::new(),
            active_continuation_expectations: Some(active.clone()),
            continuation_expectations: active,
            continuations,
            agent_state: AgentStateMutation {
                expected: expected.map(Box::new),
                record: Box::new(state),
            },
            brief_evidence: Vec::new(),
            audit_events: Vec::new(),
            index_changes: Vec::new(),
            notify_scheduler: true,
            fault: None,
        })
    }

    fn commit_deletion_work_item_transition(
        &self,
        work_item: &crate::runtime_db::transitions::WorkItemTransitionCommand,
    ) -> Result<()> {
        let mut command = self.deletion_focus_transition(&work_item.agent_id)?;
        command.work_items.push(work_item.mutation.clone());
        command.brief_evidence = work_item.brief_evidence.clone();
        command.audit_events = work_item.audit_events.clone();
        command.index_changes = work_item.index_changes.clone();
        self.runtime_db()
            .transitions()
            .commit_agent_deletion_work_item(&command)?;
        Ok(())
    }

    /// Managed worktree roots still relatable to the agent (#4770 rule 5):
    /// worktree metadata names the agent as registrant or authorized user, or
    /// the agent currently holds an occupancy on the root. The relatable set
    /// must be captured before this job releases the target's occupancies.
    fn agent_relatable_worktree_roots(
        &self,
        agent_id: &str,
        job: Option<&AgentDeletionJob>,
    ) -> Result<Vec<ExecutionRootEntry>> {
        let roots = self.runtime_db().execution_root_entries().latest_all()?;
        let occupancies = self.runtime_db().workspace_occupancies().latest_all()?;
        Ok(Self::relatable_worktree_roots(
            agent_id,
            job,
            roots,
            &occupancies,
        ))
    }

    pub(crate) fn relatable_worktree_roots(
        agent_id: &str,
        job: Option<&AgentDeletionJob>,
        roots: Vec<ExecutionRootEntry>,
        occupancies: &[crate::types::WorkspaceOccupancyRecord],
    ) -> Vec<ExecutionRootEntry> {
        let occupied: std::collections::HashSet<&str> = occupancies
            .iter()
            .filter(|occupancy| {
                // Workspace releases the entire set before processing the
                // first root. Keep the remaining associations across stops.
                occupancy.holder_agent_id == agent_id
                    && occupancy
                        .released_at
                        .is_none_or(|released| job.is_some_and(|job| released >= job.created_at))
            })
            .map(|occupancy| occupancy.execution_root_id.as_str())
            .collect();
        roots
            .into_iter()
            .filter(|root| {
                root.removed_at.is_none()
                    && root.root_kind == WorkspaceProjectionKind::GitWorktreeRoot
                    && (root.worktree.as_ref().is_some_and(|worktree| {
                        worktree.registered_by_agent_id.as_deref() == Some(agent_id)
                            || worktree
                                .authorized_agent_ids
                                .iter()
                                .any(|id| id == agent_id)
                    }) || occupied.contains(root.execution_root_id.as_str()))
            })
            .collect()
    }

    /// Reject a reclaim while another live holder occupies the execution root
    /// (#4770 rule 3). The target's own occupancy is expected here: it is
    /// released in the workspace phase before reclamation runs.
    fn ensure_no_foreign_worktree_occupancy(
        &self,
        agent_id: &str,
        execution_root_id: &str,
    ) -> Result<()> {
        let foreign = self
            .runtime_db()
            .workspace_occupancies()
            .latest_all()?
            .into_iter()
            .any(|occupancy| {
                occupancy.execution_root_id == execution_root_id
                    && occupancy.released_at.is_none()
                    && occupancy.holder_agent_id != agent_id
            });
        if foreign {
            return Err(mark_ownership_unresolved(anyhow!(
                "agent_cleanup_blocked: execution root {} still has active occupancy held by \
                 another agent; the worktree is in use and cannot be reclaimed",
                execution_root_id
            )));
        }
        Ok(())
    }

    /// Validate or reclaim one relatable managed worktree root. Preflight
    /// (no job) validates ownership, cleanliness, and lock state. Reclamation
    /// holds the cleanup lease while detaching the fenced target's projection
    /// and running the verified, non-forced removal protocol.
    async fn process_relatable_worktree(
        &self,
        agent_id: &str,
        root: ExecutionRootEntry,
        job: Option<&AgentDeletionJob>,
    ) -> Result<()> {
        use crate::runtime::worktree_evidence;
        let Some(worktree) = root.worktree.clone() else {
            // Relatable but unidentified legacy root: reject the
            // destructive action with read-only verification guidance
            // instead of silently skipping it (#4770 rule 5).
            return Err(mark_ownership_unresolved(anyhow!(
                "agent_cleanup_blocked: worktree_identity_missing: {} ({}) has no durable \
                     identity registration; verify ownership read-only via workspace registration \
                     and `git worktree list`; ownership is not inferred from task names, paths, \
                     or the git list",
                root.execution_root_id,
                root.filesystem_path.display()
            )));
        };
        if worktree.registered_by_agent_id.as_deref() != Some(agent_id)
            || worktree.provenance != WorktreeProvenance::RuntimeCreated
        {
            return Err(mark_ownership_unresolved(anyhow!(
                "agent_cleanup_blocked: foreign_or_unowned_worktree: {} ({})",
                root.execution_root_id,
                root.filesystem_path.display()
            )));
        }
        if worktree
            .authorized_agent_ids
            .iter()
            .any(|id| id != agent_id)
        {
            return Err(mark_ownership_unresolved(anyhow!(
                "agent_cleanup_blocked: shared_worktree"
            )));
        }
        let workspace = self
            .runtime_db()
            .workspace_entries()
            .latest_all()?
            .into_iter()
            .find(|workspace| workspace.workspace_id == root.workspace_id)
            .ok_or_else(|| {
                mark_ownership_unresolved(anyhow!("registered workspace is unavailable"))
            })?;
        if worktree_evidence::path_is_absent(&root).map_err(mark_ownership_unresolved)? {
            // Agent deletion may resume its pending intent, but is not a
            // general-purpose registry cleanup entry point.
            if worktree.removal_intent.is_none() {
                if let Some(job) = job {
                    let incarnation = self
                        .agent_identity_record(agent_id)
                        .ok()
                        .flatten()
                        .map(|identity| identity.incarnation)
                        .unwrap_or(job.expected_identity_revision);
                    let diagnostic = crate::runtime_db::agent_deletion_cleanup::conflict_resolution::build_unversioned_missing_worktree_diagnostic(
                        agent_id,
                        incarnation,
                        &job.deletion_id,
                        &workspace,
                        &root,
                        false,
                    );
                    return Err(crate::types::deletion_failure::mark_workspace_conflict(
                        format!(
                            "missing worktree without a verified removal intent; review its registration by ID (workspace {}, root {})",
                            workspace.workspace_id, root.execution_root_id
                        ),
                        diagnostic,
                    ));
                }
                return Err(mark_ownership_unresolved(anyhow!(
                    "missing worktree without a verified removal intent; review its registration by ID (workspace {}, root {})",
                    workspace.workspace_id,
                    root.execution_root_id
                )));
            }
            if let Some(job) = job {
                let _lease = self.acquire_workspace_cleanup_lease(&root.execution_root_id)?;
                crate::runtime_db::agent_deletion_cleanup::detach_workspace_projection(
                    self.runtime_db(),
                    job,
                    &root,
                )?;
                worktree_evidence::archive_absent(self.runtime_db(), &workspace, &root)?;
            } else {
                worktree_evidence::require_double_absent(&workspace, &root)
                    .map_err(mark_ownership_unresolved)?;
            }
            return Ok(());
        }
        // Another live holder must block before cleanliness is judged
        // (#4770 rule 3): an actively used worktree is not reclaimable
        // merely because it happens to be clean.
        self.ensure_no_foreign_worktree_occupancy(agent_id, &root.execution_root_id)?;
        worktree_evidence::verify_live_generation(&workspace, &root)
            .map_err(mark_ownership_unresolved)?;
        let reclaim = self.inspect_worktree_reclaim_state(&root).await?;
        if reclaim.dirty {
            return Err(mark_ownership_unresolved(anyhow!(
                "agent_cleanup_blocked: dirty_or_unknown_worktree"
            )));
        }
        if reclaim.locked {
            return Err(mark_ownership_unresolved(anyhow!(
                "agent_cleanup_blocked: worktree_locked"
            )));
        }
        let Some(job) = job else {
            return Ok(());
        };
        let _lease = self.acquire_workspace_cleanup_lease(&root.execution_root_id)?;
        let identity_matches = reclaim.git_identity.is_some_and(|identity| {
            identity.git_common_dir == worktree.git_common_dir
                && identity.git_dir == worktree.git_dir
                && identity.branch_ref == worktree.branch_ref
                && identity.detached == worktree.detached
        });
        if !identity_matches {
            return Err(mark_ownership_unresolved(anyhow!(
                "agent_cleanup_blocked: worktree_identity_mismatch: {} ({}) is not the \
                     registered worktree; verify read-only via workspace registration and \
                     `git worktree list`; a durable registration without captured Git identity \
                     cannot prove object identity",
                root.execution_root_id,
                root.filesystem_path.display()
            )));
        }
        crate::runtime_db::agent_deletion_cleanup::detach_workspace_projection(
            self.runtime_db(),
            job,
            &root,
        )?;
        let intent_root = worktree_evidence::prepare_physical_removal(
            self.runtime_db(),
            &workspace,
            &root,
            true,
        )?;
        let path = root.filesystem_path.clone();
        let anchor = workspace.workspace_anchor.clone();
        tokio::task::spawn_blocking(move || -> Result<()> {
            let removed = std::process::Command::new("git")
                .args(["worktree", "remove"])
                .arg(&path)
                .current_dir(anchor)
                .output()?;
            anyhow::ensure!(
                removed.status.success(),
                "git refused safe worktree removal: {}",
                String::from_utf8_lossy(&removed.stderr)
            );
            Ok(())
        })
        .await??;
        worktree_evidence::archive_absent(self.runtime_db(), &workspace, &intent_root)
    }

    /// Live Git state of a registered worktree needed for reclaim decisions.
    /// `git_identity` is `None` when the path is not a usable git worktree.
    async fn inspect_worktree_reclaim_state(
        &self,
        root: &ExecutionRootEntry,
    ) -> Result<WorktreeReclaimState> {
        let path = root.filesystem_path.clone();
        tokio::task::spawn_blocking(move || -> Result<WorktreeReclaimState> {
            let git = |args: &[&str]| -> std::io::Result<std::process::Output> {
                std::process::Command::new("git")
                    .args(args)
                    .current_dir(&path)
                    .output()
            };
            let status = git(&["status", "--porcelain", "--untracked-files=all"])?;
            let dirty = !(status.status.success() && status.stdout.is_empty());
            let list = git(&["worktree", "list", "--porcelain"])?;
            let record = if list.status.success() {
                crate::runtime::workspace_control::parse_git_worktree_records(
                    &String::from_utf8_lossy(&list.stdout),
                )?
                .into_iter()
                .find(|record| record.path == path)
            } else {
                None
            };
            let locked = record
                .as_ref()
                .is_some_and(|record| record.locked.is_some());
            let git_identity = match &record {
                Some(record) => {
                    let rev_parse = |args: &[&str]| -> Option<String> {
                        git(args)
                            .ok()
                            .filter(|output| output.status.success())
                            .and_then(|output| String::from_utf8(output.stdout).ok())
                            .map(|text| text.trim().to_owned())
                    };
                    let normalize = |text: String| -> Option<std::path::PathBuf> {
                        let path = if std::path::Path::new(&text).is_absolute() {
                            text.into()
                        } else {
                            path.join(text)
                        };
                        crate::system::workspace::normalize_path(&path).ok()
                    };
                    let git_dir = rev_parse(&["rev-parse", "--git-dir"]).and_then(normalize);
                    let git_common_dir =
                        rev_parse(&["rev-parse", "--git-common-dir"]).and_then(normalize);
                    Some(RegisteredWorktreeGitIdentity {
                        git_common_dir,
                        git_dir,
                        branch_ref: record.branch_ref.clone(),
                        detached: record.detached,
                    })
                }
                None => None,
            };
            Ok(WorktreeReclaimState {
                dirty,
                locked,
                git_identity,
            })
        })
        .await?
    }

    async fn deletion_phase_workspace(
        &self,
        job: &mut AgentDeletionJob,
        policy: AgentDeletionPolicy,
    ) -> Result<(
        Option<chrono::DateTime<Utc>>,
        Option<chrono::DateTime<Utc>>,
        Option<chrono::DateTime<Utc>>,
    )> {
        let agent_id = job.agent_id.clone();
        let live_executions = self.live_execution_observations();
        if let Some(identity) = self.agent_identity_record(&agent_id)? {
            crate::runtime_db::agent_deletion_cleanup::handoff::check_live_execution_exit_for_deletion(
                &live_executions,
                &agent_id,
                identity.incarnation,
                &job.deletion_id,
            )?;
        }
        if self.has_resource_policy(job)? {
            anyhow::ensure!(
                self.deletion_runtime_absent(&agent_id).await,
                "agent exit not confirmed"
            );
            match crate::runtime_db::agent_deletion_cleanup::handoff::transfer_with_live_executions(
                self.runtime_db(),
                job,
                &live_executions,
            )? {
                crate::runtime_db::agent_deletion_cleanup::handoff::HandoffOutcome::Completed {
                    foreign_workspace,
                    auto_isolated_resolutions,
                    conflict_resolution_consumed_at,
                    reverify_consumed_at,
                    policy_migration_consumed_at,
                } => {
                    for decision in auto_isolated_resolutions {
                        job.record_workspace_conflict_resolution(decision);
                    }
                    if foreign_workspace {
                        job.cleanup_deferred.push("foreign_workspace".into());
                    }
                    return Ok((
                        conflict_resolution_consumed_at,
                        reverify_consumed_at,
                        policy_migration_consumed_at,
                    ));
                }
                crate::runtime_db::agent_deletion_cleanup::handoff::HandoffOutcome::Unversioned => {
                    anyhow::bail!("missing deletion handoff");
                }
            }
        }
        let mut unversioned_reverify_consumed_at = None;
        if job.workspace_reverify.as_ref().is_some_and(|receipt| {
            receipt.consumed_at.is_none()
                && receipt.invalidated_at.is_none()
                && receipt.legacy_occupancy_ids.is_empty()
        }) {
            let consumed_at = self.consume_unversioned_workspace_reverify(job).await?;
            if let Some(receipt) = &mut job.workspace_reverify {
                receipt.consumed_at = Some(consumed_at);
            }
            unversioned_reverify_consumed_at = Some(consumed_at);
        }
        // Capture the relatable roots before releasing occupancies: the
        // occupancy association disappears once this job settles it (#4770
        // rule 5).
        let relatable = self.agent_relatable_worktree_roots(&agent_id, Some(job))?;
        let relatable_ids: std::collections::HashSet<String> = relatable
            .iter()
            .map(|root| root.execution_root_id.clone())
            .collect();
        // Release the target's verified self occupancies after the runtime
        // exit, then reclaim (#4770 rule 3). The destructive policy keeps the
        // historical release of every self occupancy.
        let all_occupancies = self.runtime_db().workspace_occupancies().latest_all()?;
        let now = Utc::now();
        let mut released_count = 0;
        for mut occupancy in all_occupancies {
            if occupancy.holder_agent_id == agent_id && occupancy.released_at.is_none() {
                if policy == AgentDeletionPolicy::DeleteAgentData
                    || relatable_ids.contains(&occupancy.execution_root_id)
                {
                    occupancy.released_at = Some(now);
                    self.runtime_db()
                        .workspace_occupancies()
                        .upsert(&occupancy)?;
                    released_count += 1;
                }
            }
        }
        if released_count > 0 {
            debug!(
                agent_id,
                count = released_count,
                "released workspace occupancies"
            );
        }

        for root in relatable {
            match self
                .process_relatable_worktree(&agent_id, root.clone(), Some(job))
                .await
            {
                Ok(()) => {}
                // Only explicit `--force` deletion auto-retains unresolved worktrees;
                // non-force `CleanupRepair` must still park for operator resolution (#5388).
                Err(err)
                    if job.force_delete_audit.is_some()
                        && (crate::types::deletion_failure::is_ownership_unresolved(&err)
                            || crate::types::deletion_failure::workspace_conflict_diagnostic(
                                &err,
                            )
                            .is_some()) =>
                {
                    let _ = crate::runtime_db::agent_deletion_cleanup::detach_workspace_projection(
                        self.runtime_db(),
                        job,
                        &root,
                    );
                    if !job
                        .cleanup_deferred
                        .iter()
                        .any(|r| r == "worktree_retained")
                    {
                        job.cleanup_deferred.push("worktree_retained".into());
                    }
                    let _ = self.runtime_db().transaction(|tx| {
                        crate::runtime_db::evidence::append_audit_event_tx(
                            tx,
                            None,
                            &AuditEvent::legacy(
                                "agent_deletion_worktree_retained",
                                serde_json::json!({
                                    "deletion_id": job.deletion_id,
                                    "agent_id": agent_id,
                                    "execution_root_id": root.execution_root_id,
                                    "reason": err.to_string(),
                                }),
                            ),
                        )?;
                        Ok(())
                    });
                }
                Err(err) => return Err(err),
            }
        }
        Ok((None, unversioned_reverify_consumed_at, None))
    }

    async fn deletion_phase_archive(
        &self,
        agent_id: &str,
        job: &mut AgentDeletionJob,
    ) -> Result<()> {
        let Some(destination) = &job.archive_path else {
            return Ok(());
        };
        anyhow::ensure!(
            destination
                == &self
                    .config()
                    .data_dir
                    .join("archives")
                    .join(format!("{}.tar.gz", job.deletion_id)),
            "agent_archive_destination_mismatch"
        );
        let identity = self
            .agent_identity_record(agent_id)?
            .ok_or_else(|| anyhow!("archive identity not found"))?;
        anyhow::ensure!(
            identity.status != AgentRegistryStatus::Active,
            "agent_archive_requires_deletion_fence"
        );
        let binding = archive::ArchiveBinding {
            agent_id: agent_id.into(),
            incarnation: identity.incarnation,
            deletion_id: job.deletion_id.clone(),
        };
        let destination = destination.clone();
        let home = self.agent_data_dir(agent_id);
        let db = self.runtime_db().clone();
        let _home_guard = self.inner.agent_home_cleanup_lock.lock().await;
        // Never traverse an unsafe home, including for a read-only archive.
        if job.force_delete_audit.is_some()
            && ensure_agent_home_deletion_safe(
                &home,
                &self.config().data_dir.join("agents"),
                AgentDeletionPolicy::DeleteAgentData,
            )
            .is_err()
        {
            job.cleanup_deferred.push("unsafe_home".into());
            job.archive_path = None;
            return Ok(());
        }
        tokio::task::spawn_blocking(move || {
            let history = crate::runtime_db::agent_deletion_cleanup::export_private_history(
                &db,
                &binding.agent_id,
                binding.incarnation,
            )?;
            let excluded =
                crate::runtime_db::turn_content_deletion::pending_artifact_archive_exclusions(
                    &db,
                    &binding.agent_id,
                )?;
            archive::write_archive(&destination, &home, binding, &history, &excluded)
        })
        .await??;
        Ok(())
    }

    /// Index: clear private history only after any requested archive is sealed.
    async fn deletion_phase_index(&self, agent_id: &str) -> Result<()> {
        let host = self.clone();
        let target_agent = agent_id.to_string();
        tokio::task::spawn_blocking(move || -> Result<()> {
            host.runtime_db()
                .runtime_index_outbox()
                .delete_all_for_agent(&target_agent)?;
            // The memory index is a shared SQLite database. Remove all rows
            // belonging to this agent.
            let storage = host.agent_storage(&host.config().default_agent_id)?;
            crate::memory::index::delete_agent_memory_index_projection(
                &storage.shared_indexes_dir(),
                &target_agent,
            )?;
            let identity = host
                .agent_identity_record(&target_agent)?
                .ok_or_else(|| anyhow!("deletion identity not found"))?;
            crate::runtime_db::agent_deletion_cleanup::purge_private_history(
                host.runtime_db(),
                &target_agent,
                identity.incarnation,
                Utc::now(),
            )
        })
        .await??;
        // Stop live MCP subscription workers for this agent before clearing
        // its inbox ledger so no worker or stdio child outlives the identity.
        self.cancel_agent_mcp_subscriptions(agent_id).await;
        // The inbox ledger is a separate database; clear this agent's rows so
        // webhook tokens and queued entries cannot outlive the identity.
        let purge_agent = agent_id.to_string();
        self.with_inbox(move |store| store.purge_agent(&purge_agent))
            .await?;
        debug!(agent_id, "removed agent from memory index");
        Ok(())
    }

    fn has_resource_policy(&self, job: &AgentDeletionJob) -> Result<bool> {
        self.runtime_db().with_read(|db| {
            Ok(db.query_row(
                "SELECT EXISTS(SELECT 1 FROM deletion_handoffs WHERE deletion_id=?1)",
                [&job.deletion_id],
                |r| r.get(0),
            )?)
        })
    }

    /// Home: rename agent home to trash then delete.
    async fn deletion_phase_home(
        &self,
        job: &mut AgentDeletionJob,
        policy: AgentDeletionPolicy,
    ) -> Result<()> {
        let agent_id = job.agent_id.as_str();
        let _home_guard = self.inner.agent_home_cleanup_lock.lock().await;
        let data_dir = self.agent_data_dir(agent_id);
        // Refuse to delete anything that is not a runtime-managed directory:
        // symlinked homes or paths resolving outside the agents root fail the
        // job instead of removing unintended files.
        let agents_root = self.config().data_dir.join("agents");
        // Rename to a trash name first to avoid partial-state visibility.
        if job.force_delete_audit.is_some() || job.mode == AgentDeletionMode::CleanupRepair {
            if job
                .cleanup_deferred
                .iter()
                .any(|reason| reason == "unsafe_home" || reason == "linked_checkout")
            {
                return Ok(());
            }
            if let Err(err) = ensure_agent_home_deletion_safe(
                &data_dir,
                &agents_root,
                AgentDeletionPolicy::PreserveProtectedResources,
            ) {
                let reason = if err.is::<UnregisteredHomeArtifact>() {
                    "protected_artifact"
                } else {
                    "unsafe_home"
                };
                if !job.cleanup_deferred.iter().any(|r| r == reason) {
                    job.cleanup_deferred.push(reason.into());
                }
                return Ok(());
            }
            let has_registered_linked_checkout = self
                .runtime_db()
                .execution_root_entries()
                .latest_all_file_roots()?
                .into_iter()
                .any(|root| {
                    !root.removed
                        && root.kind == WorkspaceProjectionKind::GitWorktreeRoot
                        && root.filesystem_path.starts_with(&data_dir)
                });
            let has_unregistered_linked_checkout = agent_home_present(&data_dir)?
                && (ensure_deletable_agent_home(&data_dir, &agents_root).is_err()
                    || ensure_no_linked_checkout(&data_dir).is_err());
            if has_registered_linked_checkout || has_unregistered_linked_checkout {
                if !job.cleanup_deferred.iter().any(|r| r == "linked_checkout") {
                    job.cleanup_deferred.push("linked_checkout".into());
                }
                let _ = self.runtime_db().transaction(|tx| {
                    crate::runtime_db::evidence::append_audit_event_tx(
                        tx,
                        None,
                        &AuditEvent::legacy(
                            "agent_deletion_home_retained",
                            serde_json::json!({
                                "deletion_id": job.deletion_id,
                                "agent_id": agent_id,
                                "reason": "linked_checkout",
                            }),
                        ),
                    )?;
                    Ok(())
                });
                return Ok(());
            }
        }
        let trash_dir = self.resolve_agent_home_trash_dir(agent_id, policy)?;
        if self.has_resource_policy(job)? {
            for root in self
                .runtime_db()
                .execution_root_entries()
                .latest_all_file_roots()?
            {
                if !root.removed
                    && root.kind == WorkspaceProjectionKind::GitWorktreeRoot
                    && (root.filesystem_path.starts_with(&data_dir)
                        || root.filesystem_path.starts_with(&trash_dir))
                {
                    return Err(mark_ownership_unresolved(anyhow!(
                        "agent home contains a registered linked checkout"
                    )));
                }
            }
            for home in [&data_dir, &trash_dir] {
                if agent_home_present(home)? {
                    ensure_deletable_agent_home(home, &agents_root)?;
                    ensure_no_linked_checkout(home)?;
                }
            }
        }
        if !agent_home_present(&data_dir)? {
            // The home is already gone, but a previous attempt may have
            // renamed it to trash and failed before removing the trash.
            // Finish removing the leftover trash so a retry cannot complete
            // the job while silently leaking the directory.
            if agent_home_present(&trash_dir)? {
                ensure_agent_home_deletion_safe(&trash_dir, &agents_root, policy)?;
                self.ensure_trash_dir_unclaimed(&trash_dir, agent_id)?;
                info!(agent_id, trash = %trash_dir.display(), "removing leftover agent home trash");
                std::fs::remove_dir_all(&trash_dir).with_context(|| {
                    format!("removing agent home trash {}", trash_dir.display())
                })?;
            }
            return Ok(());
        }
        ensure_agent_home_deletion_safe(&data_dir, &agents_root, policy)?;
        if agent_home_present(&trash_dir)? {
            // Previous attempt left trash; remove it.
            self.ensure_trash_dir_unclaimed(&trash_dir, agent_id)?;
            ensure_agent_home_deletion_safe(&trash_dir, &agents_root, policy)?;
            std::fs::remove_dir_all(&trash_dir).with_context(|| {
                format!("removing leftover trash directory {}", trash_dir.display())
            })?;
        }
        std::fs::rename(&data_dir, &trash_dir).with_context(|| {
            format!(
                "renaming agent home {} to trash {}",
                data_dir.display(),
                trash_dir.display()
            )
        })?;
        std::fs::remove_dir_all(&trash_dir)
            .with_context(|| format!("removing agent home trash {}", trash_dir.display()))?;
        info!(agent_id, "removed agent home directory");
        Ok(())
    }

    /// Full IDs own distinct trash names. Recover a legacy extension-replaced
    /// name only when no other registered identity can own that alias.
    fn resolve_agent_home_trash_dir(
        &self,
        agent_id: &str,
        policy: AgentDeletionPolicy,
    ) -> Result<std::path::PathBuf> {
        let agents_root = self.config().data_dir.join("agents");
        let home = self.agent_data_dir(agent_id);
        let trash = agents_root.join(format!("{agent_id}.deleting_trash"));
        self.ensure_trash_dir_unclaimed(&trash, agent_id)?;
        let legacy = home.with_extension("deleting_trash");
        if legacy == trash || !agent_home_present(&legacy)? {
            return Ok(trash);
        }
        self.ensure_trash_dir_unclaimed(&legacy, agent_id)?;
        anyhow::ensure!(
            !self
                .runtime_db()
                .agent_identities()
                .latest_all()?
                .iter()
                .any(|identity| identity.agent_id != agent_id
                    && self
                        .agent_data_dir(&identity.agent_id)
                        .with_extension("deleting_trash")
                        == legacy),
            "ambiguous legacy agent home trash {}; refusing deletion",
            legacy.display()
        );
        anyhow::ensure!(
            !agent_home_present(&trash)?,
            "both legacy and current agent home trash exist; resolve before deletion"
        );
        ensure_agent_home_deletion_safe(&legacy, &agents_root, policy)?;
        std::fs::rename(&legacy, &trash)
            .with_context(|| format!("migrating legacy agent home trash {}", legacy.display()))?;
        Ok(trash)
    }

    /// Refuse another identity's home or either version of its trash path.
    fn ensure_trash_dir_unclaimed(&self, trash_dir: &Path, agent_id: &str) -> Result<()> {
        if let Some(name) = trash_dir.file_name().and_then(|n| n.to_str()) {
            if let Some(claimant) = self.registered_home_claimant(name)? {
                anyhow::bail!(
                    "{} is a live home of agent {} colliding with the trash suffix",
                    trash_dir.display(),
                    claimant.agent_id
                );
            }
        }
        if let Some(claimant) = self.registered_trash_alias_claimant(trash_dir, Some(agent_id))? {
            anyhow::bail!(
                "ambiguous legacy agent home trash {}; aliases trash owned by agent {}; refusing deletion",
                trash_dir.display(),
                claimant.agent_id
            );
        }
        Ok(())
    }

    /// Finalize: set identity to Deleted and emit audit event.
    async fn deletion_phase_finalize(&self, job: &AgentDeletionJob) -> Result<AgentDeletionJob> {
        let command = job.clone();
        let completed_job = self
            .commit_deletion_identity_metadata(
                job.agent_id.clone(),
                None,
                Vec::new(),
                move |host| {
                    let (identity, completed_job) =
                        host.runtime_db().agent_deletions().finalize(&command)?;
                    Ok((completed_job, identity))
                },
            )
            .await?;
        info!(agent_id = %job.agent_id, "agent identity finalized as Deleted");
        // Avoid scheduling a worker for a legacy job or an empty handoff.
        // A failed read must not undo completion or suppress dispatch.
        match self.runtime_db().deletion_resource_counts(&job.deletion_id) {
            Ok(None) => {}
            Ok(Some(counts)) if counts.pending == 0 => {}
            _ => self.dispatch_deletion_resources(Some(job.deletion_id.clone())),
        }
        Ok(completed_job)
    }

    /// Decide whether a child identity belongs to `parent_agent_id`'s cascade
    /// deletion scope.
    ///
    /// Canonical relations are authoritative (#5183): only directly supervised
    /// children in `Active | CleanupRequired` state with
    /// `LifecycleAttachment::SupervisionAttached` are cascaded. Independent
    /// agents are never cascaded even when they retain `Lineage` to the parent.
    fn should_cascade_supervised_child(
        &self,
        parent_agent_id: &str,
        identity: &AgentIdentityRecord,
    ) -> Result<bool> {
        if identity.agent_id == parent_agent_id {
            return Ok(false);
        }
        if let Some(relations) = self
            .runtime_db()
            .agent_canonical_relations()
            .latest(&identity.agent_id)?
        {
            let has_canonical_attachment = relations.sources.lifecycle_attachment
                == Some(AgentCanonicalValueSource::Canonical);
            let has_canonical_supervision =
                relations.sources.supervision == Some(AgentCanonicalValueSource::Canonical);
            if has_canonical_attachment
                || has_canonical_supervision
                || relations.lifecycle_attachment.is_some()
                || relations.supervision.is_some()
            {
                let attached = relations.lifecycle_attachment.as_ref().is_some_and(|rec| {
                    rec.attachment == AgentLifecycleAttachment::SupervisionAttached
                });
                let supervised_by_parent = relations.supervision.as_ref().is_some_and(|rec| {
                    rec.supervisor_agent_id == parent_agent_id
                        && matches!(
                            rec.state,
                            AgentSupervisionState::Active | AgentSupervisionState::CleanupRequired
                        )
                });
                return Ok(attached && supervised_by_parent);
            }
        }
        // Pre-migration fallback when neither canonical rows nor legacy task
        // evidence exist: never cascade SelfOwned/Independent or Deleted
        // identities, and never inspect AgentVisibility.
        Ok(identity.ownership() == AgentOwnership::ParentSupervised
            && identity.parent_agent_id.as_deref() == Some(parent_agent_id)
            && identity.status != AgentRegistryStatus::Deleted)
    }

    /// Cascade deletion to attached supervised children of the given agent.
    async fn cascade_supervised_children_deletion(
        &self,
        parent_agent_id: &str,
        parent_job: &AgentDeletionJob,
    ) -> Result<()> {
        let identities = self.agent_identity_records()?;
        let mut children = Vec::new();
        for identity in identities {
            if self.should_cascade_supervised_child(parent_agent_id, &identity)? {
                children.push(identity);
            }
        }

        for child in children {
            let child_id = child.agent_id.clone();
            let requested_by = parent_job.requested_by.clone();
            let (_, child_job, _) = self
                .commit_deletion_identity_metadata_with_validation_scopes(
                    child_id.clone(),
                    Some(child.incarnation),
                    vec![parent_agent_id.to_string()],
                    move |host| {
                        let result = host.runtime_db().agent_deletions().begin(
                            &child.agent_id,
                            child.revision,
                            &requested_by,
                            false, // Don't recurse further
                        )?;
                        Ok((result.clone(), result.0))
                    },
                )
                .await?;
            // The short worker released both owners and bootstrap before the
            // child job enters unload, recursive phases or filesystem cleanup.
            Box::pin(self.execute_deletion_job(child_job))
                .await
                .with_context(|| format!("cascading deletion to supervised child {child_id}"))?;
        }
        Ok(())
    }

    /// Observe whether physical residue remains for a force-delete job about to
    /// be quarantined. `Some(true)` means a handed-off resource or workload
    /// record was observed retained; `Some(false)` means every handed-off
    /// resource is proven removed; `None` means the job had not handed off yet
    /// (no inspection basis).
    fn observed_quarantine_residue_retained(&self, job: &AgentDeletionJob) -> Option<bool> {
        match self.runtime_db().deletion_resource_counts(&job.deletion_id) {
            Ok(Some(counts)) => Some(
                counts.retained > 0
                    || counts.pending > 0
                    || counts.checking > 0
                    || counts.operator_required,
            ),
            _ => None,
        }
    }
}

fn is_legacy_repair_terminal_task(task: &TaskRecord) -> bool {
    matches!(
        task.status,
        TaskStatus::Completed
            | TaskStatus::Failed
            | TaskStatus::Cancelled
            | TaskStatus::Interrupted
    )
}

fn legacy_task_deletes_child_on_terminal(task: &TaskRecord) -> bool {
    match task.recovery.as_ref() {
        Some(TaskRecoverySpec::ChildAgentTask {
            lifecycle_disposition,
            ..
        }) => *lifecycle_disposition == AgentLifecycleDisposition::DeleteOnTerminal,
        Some(TaskRecoverySpec::SubagentTask { .. })
        | Some(TaskRecoverySpec::WorktreeSubagentTask { .. })
        | None
            if task.kind.is_child_agent() =>
        {
            true
        }
        _ => false,
    }
}

/// Settle one failed attempt into either a retry deadline or a terminal state.
///
/// Only an explicitly retryable failure may schedule another attempt; a
/// data-condition invariant or an exhausted retry budget stops scheduling so
/// the operator can inspect and resolve it.
fn settle_deletion_failure(
    job: &mut AgentDeletionJob,
    error: &anyhow::Error,
    message: String,
    now: chrono::DateTime<Utc>,
    residue_retained: Option<bool>,
    private_history_cleanup_started: bool,
) -> Result<()> {
    job.updated_at = now;
    match classify_deletion_failure(error) {
        DeletionFailureClass::NeedsOwnershipResolution => {
            job.workspace_conflict =
                crate::types::deletion_failure::workspace_conflict_diagnostic(error).cloned();
            if job.force_delete_audit.is_some() {
                job.quarantine_force_delete_with_cleanup_state(
                    AgentDeletionFailureKind::TerminalInvariant,
                    message,
                    now,
                    residue_retained,
                    private_history_cleanup_started,
                );
            } else {
                job.park_for_attention_with_cleanup_state(
                    AgentDeletionFailureKind::TerminalInvariant,
                    message,
                    now,
                    private_history_cleanup_started,
                );
            }
        }
        DeletionFailureClass::Retryable if job.attempts >= DELETION_MAX_ATTEMPTS => {
            job.workspace_conflict = None;
            if job.force_delete_audit.is_some() {
                job.quarantine_force_delete_with_cleanup_state(
                    AgentDeletionFailureKind::RetryBudgetExhausted,
                    message,
                    now,
                    residue_retained,
                    private_history_cleanup_started,
                );
            } else {
                job.park_for_attention_with_cleanup_state(
                    AgentDeletionFailureKind::RetryBudgetExhausted,
                    message,
                    now,
                    private_history_cleanup_started,
                );
            }
        }
        DeletionFailureClass::Retryable => {
            job.workspace_conflict = None;
            job.status = AgentDeletionStatus::RetryableFailed;
            job.required_input = None;
            job.last_error = Some(message);
            let retry_delay = deletion_retry_delay(job);
            job.next_attempt_at = Some(now + chrono::Duration::from_std(retry_delay)?);
        }
    }
    Ok(())
}

fn deletion_retry_delay(job: &AgentDeletionJob) -> Duration {
    let exponent = job.attempts.saturating_sub(1).min(16);
    let base_millis = DELETION_RETRY_BASE
        .as_millis()
        .saturating_mul(1_u128 << exponent)
        .min(DELETION_RETRY_CAP.as_millis());
    let jitter_headroom = DELETION_RETRY_CAP.as_millis().saturating_sub(base_millis);
    let jitter_bound = (base_millis / 4).min(jitter_headroom);
    let stable_hash = job
        .deletion_id
        .bytes()
        .chain(format!("{:?}", job.phase).bytes())
        .fold(0xcbf29ce484222325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
        });
    let jitter = if jitter_bound == 0 {
        0
    } else {
        u128::from(stable_hash) % (jitter_bound + 1)
    };
    Duration::from_millis(u64::try_from(base_millis + jitter).unwrap_or(u64::MAX))
}

// Even an unregistered linked checkout in disposable scratch must not be
// recursively removed. Inspect directory entries only; never follow links
// or invoke Git during identity deletion.
fn ensure_no_linked_checkout(home: &Path) -> Result<()> {
    let mut pending = vec![home.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                pending.push(entry.path());
            } else if entry.file_name() == ".git" {
                return Err(mark_ownership_unresolved(anyhow!(
                    "agent home contains a possible linked checkout"
                )));
            }
        }
    }
    Ok(())
}

/// Validate that an agent home path is safe to delete: it must be a real
/// directory (not a symlink) that resolves inside the runtime agents root.
/// Deletion fails closed so a tampered home cannot remove files outside the
/// runtime data directory.
/// Runtime-owned state/output is disposable; user deliverables require the
/// destructive deletion policy. The documented-disposable `tmp/` scratch
/// directory is removable like runtime output. Both policies enforce the same
/// path safety boundary.
pub(crate) fn ensure_agent_home_deletion_safe(
    data_dir: &Path,
    agents_root: &Path,
    policy: AgentDeletionPolicy,
) -> Result<()> {
    if !agent_home_present(data_dir)? {
        return Ok(());
    }
    ensure_deletable_agent_home(data_dir, agents_root)?;
    if policy == AgentDeletionPolicy::DeleteAgentData {
        return Ok(());
    }
    for entry in std::fs::read_dir(data_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let kind = entry.file_type()?;
        let runtime_owned = (name == "AGENTS.md" && kind.is_file())
            || (kind.is_dir()
                && matches!(
                    name.to_str(),
                    Some(
                        ".holon"
                            | "memory"
                            | "skills"
                            | "work-items"
                            | "tool-artifacts"
                            | "task-output"
                    )
                ));
        if runtime_owned {
            continue;
        }
        // `tmp/` is documented disposable scratch space, so any real
        // directory content may go. Other user directories are protected
        // deliverable locations unless they are empty scaffolds.
        let disposable_tmp = name == "tmp" && kind.is_dir();
        let empty_scaffold = matches!(name.to_str(), Some("notes" | "work" | "media" | "apps"))
            && kind.is_dir()
            && std::fs::read_dir(entry.path())?.next().is_none();
        if !(disposable_tmp || empty_scaffold) {
            return Err(UnregisteredHomeArtifact(entry.path()).into());
        }
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
#[error("agent_cleanup_blocked: unregistered_home_artifact {}", .0.display())]
pub(crate) struct UnregisteredHomeArtifact(std::path::PathBuf);

fn agent_home_present(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => {
            Err(error).with_context(|| format!("inspecting agent home {}", path.display()))
        }
    }
}

fn ensure_deletable_agent_home(data_dir: &Path, agents_root: &Path) -> Result<()> {
    let metadata = std::fs::symlink_metadata(data_dir)
        .with_context(|| format!("inspecting agent home {}", data_dir.display()))?;
    if metadata.file_type().is_symlink() {
        anyhow::bail!(
            "agent home {} is a symlink; refusing deletion",
            data_dir.display()
        );
    }
    if !metadata.is_dir() {
        anyhow::bail!(
            "agent home {} is not a directory; refusing deletion",
            data_dir.display()
        );
    }
    let canonical_home = std::fs::canonicalize(data_dir)
        .with_context(|| format!("canonicalizing agent home {}", data_dir.display()))?;
    let canonical_root = std::fs::canonicalize(agents_root)
        .with_context(|| format!("canonicalizing agents root {}", agents_root.display()))?;
    if canonical_home == canonical_root || !canonical_home.starts_with(&canonical_root) {
        anyhow::bail!(
            "agent home {} resolves outside agents root {}; refusing deletion",
            canonical_home.display(),
            canonical_root.display()
        );
    }
    Ok(())
}

#[cfg(test)]
fn delete_agent_memory_index_projection(
    tx: &rusqlite::Transaction<'_>,
    agent_id: &str,
) -> Result<()> {
    let table_exists = |name: &str| -> Result<bool> {
        tx.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1
             )",
            [name],
            |row| row.get::<_, bool>(0),
        )
        .map_err(Into::into)
    };
    if table_exists("memory_documents_fts")? {
        tx.execute(
            "DELETE FROM memory_documents_fts
             WHERE document_key IN (
                SELECT document_key FROM memory_documents WHERE agent_id = ?1
             )",
            [agent_id],
        )?;
    }
    if table_exists("memory_documents_fts_rows")? {
        tx.execute(
            "DELETE FROM memory_documents_fts_rows
             WHERE document_key IN (
                SELECT document_key FROM memory_documents WHERE agent_id = ?1
             )",
            [agent_id],
        )?;
    }
    tx.execute(
        "DELETE FROM memory_documents WHERE agent_id = ?1",
        [agent_id],
    )?;
    tx.execute(
        "DELETE FROM memory_index_source_state WHERE agent_id = ?1",
        [agent_id],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;
