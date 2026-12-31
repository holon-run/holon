//! Runtime database facade: connection management, write queue, and domain repositories.
//!
//! This module is split into submodules by storage responsibility:
//! - [`types`]: public types (repository handles, index outbox, storage domain).
//! - [`write_queue`]: background writer task and write queue.
//! - [`connection`]: SQLite connection setup, retry, and file locking.
//! - [`migrations`]: schema migrations.
//! - [`evidence`]: evidence insertion and query types.
//! - [`repositories`]: domain repository implementations.
//! - [`index_outbox`]: runtime index outbox repository.

pub(crate) mod agent_deletion_cleanup;
pub(crate) mod agent_deletion_repair;
pub mod agent_list;
pub mod agent_message_delivery;
pub mod agent_relations;
pub mod audit;
pub mod authentication;
pub(crate) mod bootstrap_inputs;
pub mod brief_publication_repair;
pub(crate) mod cached_scoped_evidence_reader;
#[doc(hidden)]
pub mod cold_fixture;
pub(crate) mod cold_summary;
pub mod connection;
pub mod content_reports;
pub(crate) mod context_inputs;
pub(crate) mod control_transition;
pub mod conversation;
#[doc(hidden)]
pub mod current_query;
pub(crate) mod current_read_writes;
pub(crate) mod current_run_abort;
pub(crate) mod dispatch_memory;
pub(crate) use dispatch_memory::offline_repair as offline_dispatch_repair;
pub(crate) mod deletion_admission;
pub(crate) mod episode_memory;
pub(crate) mod episode_snapshot;
pub mod evidence;
pub(crate) mod evidence_cache;
mod external_command_attempts;
pub(crate) mod force_delete;
pub(crate) mod initial_input_delivery;
pub(crate) mod input_evidence_snapshot;
pub(crate) mod input_evidence_writes;
pub(crate) mod input_mutation_receipts;
pub(crate) mod input_preparation;
pub(crate) mod input_recovery_install;
pub mod input_withdrawal;
mod legacy_scheduler_wire;
#[cfg(all(test, any(holon_lib_test_shard = "b", holon_lib_test_shard = "core-b")))]
mod migration_data_tests;
pub mod migrations;
pub(crate) mod notifications;
#[cfg(all(test, any(holon_lib_test_shard = "b", holon_lib_test_shard = "core-b")))]
mod upgrade_backup_tests;
pub use notifications::{InboxNotificationList, NotificationRecipient};
#[cfg(all(test, holon_lib_test_shard = "b"))]
mod deferred_write_retry_tests;
pub mod persistence;
pub(crate) mod prepared_input_evidence;
pub(crate) mod projection_recovery;
pub(crate) mod promote;
pub mod provider_admission;
mod queue_dispositions;
pub mod queue_messages;
pub(crate) mod queue_source;
#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod reader_pool_tests;
pub(crate) mod reclamation;
pub(crate) mod reclamation_reminders;
#[cfg(all(test, any(holon_lib_test_shard = "a", holon_lib_test_shard = "core-a")))]
pub(crate) mod rejected_source_fault_fixture;
pub mod repositories;
mod restart_review;
pub mod retention;
pub mod retired_scheduler_cleanup;
pub(crate) mod safe_cleanup;
pub(crate) mod scoped_input_writes;
pub(crate) mod startup_ended_memory;
mod storage_diagnostics;
pub(crate) mod subagents;
pub(crate) mod task_result_queue;
pub(crate) mod task_result_settlement;
pub(crate) mod task_worktree_settlement;
pub(crate) mod transitions;
pub use transitions::WorkCommandLane;
#[cfg(all(test, holon_lib_test_shard = "b"))]
mod active_episode_alias_builder_repair_tests;
#[cfg(all(test, holon_lib_test_shard = "b"))]
mod queue_messages_tests;
pub mod turn_content_deletion;
#[cfg(all(test, holon_lib_test_shard = "b"))]
mod turn_content_deletion_projection_proof_tests;
#[cfg(all(test, holon_lib_test_shard = "b"))]
mod turn_content_deletion_tests;
pub mod turn_settlement_repair;
mod turn_start;
pub(crate) mod workspace_reconciliation;
pub use input_evidence_snapshot::maintenance::{
    NeedsOfflineInputMaintenance, OfflineInputMaintenance,
};
pub use work_item_source_revision_repair::InputEvidenceRefreezeCounts;
pub(crate) mod child_task_terminal;
pub(crate) mod command_task_creation;
pub(crate) mod command_task_terminal;
pub(crate) mod scheduling_snapshot;
mod task_ownership_upgrade;
pub(crate) mod task_recovery;
#[doc(hidden)]
pub mod task_snapshot;
pub(crate) mod task_status_metadata;
pub(crate) mod task_stop;
pub mod types;
pub mod unread;
pub mod usage;
pub mod work_item_source_revision_repair;
pub(crate) mod work_snapshot;
pub(crate) mod workspace_context;
pub(crate) mod workspace_repair;
pub mod write_queue;

pub mod observer_sync;
pub(crate) mod outcome_reads;

mod index_outbox;

// Re-export public types that are referenced as `crate::runtime_db::Type`.
pub use crate::runtime_db::audit::{
    AgentBriefIntegrityAudit, BriefIntegrityAudit, BriefIntegrityCategory, BriefIntegrityCounts,
    ProjectionEffectInventoryGroup, ProjectionEffectsAudit, RuntimeDbAuditBaseline,
    RuntimeDbAuditCheck, RuntimeDbAuditDatabase, RuntimeDbAuditOptions, RuntimeDbAuditReport,
    ViolationSplit,
};
pub use crate::runtime_db::authentication::AuthenticationRepository;
pub use crate::runtime_db::brief_publication_repair::{
    WaitFinalBriefPublicationRepairDiagnostic, WaitFinalBriefPublicationRepairPhase,
    WaitFinalBriefPublicationRepairPlanStatus, WaitFinalBriefPublicationRepairProgress,
    WaitFinalBriefPublicationRepairReport,
};
pub use crate::runtime_db::evidence::{
    EvidenceKind, EvidencePayloadRow, EvidenceQuery, EvidenceRow,
};
pub use crate::runtime_db::index_outbox::{
    RuntimeIndexChange, RuntimeIndexOperation, RuntimeIndexOutboxRepository, RuntimeIndexOutboxRow,
};
pub use crate::runtime_db::observer_sync::{
    AgentEventRecoveryWindow, AgentRosterLatestBriefRow, AgentRosterRow, AgentRosterSnapshotRows,
};
pub(crate) use crate::runtime_db::persistence::{
    original_input_attempt_certainty, retryable_state_transition_conflict,
};
pub use crate::runtime_db::persistence::{
    persistence_certainty, PersistenceCertainty, PersistenceFailure, PersistenceFailurePhase,
};
pub use crate::runtime_db::retention::{
    RuntimeDbCompactReport, RuntimeDbRetentionPolicy, RuntimeDbRetentionReport,
    RuntimeDbRetentionTableReport,
};
pub use crate::runtime_db::retired_scheduler_cleanup::{
    RetiredSchedulerCleanupBlocker, RetiredSchedulerCleanupBlockerKind,
    RetiredSchedulerCleanupInventory, RetiredSchedulerFallbackAction,
    RetiredSchedulerFallbackActionKind, RetiredSchedulerFallbackResult,
};
pub(crate) use crate::runtime_db::task_result_settlement::{
    TaskResultSettlementDisposition, TaskResultSettlementRecord,
};
pub use crate::runtime_db::turn_settlement_repair::{
    TurnSettlementRepairDiagnostic, TurnSettlementRepairPhase, TurnSettlementRepairProgress,
    TurnSettlementRepairReport,
};
pub use crate::runtime_db::types::{
    AgentBootstrapRepository, AgentCanonicalRelationRepository, AgentDeletionRepository,
    AgentIdentityRepository, AgentMessageDeliveryRepository, AgentStateRepository, AuditEventSink,
    ContentReportRepository, ContextEpisodeRepository, ConversationRepository, EvidenceRepository,
    ExecutionRootEntryRepository, ExternalTriggerRepository, MessageRepository,
    OperatorDeliveryRepository, OperatorNotificationRepository, OperatorTransportBindingRepository,
    QueueEntryRepository, TaskRepository, TimerCancel, TimerCancelResult, TimerFire,
    TimerFireResult, TimerRepository, TimerWakeRecord, TimerWakeRecoveryResult, TimerWakeStatus,
    TranscriptRepository, TurnRecordRepository, WaitConditionRepository,
    WorkItemContinuationRepository, WorkItemDelegationRepository, WorkItemRepository,
    WorkspaceEntryRepository, WorkspaceOccupancyRepository,
};
pub use crate::runtime_db::work_item_source_revision_repair::{
    WorkItemSourceRevisionRepairEntry, WorkItemSourceRevisionRepairReport,
};
pub use holon_storage::RuntimeDbReadScope;
#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod brief_latest_tests;
#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod current_run_abort_tests;
#[cfg(any(test, feature = "http-test-support"))]
pub(crate) mod projection_fixture;
#[cfg(all(test, any(holon_lib_test_shard = "e", holon_lib_test_shard = "core-a")))]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;
#[cfg(all(
    test,
    any(
        holon_lib_test_shard = "a",
        holon_lib_test_shard = "b",
        holon_lib_test_shard = "d",
        holon_lib_test_shard = "e",
        holon_lib_test_shard = "core-b"
    )
))]
pub(crate) mod tracing_test_support;
#[cfg(all(test, any(holon_lib_test_shard = "a", holon_lib_test_shard = "e")))]
pub(crate) mod write_log_probe;

use std::{
    fmt, fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{anyhow, bail, Context, Result};
pub use holon_storage::connection::RuntimeDbLock;
pub use holon_storage::read_block;
use holon_storage::{blocking, reader_pool, write_callback_phases::WriteCallbackPhases};
use rusqlite::{Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

use crate::runtime_db::connection::{
    configure_new_database_auto_vacuum, configure_persistent_database, open_connection,
};
use crate::runtime_db::migrations::{
    backfill_wait_condition_payload_columns, backfill_work_item_recheck_columns,
    current_schema_version, max_known_migration_version, AGENT_CANONICAL_RELATIONS_SCHEMA_VERSION,
    CONVERSATION_INPUT_ASSIGNMENT_REPAIR_NAME, CONVERSATION_INPUT_ASSIGNMENT_REPAIR_VERSION,
    MIGRATIONS, RETIRED_SCHEDULER_SCHEMA_PREDECESSOR,
};
use crate::runtime_db::write_queue::{RuntimeDbWriteContext, RuntimeDbWriter};

/// Label for the automatic verified backup taken before a cross-version
/// schema upgrade of an existing database (#4708).
const SCHEMA_UPGRADE_BACKUP_LABEL: &str = "schema-upgrade";
/// Keep the newest backups with [`SCHEMA_UPGRADE_BACKUP_LABEL`] and prune
/// older ones, so repeated upgrades cannot fill the disk.
const SCHEMA_UPGRADE_BACKUP_RETENTION: usize = 3;

pub(crate) use holon_storage::RUNTIME_DB_BUSY_TIMEOUT;
pub use holon_storage::{
    RuntimeDbProtectionError, RuntimeDbProtectionState, RuntimeDbProtectionStatus,
    RuntimeDbRetryableError, RuntimeStateTransitionConflict,
};

pub(crate) fn is_reader_checkout_pressure(error: &anyhow::Error) -> bool {
    error.chain().any(|source| {
        source
            .downcast_ref::<RuntimeDbRetryableError>()
            .is_some_and(|error| {
                matches!(
                    error.operation(),
                    "reader pool admission"
                        | "reader pool blocking admission"
                        | "reader pool checkout"
                )
            })
    })
}

pub(crate) fn is_observer_publication_busy(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<RuntimeDbRetryableError>()
        .is_some_and(|error| error.operation() == "observer publication")
}

/// Retry read preparation only. Never wrap a business write or a provider call.
pub(crate) async fn retry_reader_checkout<T, F, Fut>(mut read: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T>>,
{
    for delay_ms in [50, 100] {
        match read().await {
            Err(error) if is_reader_checkout_pressure(&error) => {
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }
            result => return result,
        }
    }
    read().await
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConversationInputAssignmentRollbackReport {
    pub apply: bool,
    pub eligible: bool,
    pub changed: bool,
    pub backup_verified: bool,
    pub database_path: PathBuf,
    pub current_version: i64,
    pub current_name: Option<String>,
    pub target_version: i64,
    pub target_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone)]
pub struct RuntimeDb {
    provider_backoffs: std::sync::Arc<holon_storage::provider_admission::ProviderBackoffs>,
    path: PathBuf,
    lock_path: PathBuf,
    // Readers close before the append sender; physical readers also retain state.
    readers: reader_pool::RuntimeDbReaderPool,
    preparation_readers: reader_pool::RuntimeDbReaderPool,
    // Drain any micro-batched usage attempts before dropping `writer`.
    usage_batcher: std::sync::Arc<usage::UsageAttemptBatcher>,
    writer: RuntimeDbWriter,
    /// Unix millis of the last observer-sync read-side self-heal attempt.
    /// Throttles the heal so a failing capability gate does not re-run the
    /// S1 verification on every request.
    observer_sync_self_heal_last_attempt_ms: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Rotating in-memory scan cursors for bounded online retention passes.
    retention_cursors: std::sync::Arc<std::sync::Mutex<retention::RetentionScanCursors>>,
    /// Non-authoritative, rebuildable Phase 1 body cache for `InputEvidence`
    /// preparation reads (`rfc-versioned-kv-context-cache`).
    evidence_cache: std::sync::Arc<evidence_cache::VersionedEvidenceCache>,
    /// Per-scope record of the most recent input-evidence preparation or
    /// prepared-input storage failure so unprepared reads report root cause.
    input_preparation_failures:
        std::sync::Arc<input_evidence_snapshot::InputPreparationFailureTracker>,
    #[cfg(test)]
    preview_before_return_checkpoint: std::sync::Arc<PreviewBeforeReturnCheckpoint>,
    #[cfg(test)]
    provider_before_send_checkpoint: std::sync::Arc<PreviewBeforeReturnCheckpoint>,
    #[cfg(test)]
    transport_before_dispatch_hook:
        std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<dyn Fn(usize) + Send + Sync>>>>,
    #[cfg(test)]
    transport_before_dispatch_calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct PreviewBeforeReturnCheckpoint {
    pub(crate) armed: std::sync::atomic::AtomicBool,
    pub(crate) reached: tokio::sync::Notify,
    pub(crate) release: tokio::sync::Notify,
}

pub use holon_storage::{
    RuntimeDbReaderConfig, DEFAULT_ORDINARY_MAX_CONNECTIONS, DEFAULT_PREPARATION_MAX_CONNECTIONS,
    MAX_READER_CONNECTIONS,
};

pub use holon_storage::provider_admission::ProviderQuotaIncident;

impl fmt::Debug for RuntimeDb {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RuntimeDb")
            .field("path", &self.path)
            .field("lock_path", &self.lock_path)
            .finish_non_exhaustive()
    }
}

fn cli_db_needs_initialization(path: &Path) -> Result<bool> {
    if !path.try_exists()? {
        return Ok(true);
    }

    // Inspect before the normal writer open, which configures SQLite and may
    // change the database. Do not ignore committed migrations in a live WAL.
    let connection = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("inspecting runtime db schema at {}", path.display()))?;
    let plan = holon_storage::migrations::inspect_upgrade(&connection)?;
    let current = plan.current;
    let supported = max_known_migration_version();
    if current >= supported && !plan.verified_backup {
        return Ok(false);
    }
    if current == 0 {
        let empty: bool = connection.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema
             WHERE name NOT GLOB 'sqlite_*' AND name != 'schema_migrations')",
            [],
            |row| row.get(0),
        )?;
        if empty {
            return Ok(true);
        }
    }
    bail!(
        "runtime db schema version {current} requires an upgrade to {supported}; \
         restart `holon serve` with the new binary, or stop the daemon and run \
         `holon daemon validate-startup --migrate`"
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RuntimeDbStartupCallSite {
    StoragePrepare,
    HostInit,
}

impl RuntimeDbStartupCallSite {
    const fn open_and_lock(self) -> &'static str {
        match self {
            Self::StoragePrepare => "storage_prepare.db_open_lock",
            Self::HostInit => "host_init.db_open_lock",
        }
    }

    const fn schema_migrate(self) -> &'static str {
        match self {
            Self::StoragePrepare => "storage_prepare.schema_migrate",
            Self::HostInit => "host_init.schema_migrate",
        }
    }

    const fn legacy_dispatch_backfill(self) -> &'static str {
        match self {
            Self::StoragePrepare => "storage_prepare.legacy_dispatch_backfill",
            Self::HostInit => "host_init.legacy_dispatch_backfill",
        }
    }

    const fn metadata_compat(self) -> &'static str {
        match self {
            Self::StoragePrepare => "storage_prepare.metadata_compat",
            Self::HostInit => "host_init.metadata_compat",
        }
    }

    const fn observer_verify(self) -> &'static str {
        match self {
            Self::StoragePrepare => "storage_prepare.observer_verify",
            Self::HostInit => "host_init.observer_verify",
        }
    }

    const fn protection_init(self) -> &'static str {
        match self {
            Self::StoragePrepare => "storage_prepare.protection_init",
            Self::HostInit => "host_init.protection_init",
        }
    }
}

impl RuntimeDb {
    pub fn open_and_migrate(
        path: impl Into<PathBuf>,
        lock_path: impl Into<PathBuf>,
    ) -> Result<Self> {
        Self::open_and_migrate_with_reader_config(path, lock_path, RuntimeDbReaderConfig::default())
    }

    pub fn open_and_migrate_with_reader_config(
        path: impl Into<PathBuf>,
        lock_path: impl Into<PathBuf>,
        readers: RuntimeDbReaderConfig,
    ) -> Result<Self> {
        let db = Self::open(path.into(), lock_path.into(), readers)?;
        db.migrate()?;
        db.finish_open(readers)?;
        Ok(db)
    }

    pub(crate) fn open_and_migrate_with_reader_config_observed(
        path: impl Into<PathBuf>,
        lock_path: impl Into<PathBuf>,
        readers: RuntimeDbReaderConfig,
        scope: Option<&crate::startup::StartupPhase>,
        call_site: RuntimeDbStartupCallSite,
    ) -> Result<Self> {
        let Some(scope) = scope else {
            return Self::open_and_migrate_with_reader_config(path, lock_path, readers);
        };
        let open_lock_span = scope.child(call_site.open_and_lock());
        let opened: Result<(Self, RuntimeDbLock)> = (|| {
            let db = Self::open(path.into(), lock_path.into(), readers)?;
            let lock = RuntimeDbLock::lock(&db.lock_path)?;
            if let Some(parent) = db.path.parent() {
                fs::create_dir_all(parent).with_context(|| {
                    format!("creating runtime db directory {}", parent.display())
                })?;
            }
            Ok((db, lock))
        })();
        let (db, lock) = match opened {
            Ok(pair) => pair,
            Err(error) => {
                open_lock_span.counters().add_failed(1);
                let result: Result<()> = Err(error);
                open_lock_span.finish(&result);
                return Err(result.unwrap_err());
            }
        };
        db.migrate_under_lock_observed(Some(scope), Some(call_site), Some(open_lock_span))?;
        drop(lock);
        let protection_span = scope.child(call_site.protection_init());
        let finish_result = db.finish_open(readers);
        if finish_result.is_err() {
            protection_span.counters().add_failed(1);
        }
        protection_span.finish(&finish_result);
        finish_result?;
        Ok(db)
    }

    /// Opens the current schema for a CLI command, initializing only an empty
    /// database. An older library can still belong to a running older daemon.
    pub fn open_for_cli(path: impl Into<PathBuf>, lock_path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let lock_path = lock_path.into();
        let readers = RuntimeDbReaderConfig::default();
        // Keep the version check and any first-time initialization under the
        // same lock used by host and explicit migrations.
        let lock = RuntimeDbLock::lock(&lock_path)?;
        let initialize = cli_db_needs_initialization(&path)?;
        let db = Self::open(path, lock_path, readers)?;
        if initialize {
            db.migrate_under_lock()?;
        }
        drop(lock);
        db.finish_open(readers)?;
        Ok(db)
    }

    fn open(path: PathBuf, lock_path: PathBuf, readers: RuntimeDbReaderConfig) -> Result<Self> {
        let writer = RuntimeDbWriter::open_starting(
            path.clone(),
            open_connection(&path)?,
            &storage_diagnostics::DIAGNOSTICS,
        )?;
        Ok(Self {
            readers: reader_pool::RuntimeDbReaderPool::with_capacity(
                std::sync::Arc::clone(writer.state()),
                readers.ordinary_max_connections(),
                "ordinary",
            ),
            preparation_readers: reader_pool::RuntimeDbReaderPool::with_capacity(
                std::sync::Arc::clone(writer.state()),
                readers.preparation_max_connections(),
                "preparation",
            ),
            usage_batcher: std::sync::Arc::new(usage::UsageAttemptBatcher::new(writer.clone())),
            writer,
            path,
            lock_path,
            observer_sync_self_heal_last_attempt_ms: std::sync::Arc::new(
                std::sync::atomic::AtomicU64::new(0),
            ),
            retention_cursors: std::sync::Arc::default(),
            evidence_cache: std::sync::Arc::default(),
            provider_backoffs: std::sync::Arc::default(),
            input_preparation_failures: std::sync::Arc::default(),
            #[cfg(test)]
            preview_before_return_checkpoint: std::sync::Arc::default(),
            #[cfg(test)]
            provider_before_send_checkpoint: std::sync::Arc::default(),
            #[cfg(test)]
            transport_before_dispatch_hook: std::sync::Arc::default(),
            #[cfg(test)]
            transport_before_dispatch_calls: std::sync::Arc::default(),
        })
    }

    fn finish_open(&self, readers: RuntimeDbReaderConfig) -> Result<()> {
        self.writer.activate_sidecar_protection()?;
        tracing::info!(
            path = %self.path.display(),
            ordinary_max_connections = readers.ordinary_max_connections(),
            preparation_max_connections = readers.preparation_max_connections(),
            "runtime db reader pool limits initialized"
        );
        Ok(())
    }

    /// Opens an existing database for the offline scheduler recovery command.
    ///
    /// Recovery must be able to inspect and settle schema 46 rows that block
    /// the destructive scheduler-schema migration. All other callers must use
    /// [`Self::open_and_migrate`].
    pub fn open_for_scheduler_recovery(
        path: impl Into<PathBuf>,
        lock_path: impl Into<PathBuf>,
    ) -> Result<Self> {
        let path = path.into();
        if !path.is_file() {
            bail!(
                "scheduler recovery requires an existing runtime database: {}",
                path.display()
            );
        }
        let connection = open_connection(&path)?;
        configure_persistent_database(&connection)?;
        let writer = RuntimeDbWriter::open_starting(
            path.clone(),
            connection,
            &storage_diagnostics::DIAGNOSTICS,
        )?;
        let db = Self {
            readers: reader_pool::RuntimeDbReaderPool::new(std::sync::Arc::clone(writer.state())),
            preparation_readers: reader_pool::RuntimeDbReaderPool::for_preparation(
                std::sync::Arc::clone(writer.state()),
            ),
            usage_batcher: std::sync::Arc::new(usage::UsageAttemptBatcher::new(writer.clone())),
            writer,
            path,
            observer_sync_self_heal_last_attempt_ms: std::sync::Arc::new(
                std::sync::atomic::AtomicU64::new(0),
            ),
            retention_cursors: std::sync::Arc::default(),
            evidence_cache: std::sync::Arc::default(),
            provider_backoffs: std::sync::Arc::default(),
            input_preparation_failures: std::sync::Arc::default(),
            #[cfg(test)]
            preview_before_return_checkpoint: std::sync::Arc::default(),
            #[cfg(test)]
            provider_before_send_checkpoint: std::sync::Arc::default(),
            #[cfg(test)]
            transport_before_dispatch_hook: std::sync::Arc::default(),
            #[cfg(test)]
            transport_before_dispatch_calls: std::sync::Arc::default(),
            lock_path: lock_path.into(),
        };
        let current_version: i64 = db.connection()?.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )?;
        let max_known_version = max_known_migration_version();
        if !(RETIRED_SCHEDULER_SCHEMA_PREDECESSOR..=max_known_version).contains(&current_version) {
            bail!(
                "scheduler recovery supports runtime db schemas {} through {}, found {}",
                RETIRED_SCHEDULER_SCHEMA_PREDECESSOR,
                max_known_version,
                current_version
            );
        }
        db.writer.activate_sidecar_protection()?;
        Ok(db)
    }

    /// Opens an existing database for an explicit Agent relation report or
    /// pre-migration backup without applying schema migrations.
    pub fn open_for_agent_relation_backfill(
        path: impl Into<PathBuf>,
        lock_path: impl Into<PathBuf>,
    ) -> Result<Self> {
        let path = path.into();
        if !path.is_file() {
            bail!(
                "agent relation backfill requires an existing runtime database: {}",
                path.display()
            );
        }
        let connection = open_connection(&path)?;
        configure_persistent_database(&connection)?;
        let writer = RuntimeDbWriter::open_starting(
            path.clone(),
            connection,
            &storage_diagnostics::DIAGNOSTICS,
        )?;
        let db = Self {
            readers: reader_pool::RuntimeDbReaderPool::new(std::sync::Arc::clone(writer.state())),
            preparation_readers: reader_pool::RuntimeDbReaderPool::for_preparation(
                std::sync::Arc::clone(writer.state()),
            ),
            usage_batcher: std::sync::Arc::new(usage::UsageAttemptBatcher::new(writer.clone())),
            writer,
            path,
            observer_sync_self_heal_last_attempt_ms: std::sync::Arc::new(
                std::sync::atomic::AtomicU64::new(0),
            ),
            retention_cursors: std::sync::Arc::default(),
            evidence_cache: std::sync::Arc::default(),
            provider_backoffs: std::sync::Arc::default(),
            input_preparation_failures: std::sync::Arc::default(),
            #[cfg(test)]
            preview_before_return_checkpoint: std::sync::Arc::default(),
            #[cfg(test)]
            provider_before_send_checkpoint: std::sync::Arc::default(),
            #[cfg(test)]
            transport_before_dispatch_hook: std::sync::Arc::default(),
            #[cfg(test)]
            transport_before_dispatch_calls: std::sync::Arc::default(),
            lock_path: lock_path.into(),
        };
        let current_version = db.current_schema_version()?;
        let max_known_version = max_known_migration_version();
        if !(AGENT_CANONICAL_RELATIONS_SCHEMA_VERSION..=max_known_version)
            .contains(&current_version)
        {
            bail!(
                "agent relation backfill supports runtime db schemas {} through {}, found {}",
                AGENT_CANONICAL_RELATIONS_SCHEMA_VERSION,
                max_known_version,
                current_version
            );
        }
        db.writer.activate_sidecar_protection()?;
        Ok(db)
    }

    /// Opens an existing database for the explicit v66 data-only marker rollback
    /// without applying migrations.
    pub fn open_for_conversation_input_assignment_rollback(
        path: impl Into<PathBuf>,
        lock_path: impl Into<PathBuf>,
    ) -> Result<Self> {
        let path = path.into();
        if !path.is_file() {
            bail!(
                "conversation input assignment rollback requires an existing runtime database: {}",
                path.display()
            );
        }
        let connection = open_connection(&path)?;
        configure_persistent_database(&connection)?;
        let has_migration_table: bool = connection.query_row(
            "SELECT EXISTS(
               SELECT 1 FROM sqlite_master
               WHERE type = 'table' AND name = 'schema_migrations'
             )",
            [],
            |row| row.get(0),
        )?;
        if !has_migration_table {
            bail!(
                "conversation input assignment rollback requires schema_migrations in {}",
                path.display()
            );
        }
        let writer = RuntimeDbWriter::open_starting(
            path.clone(),
            connection,
            &storage_diagnostics::DIAGNOSTICS,
        )?;
        let db = Self {
            readers: reader_pool::RuntimeDbReaderPool::new(std::sync::Arc::clone(writer.state())),
            preparation_readers: reader_pool::RuntimeDbReaderPool::for_preparation(
                std::sync::Arc::clone(writer.state()),
            ),
            usage_batcher: std::sync::Arc::new(usage::UsageAttemptBatcher::new(writer.clone())),
            writer,
            path,
            observer_sync_self_heal_last_attempt_ms: std::sync::Arc::new(
                std::sync::atomic::AtomicU64::new(0),
            ),
            retention_cursors: std::sync::Arc::default(),
            evidence_cache: std::sync::Arc::default(),
            provider_backoffs: std::sync::Arc::default(),
            input_preparation_failures: std::sync::Arc::default(),
            #[cfg(test)]
            preview_before_return_checkpoint: std::sync::Arc::default(),
            #[cfg(test)]
            provider_before_send_checkpoint: std::sync::Arc::default(),
            #[cfg(test)]
            transport_before_dispatch_hook: std::sync::Arc::default(),
            #[cfg(test)]
            transport_before_dispatch_calls: std::sync::Arc::default(),
            lock_path: lock_path.into(),
        };
        db.writer.activate_sidecar_protection()?;
        Ok(db)
    }

    /// Opens an existing, current-schema database for offline turn settlement
    /// repair without applying migrations.
    pub fn open_for_turn_settlement_repair(
        path: impl Into<PathBuf>,
        lock_path: impl Into<PathBuf>,
    ) -> Result<Self> {
        let path = path.into();
        if !path.is_file() {
            bail!(
                "turn settlement repair requires an existing runtime database: {}",
                path.display()
            );
        }
        let connection = open_connection(&path)?;
        configure_persistent_database(&connection)?;
        let has_migration_table: bool = connection.query_row(
            "SELECT EXISTS(
               SELECT 1 FROM sqlite_master
               WHERE type = 'table' AND name = 'schema_migrations'
             )",
            [],
            |row| row.get(0),
        )?;
        if !has_migration_table {
            bail!(
                "turn settlement repair requires schema_migrations in {}",
                path.display()
            );
        }
        let schema_version: i64 = connection.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )?;
        let expected_schema_version = max_known_migration_version();
        if schema_version != expected_schema_version {
            bail!(
                "turn settlement repair requires runtime db schema {}, found {}",
                expected_schema_version,
                schema_version
            );
        }
        let writer = RuntimeDbWriter::open_starting(
            path.clone(),
            connection,
            &storage_diagnostics::DIAGNOSTICS,
        )?;
        let db = Self {
            readers: reader_pool::RuntimeDbReaderPool::new(std::sync::Arc::clone(writer.state())),
            preparation_readers: reader_pool::RuntimeDbReaderPool::for_preparation(
                std::sync::Arc::clone(writer.state()),
            ),
            usage_batcher: std::sync::Arc::new(usage::UsageAttemptBatcher::new(writer.clone())),
            writer,
            path,
            observer_sync_self_heal_last_attempt_ms: std::sync::Arc::new(
                std::sync::atomic::AtomicU64::new(0),
            ),
            retention_cursors: std::sync::Arc::default(),
            evidence_cache: std::sync::Arc::default(),
            provider_backoffs: std::sync::Arc::default(),
            input_preparation_failures: std::sync::Arc::default(),
            #[cfg(test)]
            preview_before_return_checkpoint: std::sync::Arc::default(),
            #[cfg(test)]
            provider_before_send_checkpoint: std::sync::Arc::default(),
            #[cfg(test)]
            transport_before_dispatch_hook: std::sync::Arc::default(),
            #[cfg(test)]
            transport_before_dispatch_calls: std::sync::Arc::default(),
            lock_path: lock_path.into(),
        };
        db.writer.activate_sidecar_protection()?;
        Ok(db)
    }

    pub(crate) fn register_audit_frontier(
        &self,
        agent_id: &str,
    ) -> Result<std::sync::Arc<std::sync::atomic::AtomicU64>> {
        self.writer.register_audit_frontier(agent_id)
    }

    pub(crate) fn capability_policy_generation(&self) -> Option<u64> {
        self.writer.capability_policy_generation()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }

    pub fn connection(&self) -> Result<Connection> {
        self.writer.open_connection()
    }

    /// Derive a facade with scoped pooled reads. Writers and unscoped clones are
    /// unchanged; Rust closures must cooperate outside SQLite execution.
    pub fn with_read_scope(&self, scope: RuntimeDbReadScope) -> Self {
        let mut db = self.clone();
        db.readers = db.readers.with_scope(scope.clone());
        db.preparation_readers = db.preparation_readers.with_scope(scope);
        db
    }

    pub fn check_read_scope(&self) -> Result<()> {
        self.readers.check_read_scope()
    }

    /// Between assembly rows only; full protection checks guard entry/exit.
    pub fn check_read_cancellation(&self) -> Result<()> {
        self.readers.check_read_cancellation()
    }

    /// Only pass an in-memory lock acquisition, not a future that performs SQL.
    pub(crate) async fn wait_for_memory_lock<T>(
        &self,
        lock: impl std::future::Future<Output = T>,
    ) -> Result<T> {
        self.readers.wait_for_memory_lock(lock).await
    }

    /// Preserve the calling thread; never nest reader checkouts.
    #[track_caller]
    pub(crate) fn with_read<T>(&self, f: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
        let origin = read_block::ReadOrigin::from_location(std::panic::Location::caller());
        self.with_read_origin(origin, f)
    }

    #[track_caller]
    pub(crate) fn with_read_labeled<T>(
        &self,
        label: &'static str,
        f: impl FnOnce(&mut Connection) -> Result<T>,
    ) -> Result<T> {
        let origin =
            read_block::ReadOrigin::from_location(std::panic::Location::caller()).with_label(label);
        self.with_read_origin(origin, f)
    }

    fn with_read_origin<T>(
        &self,
        origin: read_block::ReadOrigin,
        f: impl FnOnce(&mut Connection) -> Result<T>,
    ) -> Result<T> {
        let cache = std::sync::Arc::clone(&self.evidence_cache);
        blocking::at_blocking_boundary(|| {
            self.readers.with_read_at(origin, |connection| {
                let _cache_guard = evidence_cache::enter_active_cache_before_tx(&cache, connection);
                f(connection)
            })
        })
    }

    #[cfg(feature = "http-test-support")]
    #[track_caller]
    pub fn read_for_http_test<T>(
        &self,
        read: impl FnOnce(&mut Connection) -> Result<T>,
    ) -> Result<T> {
        self.with_read(read)
    }

    #[cfg(feature = "http-test-support")]
    #[track_caller]
    pub fn read_preparation_for_http_test<T>(
        &self,
        read: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.read_for_preparation(read)
    }

    #[cfg(feature = "http-test-support")]
    pub fn set_observer_self_heal_attempt_for_test(&self, value: u64) {
        self.observer_sync_self_heal_last_attempt_ms
            .store(value, std::sync::atomic::Ordering::Relaxed);
    }

    #[cfg(feature = "http-test-support")]
    pub fn observer_self_heal_attempt_for_test(&self) -> u64 {
        self.observer_sync_self_heal_last_attempt_ms
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(feature = "http-test-support")]
    pub fn verify_observer_sync_foundations_for_http_test(&self) -> Result<()> {
        let mut connection = self.connection()?;
        observer_sync::verify_observer_sync_foundations(&mut connection)
    }

    /// Polling HTTP handlers must read through this instead of calling a
    /// synchronous storage read on an async worker. The block runs on the
    /// blocking pool under one absolute read deadline; SQL execution is
    /// cancelled at the deadline through the scoped-read progress hook.
    #[track_caller]
    pub fn read_block<T, F>(
        &self,
        label: &'static str,
        budget: Duration,
        read: F,
    ) -> impl std::future::Future<Output = Result<T>> + Send
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T> + Send + 'static,
    {
        read_block::run_blocking(label, budget, read)
    }

    pub(crate) async fn with_read_async<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let cache = std::sync::Arc::clone(&self.evidence_cache);
        self.readers
            .with_read_async_at(read_block::ReadOrigin::UNKNOWN, move |connection| {
                let _cache_guard = evidence_cache::enter_active_cache_before_tx(&cache, connection);
                f(connection)
            })
            .await
    }

    // Capture the call site before crossing the async and blocking boundaries.
    #[track_caller]
    pub(crate) fn with_read_async_labeled<T: Send + 'static>(
        &self,
        label: &'static str,
        f: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> impl std::future::Future<Output = Result<T>> + Send + '_ {
        let origin =
            read_block::ReadOrigin::from_location(std::panic::Location::caller()).with_label(label);
        let cache = std::sync::Arc::clone(&self.evidence_cache);
        self.readers.with_read_async_at(origin, move |connection| {
            let _cache_guard = evidence_cache::enter_active_cache_before_tx(&cache, connection);
            f(connection)
        })
    }

    #[cfg(any(test, feature = "http-test-support"))]
    pub fn configure_reader_pool_for_tests(
        &mut self,
        capacity: u32,
        budget: Duration,
    ) -> Result<()> {
        if capacity == 0 || budget.is_zero() {
            bail!("reader pool test capacity and budget must be positive");
        }
        self.readers = reader_pool::RuntimeDbReaderPool::with_config(
            std::sync::Arc::clone(self.writer.state()),
            capacity,
            budget,
        );
        self.preparation_readers = reader_pool::RuntimeDbReaderPool::with_config(
            std::sync::Arc::clone(self.writer.state()),
            1,
            budget,
        );
        Ok(())
    }

    #[cfg(any(test, feature = "http-test-support"))]
    pub fn set_reader_pool_test_before_open_hook(
        &self,
        hook: Option<std::sync::Arc<dyn Fn() -> Result<()> + Send + Sync>>,
    ) -> Result<()> {
        self.readers.set_test_before_open_hook(hook)
    }

    #[cfg(any(test, feature = "http-test-support"))]
    pub fn clear_reader_pool_connections_for_tests(&self) -> Result<()> {
        self.readers.clear_connections_for_tests()
    }

    #[cfg(any(test, feature = "http-test-support"))]
    pub fn reader_pool_stats_for_tests(&self) -> reader_pool::ReaderPoolStats {
        self.readers.stats()
    }

    #[cfg(any(test, feature = "http-test-support"))]
    pub fn preparation_pool_stats_for_tests(&self) -> reader_pool::ReaderPoolStats {
        self.preparation_readers.stats()
    }

    #[cfg(any(test, feature = "http-test-support"))]
    pub fn reader_pool_writer_weak_for_tests(
        &self,
    ) -> std::sync::Weak<holon_storage::write_queue::RuntimeDbWriterState> {
        self.readers.writer_weak()
    }

    pub(crate) fn evidence_cache(&self) -> &std::sync::Arc<evidence_cache::VersionedEvidenceCache> {
        &self.evidence_cache
    }

    pub(crate) fn record_input_preparation_failure(
        &self,
        scope: &crate::runtime::resident_input_evidence::InputEvidenceScope,
        failure: input_evidence_snapshot::InputPreparationFailure,
    ) {
        self.input_preparation_failures.record(scope, failure);
    }

    pub(crate) fn last_input_preparation_failure(
        &self,
        scope: &crate::runtime::resident_input_evidence::InputEvidenceScope,
    ) -> Option<input_evidence_snapshot::InputPreparationFailure> {
        self.input_preparation_failures.latest(scope)
    }

    pub(crate) fn clear_input_preparation_failure(
        &self,
        scope: &crate::runtime::resident_input_evidence::InputEvidenceScope,
    ) {
        self.input_preparation_failures.clear(scope);
    }

    pub(crate) fn clear_input_preparation_write_failure(
        &self,
        scope: &crate::runtime::resident_input_evidence::InputEvidenceScope,
    ) {
        self.input_preparation_failures.clear_write_failure(scope);
    }

    pub(crate) fn clear_input_preparation_failures_for_agent(&self, agent_id: &str) {
        self.input_preparation_failures.clear_agent(agent_id);
    }

    #[cfg(test)]
    pub(crate) fn preview_before_return_checkpoint_for_tests(
        &self,
    ) -> &std::sync::Arc<PreviewBeforeReturnCheckpoint> {
        &self.preview_before_return_checkpoint
    }

    #[cfg(test)]
    pub(crate) async fn await_preview_before_return_checkpoint_for_tests(&self) {
        use std::sync::atomic::Ordering;
        if self
            .preview_before_return_checkpoint
            .armed
            .swap(false, Ordering::SeqCst)
        {
            self.preview_before_return_checkpoint.reached.notify_one();
            self.preview_before_return_checkpoint
                .release
                .notified()
                .await;
        }
    }

    #[cfg(test)]
    pub(crate) fn provider_before_send_checkpoint_for_tests(
        &self,
    ) -> &std::sync::Arc<PreviewBeforeReturnCheckpoint> {
        &self.provider_before_send_checkpoint
    }

    #[cfg(test)]
    pub(crate) async fn await_provider_before_send_checkpoint_for_tests(&self) {
        use std::sync::atomic::Ordering;
        if self
            .provider_before_send_checkpoint
            .armed
            .swap(false, Ordering::SeqCst)
        {
            self.provider_before_send_checkpoint.reached.notify_one();
            self.provider_before_send_checkpoint
                .release
                .notified()
                .await;
        }
    }

    #[cfg(test)]
    pub(crate) fn set_transport_before_dispatch_hook_for_tests(
        &self,
        hook: impl Fn(usize) + Send + Sync + 'static,
    ) {
        self.transport_before_dispatch_calls
            .store(0, std::sync::atomic::Ordering::SeqCst);
        *self
            .transport_before_dispatch_hook
            .lock()
            .expect("transport before_dispatch test hook poisoned") =
            Some(std::sync::Arc::new(hook));
    }

    #[cfg(test)]
    pub(crate) fn clear_transport_before_dispatch_hook_for_tests(&self) {
        *self
            .transport_before_dispatch_hook
            .lock()
            .expect("transport before_dispatch test hook poisoned") = None;
    }

    #[cfg(test)]
    pub(crate) fn transport_before_dispatch_calls_for_tests(&self) -> usize {
        self.transport_before_dispatch_calls
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    #[cfg(test)]
    pub(crate) fn run_transport_before_dispatch_hook_for_tests(&self) {
        let hook = self
            .transport_before_dispatch_hook
            .lock()
            .expect("transport before_dispatch test hook poisoned")
            .clone();
        if let Some(hook) = hook {
            let call_index = self
                .transport_before_dispatch_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            hook(call_index);
        }
    }

    #[cfg(test)]
    pub(crate) fn configure_evidence_cache_for_tests(
        &mut self,
        max_bytes: usize,
        max_entry_bytes: usize,
    ) {
        self.evidence_cache = std::sync::Arc::new(
            evidence_cache::VersionedEvidenceCache::with_limits(max_bytes, max_entry_bytes),
        );
    }

    /// Canonical preparation has reserved bounded query-only reader capacity.
    /// Ordinary query saturation must not fail cold runtime construction.
    /// Callbacks must not write, nest checkouts, or retain a lease across await.
    #[track_caller]
    pub(crate) fn read_for_preparation<T>(
        &self,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let origin = read_block::ReadOrigin::from_location(std::panic::Location::caller());
        let cache = std::sync::Arc::clone(&self.evidence_cache);
        blocking::at_blocking_boundary(|| {
            self.preparation_readers.with_read_at(origin, |connection| {
                let _cache_guard = evidence_cache::enter_active_cache_before_tx(&cache, connection);
                let tx = connection
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
                let value = f(&tx)?;
                tx.commit()?;
                Ok(value)
            })
        })
    }

    /// Canonical preparation read with an explicit diagnostic label so slow-read
    /// warnings report the preparation cause rather than `unlabelled`.
    #[track_caller]
    pub(crate) fn read_for_preparation_labelled<T>(
        &self,
        label: &'static str,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let origin =
            read_block::ReadOrigin::from_location(std::panic::Location::caller()).with_label(label);
        let cache = std::sync::Arc::clone(&self.evidence_cache);
        blocking::at_blocking_boundary(|| {
            self.preparation_readers.with_read_at(origin, |connection| {
                let _cache_guard = evidence_cache::enter_active_cache_before_tx(&cache, connection);
                let tx = connection
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
                let value = f(&tx)?;
                tx.commit()?;
                Ok(value)
            })
        })
    }

    /// Check a preparation fact without blocking an async worker or requiring
    /// an ordinary reader. Use `read_for_preparation` for multi-query snapshots.
    #[track_caller]
    pub(crate) fn with_preparation_read_async_labeled<T: Send + 'static>(
        &self,
        label: &'static str,
        f: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> impl std::future::Future<Output = Result<T>> + Send + '_ {
        let origin =
            read_block::ReadOrigin::from_location(std::panic::Location::caller()).with_label(label);
        let cache = std::sync::Arc::clone(&self.evidence_cache);
        self.preparation_readers
            .with_read_async_at(origin, move |connection| {
                let _cache_guard = evidence_cache::enter_active_cache_before_tx(&cache, connection);
                f(connection)
            })
    }

    /// Run one short `DEFERRED` read-only transaction on `preparation_readers`
    /// without blocking the calling async worker, capturing `VersionedEvidenceCache`
    /// `read_gen` strictly before `BEGIN DEFERRED`.
    #[cfg_attr(not(test), allow(dead_code))]
    #[track_caller]
    pub(crate) fn read_for_preparation_async_labeled<T: Send + 'static>(
        &self,
        label: &'static str,
        f: impl FnOnce(&rusqlite::Transaction<'_>) -> Result<T> + Send + 'static,
    ) -> impl std::future::Future<Output = Result<T>> + Send + '_ {
        let origin =
            read_block::ReadOrigin::from_location(std::panic::Location::caller()).with_label(label);
        let cache = std::sync::Arc::clone(&self.evidence_cache);
        self.preparation_readers
            .with_read_async_at(origin, move |connection| {
                let _cache_guard = evidence_cache::enter_active_cache_before_tx(&cache, connection);
                let tx = connection
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
                let value = f(&tx)?;
                tx.commit()?;
                Ok(value)
            })
    }

    pub fn protection_status(&self) -> RuntimeDbProtectionStatus {
        self.writer.protection_status()
    }

    pub fn active_reader_lease_snapshot(
        &self,
    ) -> holon_storage::connection::ActiveReaderLeaseSnapshot {
        self.writer.active_reader_lease_snapshot()
    }

    pub fn ordinary_reader_capacity(&self) -> u32 {
        self.readers.capacity()
    }

    pub fn preparation_reader_capacity(&self) -> u32 {
        self.preparation_readers.capacity()
    }

    pub(crate) fn verify_prepared_for_host_handoff(&self) -> Result<()> {
        let status = self.protection_status();
        #[cfg(target_os = "linux")]
        anyhow::ensure!(
            status.state == RuntimeDbProtectionState::Protected,
            "prepared runtime database sidecar protection is not active (state: {:?})",
            status.state
        );
        #[cfg(not(target_os = "linux"))]
        anyhow::ensure!(
            status.state == RuntimeDbProtectionState::Unsupported,
            "prepared runtime database sidecar protection is not ready (state: {:?})",
            status.state
        );
        self.writer.ensure_protected()
    }

    #[cfg(test)]
    pub(crate) fn writer_state_ptr_eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(self.writer.state(), other.writer.state())
    }

    #[cfg(test)]
    pub(crate) fn reader_pools_ptr_eq(&self, other: &Self) -> bool {
        self.readers.same_pool_for_tests(&other.readers)
            && self
                .preparation_readers
                .same_pool_for_tests(&other.preparation_readers)
    }

    pub(crate) fn create_verified_backup(&self, label: &str) -> Result<PathBuf> {
        self.flush_usage_attempts()?;
        holon_storage::maintenance::create_verified_backup(
            self.path(),
            label,
            || self.connection(),
            &storage_diagnostics::DIAGNOSTICS,
        )
    }

    pub fn create_scheduler_recovery_backup(&self) -> Result<PathBuf> {
        self.create_verified_backup("scheduler-recovery")
    }

    pub fn create_agent_relation_backfill_backup(&self) -> Result<PathBuf> {
        self.create_verified_backup("agent-relation-backfill")
    }

    pub fn plan_conversation_input_assignment_rollback(
        &self,
    ) -> Result<ConversationInputAssignmentRollbackReport> {
        let connection = self.connection()?;
        let head = migration_head(&connection)?;
        let target = MIGRATIONS
            .iter()
            .find(|migration| migration.version == CONVERSATION_INPUT_ASSIGNMENT_REPAIR_VERSION - 1)
            .context("missing conversation input assignment rollback target migration")?;
        let (current_version, current_name) = head
            .clone()
            .map(|(version, name)| (version, Some(name)))
            .unwrap_or((0, None));
        let eligible = matches!(
            head.as_ref(),
            Some((version, name))
                if *version == CONVERSATION_INPUT_ASSIGNMENT_REPAIR_VERSION
                    && name == CONVERSATION_INPUT_ASSIGNMENT_REPAIR_NAME
        );
        let reason = (!eligible).then(|| match head {
            Some((version, name)) if version > CONVERSATION_INPUT_ASSIGNMENT_REPAIR_VERSION => {
                format!(
                    "runtime database has newer migration {version} ({name}); refusing to remove v66"
                )
            }
            Some((version, name)) if version == CONVERSATION_INPUT_ASSIGNMENT_REPAIR_VERSION => {
                format!(
                    "migration v66 name mismatch: expected {}, found {name}",
                    CONVERSATION_INPUT_ASSIGNMENT_REPAIR_NAME
                )
            }
            Some((version, name)) => format!(
                "runtime database head is v{version} ({name}); v66 data-only marker is not applied"
            ),
            None => "runtime database has no applied migrations".to_string(),
        });
        Ok(ConversationInputAssignmentRollbackReport {
            apply: false,
            eligible,
            changed: false,
            backup_verified: false,
            database_path: self.path.clone(),
            current_version,
            current_name,
            target_version: target.version,
            target_name: target.name.to_string(),
            backup_path: None,
            reason,
        })
    }

    pub fn apply_conversation_input_assignment_rollback(
        &self,
    ) -> Result<ConversationInputAssignmentRollbackReport> {
        let mut report = self.plan_conversation_input_assignment_rollback()?;
        if !report.eligible {
            bail!(
                "{}",
                report
                    .reason
                    .as_deref()
                    .unwrap_or("runtime database is not eligible for v66 rollback")
            );
        }
        let backup_path =
            self.create_verified_backup("conversation-input-assignment-v66-to-v65")?;
        let backup_head = migration_head(&open_connection(&backup_path)?)?;
        if backup_head
            != Some((
                CONVERSATION_INPUT_ASSIGNMENT_REPAIR_VERSION,
                CONVERSATION_INPUT_ASSIGNMENT_REPAIR_NAME.to_string(),
            ))
        {
            bail!(
                "runtime database backup {} does not preserve the expected v66 marker",
                backup_path.display()
            );
        }
        self.transaction_once(|transaction| {
            let changed = transaction.execute(
                "DELETE FROM schema_migrations WHERE version = ?1 AND name = ?2",
                (
                    CONVERSATION_INPUT_ASSIGNMENT_REPAIR_VERSION,
                    CONVERSATION_INPUT_ASSIGNMENT_REPAIR_NAME,
                ),
            )?;
            if changed != 1 {
                bail!(
                    "expected to remove exactly one v66 conversation input assignment marker, removed {changed}"
                );
            }
            let head = migration_head(transaction)?;
            if head != Some((report.target_version, report.target_name.clone())) {
                bail!(
                    "runtime database head after v66 rollback is {:?}, expected v{} ({})",
                    head,
                    report.target_version,
                    report.target_name
                );
            }
            Ok(())
        })?;
        report.apply = true;
        report.changed = true;
        report.backup_verified = true;
        report.backup_path = Some(backup_path);
        report.current_version = report.target_version;
        report.current_name = Some(report.target_name.clone());
        report.reason = None;
        Ok(report)
    }

    /// Run a transaction, retrying body lock errors only after a confirmed rollback.
    ///
    /// The callback must not control the transaction or perform external effects:
    /// it may run more than once. Failure certainty is available through
    /// [`persistence_certainty`]; an indeterminate result must be reconciled before replay.
    #[track_caller]
    pub fn transaction<T>(&self, f: impl FnMut(&Transaction<'_>) -> Result<T>) -> Result<T> {
        self.writer.append_wait(f)
    }

    #[track_caller]
    pub(crate) fn transaction_with_context<T>(
        &self,
        context: RuntimeDbWriteContext,
        f: impl FnMut(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.writer.append_wait_with_context(context, f)
    }

    #[track_caller]
    pub(crate) fn transaction_with_callback_phases<T>(
        &self,
        context: RuntimeDbWriteContext,
        phases: &WriteCallbackPhases,
        f: impl FnMut(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.writer
            .append_wait_with_callback_phases(context, Some(phases), f)
    }

    #[track_caller]
    pub(crate) fn transaction_once<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.writer.append_wait_once(f)
    }

    #[track_caller]
    pub(crate) fn transaction_once_with_context<T>(
        &self,
        context: RuntimeDbWriteContext,
        f: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.writer.append_wait_once_with_context(context, f)
    }

    /// Run one DEFERRED write-channel transaction. Reads inside the body
    /// hold no SQLite write lock; the first write statement upgrades it. A
    /// stale read snapshot fails the upgrade with `SQLITE_BUSY_SNAPSHOT`
    /// and surfaces as a rolled-back definitely-not-committed error. The
    /// body never retries: bounded retries are the caller's decision.
    #[track_caller]
    pub(crate) fn transaction_deferred_once_with_context<T>(
        &self,
        context: RuntimeDbWriteContext,
        f: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.writer
            .append_wait_deferred_once_with_context(context, f)
    }

    /// Same DEFERRED one-shot attempt as
    /// [`Self::transaction_deferred_once_with_context`], with a callback
    /// phase recorder so the callback can mark its read-to-write upgrade.
    #[track_caller]
    pub(crate) fn transaction_deferred_once_with_callback_phases<T>(
        &self,
        context: RuntimeDbWriteContext,
        phases: &WriteCallbackPhases,
        f: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.writer
            .append_wait_deferred_once_with_callback_phases(context, Some(phases), f)
    }

    /// Run a DEFERRED attempt first when phase attribution is requested, then
    /// fall back to the immediate path if the attempt rolled back on SQLite
    /// lock contention.
    ///
    /// A DEFERRED transaction whose read prefix loses the read-to-write
    /// upgrade race fails with `SQLITE_BUSY` (5) or `SQLITE_BUSY_SNAPSHOT`
    /// (517). SQLite does not invoke the busy handler for that upgrade, so the
    /// deferred attempt cannot wait for the competing writer. The immediate
    /// path owns that wait and its bounded retry policy; the callback is safe
    /// to replay because the rejected attempt is definitely not committed.
    #[track_caller]
    pub(crate) fn transaction_deferred_first_with_callback_phases<T>(
        &self,
        context: RuntimeDbWriteContext,
        phases: Option<&WriteCallbackPhases>,
        mut f: impl FnMut(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        let Some(phases) = phases else {
            return self.transaction_with_context(context, f);
        };
        match self
            .transaction_deferred_once_with_callback_phases(context.clone(), phases, |tx| f(tx))
        {
            Ok(value) => Ok(value),
            Err(error) if deferred_write_should_retry_immediate(&error) => {
                tracing::debug!(
                    operation = context.operation(),
                    "deferred write raced a concurrent writer; retrying on the immediate path"
                );
                self.transaction_with_callback_phases(context, phases, f)
            }
            Err(error) => Err(error),
        }
    }

    /// Completion and operator abort must read back and fence plain BUSY before
    /// replaying. Keep the existing snapshot-to-immediate fallback, but do
    /// not let that fallback replay the callback itself on ordinary BUSY.
    #[track_caller]
    pub(crate) fn transaction_for_runtime_retried_settlement<T>(
        &self,
        context: RuntimeDbWriteContext,
        phases: &WriteCallbackPhases,
        mut f: impl FnMut(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        match self.transaction_deferred_once_with_callback_phases(context.clone(), phases, &mut f) {
            Err(error)
                if persistence::sqlite_extended_code(&error)
                    != Some(rusqlite::ffi::SQLITE_BUSY)
                    && deferred_write_should_retry_immediate(&error) =>
            {
                self.writer
                    .append_wait_once_with_callback_phases(context, Some(phases), f)
            }
            result => result,
        }
    }

    #[track_caller]
    #[cfg(test)]
    pub(crate) fn recovery_transaction_once<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T>,
    ) -> Result<T> {
        self.recovery_transaction_once_with_phases(|tx, _| f(tx))
    }

    #[track_caller]
    pub(crate) fn recovery_transaction_once_with_phases<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>, &WriteCallbackPhases) -> Result<T>,
    ) -> Result<T> {
        let phases = WriteCallbackPhases::default();
        self.writer.append_wait_once_with_callback_phases(
            RuntimeDbWriteContext::sync("runtime_db.input_recovery", "input_mutation_receipts"),
            Some(&phases),
            |tx| f(tx, &phases),
        )
    }

    /// Enqueue a background transaction. Success means queue acceptance, not commit.
    #[track_caller]
    pub fn append(
        &self,
        f: impl for<'transaction> Fn(&Transaction<'transaction>) -> Result<()> + Send + 'static,
    ) -> Result<()> {
        self.writer.append(f)
    }

    #[cfg(test)]
    pub(crate) fn flush_background_writes_for_tests(&self) -> Result<()> {
        self.writer.flush_background_writes_for_tests()
    }

    pub fn current_schema_version(&self) -> Result<i64> {
        let connection = self.connection()?;
        current_schema_version(&connection)
    }

    pub fn retired_scheduler_cleanup_inventory(&self) -> Result<RetiredSchedulerCleanupInventory> {
        let connection = self.connection()?;
        retired_scheduler_cleanup::retired_scheduler_cleanup_inventory(&connection)
    }

    pub fn apply_retired_scheduler_cleanup_fallback(
        &self,
        agent_id: &str,
    ) -> Result<RetiredSchedulerFallbackResult> {
        self.apply_retired_scheduler_cleanup_fallbacks(&[agent_id.to_string()])
            .map(|mut results| {
                results
                    .pop()
                    .expect("one fallback result is returned for one agent")
            })
    }

    pub fn apply_retired_scheduler_cleanup_fallbacks(
        &self,
        agent_ids: &[String],
    ) -> Result<Vec<RetiredSchedulerFallbackResult>> {
        self.apply_retired_scheduler_cleanup_fallbacks_inner(agent_ids, None)
    }

    pub fn apply_retired_scheduler_cleanup_fallbacks_with_maintenance(
        &self,
        agent_ids: &[String],
        maintenance: &OfflineInputMaintenance<'_>,
    ) -> Result<Vec<RetiredSchedulerFallbackResult>> {
        self.apply_retired_scheduler_cleanup_fallbacks_inner(agent_ids, Some(maintenance))
    }

    fn apply_retired_scheduler_cleanup_fallbacks_inner(
        &self,
        agent_ids: &[String],
        maintenance: Option<&OfflineInputMaintenance<'_>>,
    ) -> Result<Vec<RetiredSchedulerFallbackResult>> {
        self.transaction(|tx| {
            agent_ids
                .iter()
                .map(|agent_id| {
                    retired_scheduler_cleanup::apply_retired_scheduler_cleanup_fallback(
                        tx,
                        self,
                        agent_id,
                        maintenance,
                    )
                })
                .collect()
        })
    }

    pub fn work_items(&self) -> WorkItemRepository<'_> {
        WorkItemRepository { db: self }
    }

    pub fn tasks(&self) -> TaskRepository<'_> {
        TaskRepository { db: self }
    }

    pub fn external_triggers(&self) -> ExternalTriggerRepository<'_> {
        ExternalTriggerRepository { db: self }
    }

    pub fn wait_conditions(&self) -> WaitConditionRepository<'_> {
        WaitConditionRepository { db: self }
    }

    pub fn queue_entries(&self) -> QueueEntryRepository<'_> {
        QueueEntryRepository { db: self }
    }

    pub fn timers(&self) -> TimerRepository<'_> {
        TimerRepository { db: self }
    }

    pub fn turn_records(&self) -> TurnRecordRepository<'_> {
        TurnRecordRepository { db: self }
    }

    pub fn conversation(&self) -> ConversationRepository<'_> {
        ConversationRepository {
            db: self,
            expected_incarnation: None,
        }
    }

    pub fn content_reports(&self) -> ContentReportRepository<'_> {
        ContentReportRepository { db: self }
    }

    pub fn messages(&self) -> MessageRepository<'_> {
        MessageRepository { db: self }
    }

    pub fn transcript_entries(&self) -> TranscriptRepository<'_> {
        TranscriptRepository { db: self }
    }

    pub fn evidence(&self) -> EvidenceRepository<'_> {
        EvidenceRepository { db: self }
    }

    pub fn audit_events(&self) -> AuditEventSink<'_> {
        AuditEventSink { db: self }
    }

    pub fn authentication(&self) -> AuthenticationRepository<'_> {
        AuthenticationRepository { db: self }
    }

    pub fn agent_states(&self) -> AgentStateRepository<'_> {
        AgentStateRepository { db: self }
    }

    pub fn workspace_entries(&self) -> WorkspaceEntryRepository<'_> {
        WorkspaceEntryRepository { db: self }
    }

    pub fn workspace_occupancies(&self) -> WorkspaceOccupancyRepository<'_> {
        WorkspaceOccupancyRepository { db: self }
    }

    pub fn execution_root_entries(&self) -> ExecutionRootEntryRepository<'_> {
        ExecutionRootEntryRepository { db: self }
    }

    pub fn agent_identities(&self) -> AgentIdentityRepository<'_> {
        AgentIdentityRepository { db: self }
    }

    pub fn agent_canonical_relations(&self) -> AgentCanonicalRelationRepository<'_> {
        AgentCanonicalRelationRepository { db: self }
    }

    pub fn agent_bootstraps(&self) -> AgentBootstrapRepository<'_> {
        AgentBootstrapRepository { db: self }
    }

    pub fn agent_deletions(&self) -> AgentDeletionRepository<'_> {
        AgentDeletionRepository { db: self }
    }

    pub fn agent_message_deliveries(&self) -> AgentMessageDeliveryRepository<'_> {
        AgentMessageDeliveryRepository { db: self }
    }

    pub fn work_item_delegations(&self) -> WorkItemDelegationRepository<'_> {
        WorkItemDelegationRepository { db: self }
    }

    pub fn work_item_continuations(&self) -> WorkItemContinuationRepository<'_> {
        WorkItemContinuationRepository { db: self }
    }

    pub fn context_episodes(&self) -> ContextEpisodeRepository<'_> {
        ContextEpisodeRepository { db: self }
    }

    pub fn operator_notifications(&self) -> OperatorNotificationRepository<'_> {
        OperatorNotificationRepository { db: self }
    }

    pub fn operator_transport_bindings(&self) -> OperatorTransportBindingRepository<'_> {
        OperatorTransportBindingRepository { db: self }
    }

    pub fn operator_delivery_records(&self) -> OperatorDeliveryRepository<'_> {
        OperatorDeliveryRepository { db: self }
    }

    pub fn runtime_index_outbox(&self) -> RuntimeIndexOutboxRepository<'_> {
        RuntimeIndexOutboxRepository { db: self }
    }

    pub fn migrate(&self) -> Result<()> {
        let _lock = RuntimeDbLock::lock(&self.lock_path)?;
        self.migrate_under_lock()
    }

    fn migrate_under_lock(&self) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("creating runtime db directory {}", parent.display()))?;
        }
        self.migrate_under_lock_observed(None, None, None)
    }

    fn migrate_under_lock_observed(
        &self,
        scope: Option<&crate::startup::StartupPhase>,
        call_site: Option<RuntimeDbStartupCallSite>,
        open_lock_span: Option<crate::startup::StartupChildPhase>,
    ) -> Result<()> {
        let acquired = (|| {
            let turn = self.writer.wait_turn()?;
            let connection = self
                .writer
                .connection_mutex()
                .lock()
                .map_err(|_| anyhow!("runtime db writer mutex poisoned"))?;
            Ok((turn, connection))
        })();
        if let Some(span) = open_lock_span {
            if acquired.is_err() {
                span.counters().add_failed(1);
            }
            span.finish(&acquired);
        }
        let (_turn, mut connection) = acquired?;

        // Cross-version backup and individual migrations already log their own
        // durations; wrap them once under `schema_migrate` to avoid double-counting.
        let schema_span = scope
            .zip(call_site)
            .map(|(scope, site)| scope.child_counted(site.schema_migrate()));
        let schema_result = (|| -> Result<holon_storage::migrations::MigrationRunSummary> {
            self.backup_before_cross_version_upgrade(&connection)?;
            configure_new_database_auto_vacuum(&connection)?;
            configure_persistent_database(&connection)?;
            migrations::migrate_observed(&mut connection)
        })();
        if let Some(span) = schema_span {
            if let Some(counters) = span.counters() {
                match &schema_result {
                    Ok(summary) if summary.applied > 0 => {
                        counters.add_candidates(summary.applied);
                    }
                    Ok(_) => {
                        counters.add_skipped(1);
                    }
                    Err(_) => {
                        counters.add_failed(1);
                    }
                }
            }
            span.finish(&schema_result);
        }
        schema_result?;

        let legacy_dispatch_span = scope
            .zip(call_site)
            .map(|(scope, site)| scope.child(site.legacy_dispatch_backfill()));
        let legacy_dispatch_result =
            migrations::ensure_legacy_dispatch_seals_backfilled(&mut connection);
        if let Some(span) = legacy_dispatch_span {
            if legacy_dispatch_result.is_err() {
                span.counters().add_failed(1);
            }
            span.finish(&legacy_dispatch_result);
        }
        legacy_dispatch_result?;

        let metadata_compat_span = scope
            .zip(call_site)
            .map(|(scope, site)| scope.child(site.metadata_compat()));
        let metadata_compat_result = (|| -> Result<()> {
            ensure_runtime_identity_metadata(&connection)?;
            backfill_wait_condition_payload_columns(&connection)?;
            backfill_work_item_recheck_columns(&connection)?;
            Ok(())
        })();
        if let Some(span) = metadata_compat_span {
            if metadata_compat_result.is_err() {
                span.counters().add_failed(1);
            }
            span.finish(&metadata_compat_result);
        }
        metadata_compat_result?;

        let observer_span = scope
            .zip(call_site)
            .map(|(scope, site)| scope.child(site.observer_verify()));
        let observer_result = observer_sync::verify_observer_sync_foundations(&mut connection);
        if let Some(span) = observer_span {
            if observer_result.is_err() {
                span.counters().add_failed(1);
            }
            span.finish(&observer_result);
        }
        observer_result?;
        Ok(())
    }

    /// Under the migration lock, before even changing persistent pragmas.
    fn backup_before_cross_version_upgrade(&self, connection: &Connection) -> Result<()> {
        let started = std::time::Instant::now();
        let plan = holon_storage::migrations::inspect_upgrade(connection)?;
        let result = if plan.verified_backup {
            self.create_verified_backup(SCHEMA_UPGRADE_BACKUP_LABEL)
                .map(Some)
        } else {
            Ok(None)
        };
        tracing::info!(
            from_schema_version = plan.current,
            to_schema_version = max_known_migration_version(),
            strategy = if plan.verified_backup {
                "verified"
            } else {
                "skip"
            },
            reason = plan.reason,
            duration_ms = started.elapsed().as_millis(),
            success = result.is_ok(),
            "runtime database upgrade backup strategy"
        );
        let Some(backup_path) = result? else {
            return Ok(());
        };
        let pruned = holon_storage::maintenance::prune_verified_backups(
            &self.path,
            SCHEMA_UPGRADE_BACKUP_LABEL,
            SCHEMA_UPGRADE_BACKUP_RETENTION,
        );
        tracing::info!(
            backup_path = %backup_path.display(),
            from_schema_version = plan.current,
            to_schema_version = max_known_migration_version(),
            pruned_backups = pruned.len(),
            "created verified runtime database backup before schema upgrade"
        );
        Ok(())
    }

    pub fn event_log_epoch(&self) -> Result<String> {
        self.with_read(|connection| {
            connection
                .query_row(
                    "SELECT value FROM runtime_metadata WHERE key = 'event_log_epoch'",
                    [],
                    |row| row.get(0),
                )
                .context("runtime event-log epoch is missing")
        })
    }

    /// Stable public identity of this runtime installation. Survives
    /// restarts and ordinary reopens; a replaced or rebuilt database mints a
    /// new one. Not a secret.
    pub fn runtime_id(&self) -> Result<String> {
        self.with_read(|connection| Self::runtime_id_on(connection))
    }

    pub(crate) fn runtime_id_for_preparation(&self) -> Result<String> {
        self.read_for_preparation(|tx| Self::runtime_id_on(tx))
    }

    fn runtime_id_on(connection: &Connection) -> Result<String> {
        connection
            .query_row(
                "SELECT value FROM runtime_metadata WHERE key = 'runtime_id'",
                [],
                |row| row.get(0),
            )
            .context("runtime installation id is missing")
    }

    /// Monotone visibility policy generation. Bumping it rotates every
    /// derived `visibility_scope_id` without touching the event-log epoch.
    pub fn visibility_policy_generation(&self) -> Result<u64> {
        self.with_read(|connection| {
            let value: String = connection
                .query_row(
                    "SELECT value FROM runtime_metadata WHERE key = 'visibility_policy_generation'",
                    [],
                    |row| row.get(0),
                )
                .context("visibility policy generation is missing")?;
            value
                .parse()
                .with_context(|| format!("invalid visibility policy generation {value}"))
        })
    }
}

/// SQLite `SQLITE_BUSY` families: plain `SQLITE_BUSY` (5),
/// `SQLITE_BUSY_SNAPSHOT` (517), and the other extended busy codes. A DEFERRED
/// transaction's first write returns plain `SQLITE_BUSY` immediately when
/// another connection already holds the write lock, and
/// `SQLITE_BUSY_SNAPSHOT` when the read snapshot is stale. Neither invokes the
/// busy handler; the attempt is rolled back and callers own the bounded retry
/// decision.
///
/// `SQLITE_LOCKED` (6) is deliberately excluded: it reports a conflicting
/// table lock, usually within the same connection, that waiting cannot clear.
pub(crate) fn is_sqlite_busy(error: &anyhow::Error) -> bool {
    error.chain().any(|source| {
        source
            .downcast_ref::<rusqlite::Error>()
            .is_some_and(|failure| {
                failure
                    .sqlite_error()
                    .is_some_and(|sqlite| sqlite.code == rusqlite::ffi::ErrorCode::DatabaseBusy)
            })
    })
}

/// A DEFERRED attempt that rolled back on SQLite lock contention can be
/// replayed on the immediate path. A retryable, definitely-not-committed
/// storage rejection must not become a terminal turn failure.
pub(crate) fn deferred_write_should_retry_immediate(error: &anyhow::Error) -> bool {
    persistence_certainty(error) == Some(PersistenceCertainty::DefinitelyNotCommitted)
        && is_sqlite_busy(error)
}

fn ensure_runtime_identity_metadata(connection: &Connection) -> Result<()> {
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    connection.execute(
        "INSERT OR IGNORE INTO runtime_metadata (key, value, created_at, updated_at)
         VALUES ('event_log_epoch', ?1, ?2, ?2)",
        rusqlite::params![crate::ids::event_log_epoch_id(), now],
    )?;
    connection.execute(
        "INSERT OR IGNORE INTO runtime_metadata (key, value, created_at, updated_at)
         VALUES ('runtime_id', ?1, ?2, ?2)",
        rusqlite::params![crate::ids::runtime_installation_id(), now],
    )?;
    connection.execute(
        "INSERT OR IGNORE INTO runtime_metadata (key, value, created_at, updated_at)
         VALUES ('visibility_policy_generation', '0', ?1, ?1)",
        rusqlite::params![now],
    )?;
    connection.execute(
        "INSERT OR IGNORE INTO runtime_metadata (key, value, created_at, updated_at)
         VALUES ('conversation_cursor_signing_key', ?1, ?2, ?2)",
        rusqlite::params![crate::ids::capability_id("conversation_cursor"), now],
    )?;
    Ok(())
}

fn migration_head(connection: &Connection) -> Result<Option<(i64, String)>> {
    connection
        .query_row(
            "SELECT version, name
             FROM schema_migrations
             ORDER BY version DESC
             LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(Into::into)
}

#[cfg(any(test, feature = "http-test-support"))]
pub(crate) mod temp_fixture;
