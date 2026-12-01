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

/// Remove v125's schema before a test rewinds a fully migrated fixture's ledger.
#[cfg(test)]
pub(crate) fn rewind_canonical_work_schema_for_test(connection: &Connection) -> Result<()> {
    connection.execute_batch(
        "DROP VIEW input_evidence_seed_membership;
         ALTER TABLE input_evidence_eligibility DROP COLUMN normalized_revision_marker;
         DROP TRIGGER work_item_pending_seed_invalidate;
         DROP TRIGGER wait_condition_pending_seed_invalidate;
         DROP TRIGGER work_frame_pending_seed_invalidate;
         ALTER TABLE work_items DROP COLUMN work_pending_seed_id;
         ALTER TABLE work_items DROP COLUMN work_publication_revision;
         ALTER TABLE work_items DROP COLUMN identity_incarnation;
         ALTER TABLE wait_conditions DROP COLUMN work_pending_seed_id;
         ALTER TABLE wait_conditions DROP COLUMN work_publication_revision;
         ALTER TABLE wait_conditions DROP COLUMN identity_incarnation;
         ALTER TABLE work_item_continuations DROP COLUMN work_pending_seed_id;
         ALTER TABLE work_item_continuations DROP COLUMN work_publication_revision;
         ALTER TABLE work_item_continuations DROP COLUMN identity_incarnation;
         DROP TABLE work_seed_members;
         DROP TABLE work_seed_captures;
         DROP TABLE work_prune_tombstones;",
    )?;
    connection.execute_batch(holon_storage::schema::INPUT_EVIDENCE_SCHEMA)?;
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
        RuntimeBackfill::CurrentRead => {
            super::episode_snapshot::current_upgrade::capture_tx(transaction)?;
        }
        RuntimeBackfill::DispatchMemory => {
            super::dispatch_memory::capture_legacy_dispatches_at_upgrade_tx(transaction)?;
        }
    }
    Ok(())
}
