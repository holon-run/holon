//! Runtime qualification hooks for SQLite schema upgrades.
use anyhow::Result;
use chrono::Utc;
use holon_storage::migrations::{self, RuntimeBackfill};
use rusqlite::{Connection, Transaction};

pub use migrations::Migration;
pub(crate) use migrations::*;

#[cfg(test)]
pub(crate) fn apply_migration(connection: &mut Connection, migration: &Migration) -> Result<()> {
    migrations::apply_migration(connection, migration, apply_runtime_backfill)
}

/// Undo the CurrentRead, Scheduling ownership and ACP request schema in legacy fixtures.
#[cfg(test)]
pub(crate) fn rewind_post_v126_schema_for_test(connection: &Connection) -> Result<()> {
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

fn apply_runtime_backfill(transaction: &Transaction<'_>, step: RuntimeBackfill) -> Result<()> {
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
        RuntimeBackfill::DispatchMemory => {
            super::dispatch_memory::capture_legacy_dispatches_at_upgrade_tx(transaction)?;
        }
    }
    Ok(())
}
