//! Runtime qualification hooks for SQLite schema upgrades.
use anyhow::Result;
use chrono::Utc;
use holon_storage::migrations::{self, RuntimeBackfill};
use rusqlite::{Connection, Transaction};

#[path = "input_evidence_ownership_repair.rs"]
mod input_evidence_ownership_repair;
#[path = "input_evidence_ownership_upgrade.rs"]
mod input_evidence_ownership_upgrade;

pub(crate) use migrations::*;
pub use migrations::{
    Migration, RETIRED_SHADOW_QUALIFICATION_TABLES, RETIRED_SHADOW_QUALIFICATION_VIEWS,
    STORAGE_DOMAINS_RETIREMENT_VERSION,
};

#[cfg(test)]
pub(crate) fn apply_migration(connection: &mut Connection, migration: &Migration) -> Result<()> {
    migrations::apply_migration(connection, migration, apply_runtime_backfill)
}

#[cfg(test)]
pub(crate) fn recreate_retired_pre_v133_tables_for_test(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        r#"
CREATE TABLE IF NOT EXISTS storage_domains (
  domain TEXT PRIMARY KEY,
  schema_version INTEGER NOT NULL,
  import_status TEXT NOT NULL,
  canonical_source TEXT NOT NULL,
  source_checkpoint_json TEXT,
  imported_at TEXT,
  updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_storage_domains_import_status
  ON storage_domains(import_status);
"#,
    )?;
    for ddl in [
        holon_storage::schema::INPUT_EVIDENCE_SCHEMA,
        holon_storage::schema::INPUT_NATIVE_BIRTH_SCHEMA,
        holon_storage::schema::CURRENT_READ_WRITES_SCHEMA,
        holon_storage::schema::WORK_DOMAIN_SCHEMA,
        holon_storage::schema::TASK_DOMAIN_SCHEMA,
        holon_storage::schema::SCHEDULING_SCHEMA,
    ] {
        let idempotent = ddl
            .replace("CREATE TABLE IF NOT EXISTS ", "CREATE TABLE ")
            .replace("CREATE TABLE ", "CREATE TABLE IF NOT EXISTS ")
            .replace("CREATE UNIQUE INDEX IF NOT EXISTS ", "CREATE UNIQUE INDEX ")
            .replace("CREATE UNIQUE INDEX ", "CREATE UNIQUE INDEX IF NOT EXISTS ")
            .replace("CREATE INDEX IF NOT EXISTS ", "CREATE INDEX ")
            .replace("CREATE INDEX ", "CREATE INDEX IF NOT EXISTS ")
            .replace("CREATE VIEW IF NOT EXISTS ", "CREATE VIEW ")
            .replace("CREATE VIEW ", "CREATE VIEW IF NOT EXISTS ");
        connection.execute_batch(&idempotent)?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn rewind_canonical_task_schema_for_test(connection: &Connection) -> Result<()> {
    recreate_retired_pre_v133_tables_for_test(connection)?;
    let installed: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='task_prune_tombstones')",
        [],
        |r| r.get(0),
    )?;
    if installed {
        connection.execute_batch(
            "DROP TABLE task_prune_tombstones;
             DROP INDEX idx_messages_task_output_source;
             DROP INDEX idx_input_evidence_prune_transcript_turn;
             ALTER TABLE input_evidence_prune_tombstones DROP COLUMN related_turn_id;
             DROP INDEX idx_tasks_task_birth;
             DROP INDEX idx_tasks_task_scope;
             DROP INDEX idx_task_result_settlements_task_scope;
             ALTER TABLE tasks DROP COLUMN task_birth_seq;
             ALTER TABLE tasks DROP COLUMN task_publication_revision;
             ALTER TABLE tasks DROP COLUMN identity_incarnation;
             ALTER TABLE task_result_settlements DROP COLUMN task_publication_revision;
             ALTER TABLE task_result_settlements DROP COLUMN identity_incarnation;",
        )?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn rewind_canonical_input_evidence_schema_for_test(
    connection: &Connection,
) -> Result<()> {
    rewind_canonical_task_schema_for_test(connection)?;
    // Some callers prepare the old cut directly rather than starting from the
    // latest released fixture.
    let installed: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='input_evidence_prune_tombstones')",
        [],
        |r| r.get(0),
    )?;
    if installed {
        connection.execute_batch(
            "DROP INDEX idx_tool_executions_input_evidence_recent;
             DROP INDEX idx_transcript_entries_input_evidence_recent;
             DROP INDEX idx_transcript_entries_input_evidence_turn;",
        )?;
        connection.execute("DROP TABLE input_evidence_ownership_audit", [])?;
        connection.execute("DROP TABLE input_evidence_prune_tombstones", [])?;
        for (_, table, _) in input_evidence_ownership_upgrade::TABLES {
            connection.execute_batch(&format!(
                "DROP INDEX idx_{table}_input_evidence_scope;
                 ALTER TABLE {table} DROP COLUMN input_evidence_birth_seq;
                 ALTER TABLE {table} DROP COLUMN input_evidence_revision;
                 ALTER TABLE {table} DROP COLUMN identity_incarnation;",
            ))?;
        }
    }
    Ok(())
}

/// Remove schema objects added after v134; the fixture owns the ledger rewind.
/// Keep this in sync with later migrations that add schema objects.
#[cfg(test)]
pub(crate) fn rewind_queue_disposition_schema_for_test(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "DROP TABLE task_worktree_settlements;
         DROP TRIGGER queue_dispatch_order_insert;
         DROP TRIGGER queue_dispatch_order_update;
         DROP TRIGGER queue_dispatch_order_finish;
         DROP TRIGGER queue_dispatch_order_delete;
         DROP VIEW queue_dispatch_order_source;
         DROP TABLE queue_dispatch_order;
         DROP TABLE queue_message_dispositions;",
    )?;
    Ok(())
}

/// Undo the InputEvidence, CurrentRead, Scheduling and ACP request schema in legacy fixtures.
#[cfg(test)]
pub(crate) fn rewind_post_v126_schema_for_test(connection: &Connection) -> Result<()> {
    rewind_queue_disposition_schema_for_test(connection)?;
    rewind_canonical_input_evidence_schema_for_test(connection)?;
    connection.execute_batch(
        "DROP INDEX idx_queue_entries_current_scope_status;
         DROP INDEX idx_queue_entries_current_scope_revision;
         DROP INDEX idx_audit_events_current_scope_seq;
         DROP INDEX idx_audit_events_current_scope_canonical_kind_seq;
         DROP INDEX idx_audit_events_current_scope_revision;
         ALTER TABLE queue_entries DROP COLUMN current_read_revision;
         ALTER TABLE queue_entries DROP COLUMN identity_incarnation;
         ALTER TABLE audit_events DROP COLUMN current_read_revision;
         ALTER TABLE audit_events DROP COLUMN identity_incarnation;
         DROP TABLE current_read_prune_tombstones;
         ALTER TABLE timers DROP COLUMN scheduling_publication_revision;
         ALTER TABLE timers DROP COLUMN identity_incarnation;
         ALTER TABLE timer_wakes DROP COLUMN scheduling_publication_revision;
         ALTER TABLE timer_wakes DROP COLUMN identity_incarnation;
         ALTER TABLE external_triggers DROP COLUMN scheduling_publication_revision;
         ALTER TABLE external_triggers DROP COLUMN identity_incarnation;
         DROP TABLE scheduling_prune_tombstones;
         DROP TABLE acp_model_requests;",
    )?;
    Ok(())
}

/// Remove schema changes after v125; the fixture owns the ledger rewind.
#[cfg(test)]
pub(crate) fn rewind_to_v125_schema_for_test(connection: &Connection) -> Result<()> {
    rewind_post_v126_schema_for_test(connection)?;
    connection.execute_batch(
        "DROP TABLE provider_recovery_successors;
         DROP TABLE provider_recovery_budget_baselines;",
    )?;
    Ok(())
}

/// Remove v125's schema before a test rewinds a fully migrated fixture's ledger.
#[cfg(test)]
pub(crate) fn rewind_canonical_work_schema_for_test(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "ALTER TABLE work_items DROP COLUMN work_publication_revision;
         ALTER TABLE work_items DROP COLUMN identity_incarnation;
         ALTER TABLE wait_conditions DROP COLUMN work_publication_revision;
         ALTER TABLE wait_conditions DROP COLUMN identity_incarnation;
         ALTER TABLE work_item_continuations DROP COLUMN work_publication_revision;
         ALTER TABLE work_item_continuations DROP COLUMN identity_incarnation;
         DROP TABLE work_prune_tombstones;",
    )?;
    Ok(())
}

pub(super) fn migrate(connection: &mut Connection) -> Result<()> {
    migrations::migrate(connection, apply_runtime_backfill)
}

/// Seals current dispatches that the fixed v99 upgrade could not seal because a
/// clean shutdown had already cleared the State run (#4445). Runs after schema
/// migration and before agent recovery on every open; the routine is
/// idempotent and proves each address from the migrated database alone.
pub(super) fn backfill_legacy_dispatch_seals(connection: &mut Connection) -> Result<()> {
    let transaction = connection.transaction()?;
    let inserted = super::dispatch_memory::backfill_legacy_dispatch_seals_tx(&transaction)?;
    transaction.commit()?;
    if inserted > 0 {
        tracing::info!(
            inserted,
            "sealed legacy current dispatches missed by the fixed v99 upgrade"
        );
    }
    Ok(())
}

fn apply_runtime_backfill(transaction: &Transaction<'_>, step: RuntimeBackfill<'_>) -> Result<()> {
    match step {
        RuntimeBackfill::EpisodeContinuity => {
            super::episode_snapshot::capture_episode_continuity_upgrade_tx(
                transaction,
                Utc::now(),
            )?;
        }
        RuntimeBackfill::InputEvidence => {
            super::input_evidence_snapshot::capture_input_evidence_upgrade_tx(
                transaction,
                Utc::now(),
            )?;
        }
        RuntimeBackfill::WorkDomain => {
            super::work_snapshot::capture_work_domain_upgrade_tx(transaction)?;
        }
        RuntimeBackfill::CanonicalWorkOwnership => {
            super::work_snapshot::backfill_canonical_work_ownership_tx(transaction)?;
            migrations::backfill_work_item_blocker_wait_provenance_tx(transaction)?;
            super::input_evidence_snapshot::work_execution_upgrade::normalize_tx(transaction)?;
        }
        RuntimeBackfill::TaskDomain => {
            super::task_snapshot::capture_task_domain_upgrade_tx(transaction)?;
            super::task_snapshot::capture_status_sources_upgrade_tx(transaction)?;
        }
        RuntimeBackfill::Scheduling => {
            super::scheduling_snapshot::consume_scheduling_upgrade_tx(transaction)?;
        }
        RuntimeBackfill::CanonicalSchedulingOwnership => {
            super::scheduling_snapshot::backfill_canonical_scheduling_ownership_tx(transaction)?;
        }
        RuntimeBackfill::CanonicalCurrentReadOwnership => {
            super::episode_snapshot::current_upgrade::backfill_tx(transaction)?;
        }
        RuntimeBackfill::CanonicalInputEvidenceOwnership => {
            input_evidence_ownership_upgrade::backfill_tx(transaction)?;
        }
        RuntimeBackfill::CanonicalTaskOwnership => {
            super::task_ownership_upgrade::backfill_tx(transaction)?;
        }
        RuntimeBackfill::RepairInputEvidenceOwnership => {
            input_evidence_ownership_repair::backfill_tx(transaction)?;
        }
        RuntimeBackfill::RetireShadowQualificationTables(progress) => {
            input_evidence_ownership_repair::reclaim_before_shadow_drop_tx(transaction, progress)?;
        }
        RuntimeBackfill::DispatchMemory => {
            super::dispatch_memory::capture_legacy_dispatches_at_upgrade_tx(transaction)?;
        }
    }
    Ok(())
}
