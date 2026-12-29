//! Runtime qualification hooks for SQLite schema upgrades.
use anyhow::{Context, Result};
use chrono::Utc;
use holon_storage::migrations::{self, RuntimeBackfill};
use rusqlite::{Connection, Transaction};
use serde_json::json;

#[path = "input_evidence_ownership_repair.rs"]
mod input_evidence_ownership_repair;
#[path = "input_evidence_ownership_upgrade.rs"]
mod input_evidence_ownership_upgrade;

pub(crate) use migrations::*;
pub use migrations::{
    Migration, RETIRED_DEAD_LEGACY_TABLES, RETIRED_SHADOW_QUALIFICATION_TABLES,
    RETIRED_SHADOW_QUALIFICATION_VIEWS, STORAGE_DOMAINS_RETIREMENT_VERSION,
};

#[cfg(test)]
pub(crate) fn apply_migration(connection: &mut Connection, migration: &Migration) -> Result<()> {
    migrations::apply_migration(connection, migration, |tx, step| {
        apply_runtime_backfill(tx, step, &mut EvidencePass::default())
    })
}

#[cfg(test)]
pub(crate) fn recreate_retired_pre_v133_tables_for_test(connection: &Connection) -> Result<()> {
    rewind_private_projection_columns_for_test(connection)?;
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

// Older backfills read the owner tag even for empty tables. Restore it on
// fixtures rewound from v152, without changing already historical schemas.
#[cfg(test)]
pub(crate) fn rewind_private_projection_columns_for_test(connection: &Connection) -> Result<()> {
    let mut rewound = false;
    for table in [
        "task_domain_current",
        "work_domain_current",
        "scheduling_domain_current",
        "work_domain_wait_edges",
        "work_domain_result_heads",
        "task_prune_tombstones",
        "work_prune_tombstones",
        "scheduling_prune_tombstones",
        "current_read_prune_tombstones",
    ] {
        let collapsed: bool = connection.query_row(
            "SELECT count(*) > 0 AND count(*) FILTER (WHERE name='identity_incarnation')=0
             FROM pragma_table_info(?1)",
            [table],
            |row| row.get(0),
        )?;
        if collapsed {
            connection.execute_batch(&format!(
                "ALTER TABLE {table} ADD COLUMN identity_incarnation INTEGER NOT NULL DEFAULT 1;
                 UPDATE {table} SET identity_incarnation=(
                    SELECT coalesce(json_extract(payload_json,'$.incarnation'),1)
                    FROM agent_identities WHERE agent_id={table}.agent_id
                 );"
            ))?;
            rewound = true;
        }
    }
    if rewound {
        connection.execute_batch(
            "UPDATE runtime_sequences SET scope_key=(
               SELECT coalesce(json_extract(payload_json,'$.incarnation'),1)||':'||agent_id
               FROM agent_identities WHERE agent_id=runtime_sequences.scope_key
             ) WHERE domain IN ('task_birth','input_evidence_birth');",
        )?;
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
            "DROP INDEX IF EXISTS idx_tool_executions_cache_header;
             DROP INDEX IF EXISTS idx_messages_input_trusted_operator_scope;
             DROP INDEX idx_tool_executions_input_evidence_recent;
             DROP INDEX idx_transcript_entries_input_evidence_recent;
             DROP INDEX idx_transcript_entries_input_evidence_turn;",
        )?;
        connection.execute("DROP TABLE IF EXISTS input_evidence_ownership_audit", [])?;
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
    rewind_private_projection_columns_for_test(connection)?;
    connection.execute_batch(
        "DROP TABLE deletion_resources;
         DROP TABLE deletion_handoffs;
         DROP INDEX IF EXISTS idx_audit_events_execution_recovered;
         DROP INDEX IF EXISTS idx_startup_tombstone_exceptions;
         DROP TABLE IF EXISTS acp_profile_model_choices;
         DROP TABLE task_worktree_settlements;
         DROP TRIGGER queue_dispatch_order_insert;
         DROP TRIGGER queue_dispatch_order_update;
         DROP TRIGGER queue_dispatch_order_finish;
         DROP TRIGGER queue_dispatch_order_delete;
         DROP VIEW queue_dispatch_order_source;
         DROP TABLE queue_dispatch_order;
        DROP TABLE queue_message_dispositions;
        DROP TABLE IF EXISTS queue_injection_requests;
        DROP INDEX IF EXISTS idx_tool_executions_pending_candidates;
        DROP INDEX IF EXISTS idx_tasks_nonterminal;
        DROP INDEX IF EXISTS idx_turn_records_nonterminal;
        DROP INDEX IF EXISTS idx_agent_states_workspace_usage_candidates;
        DROP INDEX IF EXISTS idx_execution_root_entries_workspace_active;
        DROP INDEX IF EXISTS idx_execution_root_entries_registrar;
        DROP INDEX IF EXISTS idx_execution_root_entries_malformed;
        DROP INDEX IF EXISTS idx_tool_executions_cache_header;",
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
         ALTER TABLE provider_quota_incidents DROP COLUMN collateral_denials;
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

// Only a single uninterrupted migration run can reuse proofs. Each version
// still commits independently. A reopened database takes the recovery path.
#[derive(Default)]
struct EvidencePass {
    consolidate: bool,
    repaired_current: bool,
    data_version: Option<i64>,
    scopes: std::collections::BTreeMap<String, ScopeChecks>,
}

#[derive(Default)]
struct ScopeChecks {
    incarnation: i64,
    seed: Option<String>,
    current_complete: bool,
    seals: std::collections::BTreeMap<String, bool>,
    cold_complete: bool,
}

impl EvidencePass {
    // A commit by another connection invalidates proofs across version boundaries.
    fn begin_step(&mut self, tx: &Transaction<'_>) -> Result<()> {
        let version: i64 = tx.query_row("PRAGMA main.data_version", [], |row| row.get(0))?;
        if self
            .data_version
            .replace(version)
            .is_some_and(|prior| prior != version)
        {
            self.scopes.clear();
            self.repaired_current = false;
        }
        Ok(())
    }

    fn remember(&mut self, agent: &str, checks: ScopeChecks) {
        // Uncached scopes take the standalone path.
        if self.consolidate && self.scopes.len() < 4096 {
            self.scopes.insert(agent.to_owned(), checks);
        }
    }

    fn checks(&self, agent: &str, incarnation: i64, seed: Option<&str>) -> Option<&ScopeChecks> {
        self.scopes
            .get(agent)
            .filter(|scope| scope.incarnation == incarnation && scope.seed.as_deref() == seed)
    }
}

#[cfg(test)]
pub(super) fn migrate(connection: &mut Connection) -> Result<()> {
    migrate_observed(connection).map(|_| ())
}

/// Build the actual predecessor schema, including the runtime backfills.
#[cfg(any(test, feature = "migration-test-support"))]
#[doc(hidden)]
pub fn create_previous_schema_fixture(connection: &mut Connection) -> Result<()> {
    holon_storage::connection::configure_persistent_database(connection)?;
    migrations::ensure_migration_table(connection)?;
    let previous = MIGRATIONS
        .iter()
        .rev()
        .nth(1)
        .context("no prior migration")?;
    migrate_to_version(connection, previous.version)
}

/// Build the highest prior schema version whose upgrade to `HEAD` includes a
/// non-backward-compatible migration (requiring a verified pre-upgrade backup),
/// returning `(base_version, pending_migrations)`.
#[cfg(any(test, feature = "migration-test-support"))]
#[doc(hidden)]
pub fn create_backup_required_schema_fixture(connection: &mut Connection) -> Result<(i64, usize)> {
    holon_storage::connection::configure_persistent_database(connection)?;
    migrations::ensure_migration_table(connection)?;
    let (target, pending) = migrations::latest_backup_required_base_version()
        .context("no prior migration requires a verified backup")?;
    migrate_to_version(connection, target)?;
    anyhow::ensure!(
        migrations::inspect_upgrade(connection)?.verified_backup,
        "fixture at v{target} must require a verified pre-upgrade backup"
    );
    Ok((target, pending))
}

#[cfg(any(test, feature = "migration-test-support"))]
pub(super) fn migrate_to_version(connection: &mut Connection, target: i64) -> Result<()> {
    let current = migrations::current_schema_version(connection)?;
    let mut pass = EvidencePass {
        consolidate: true,
        ..Default::default()
    };
    for migration in MIGRATIONS
        .iter()
        .filter(|migration| migration.version > current && migration.version <= target)
    {
        migrations::apply_migration(connection, migration, |tx, step| {
            apply_runtime_backfill(tx, step, &mut pass)
        })?;
    }
    Ok(())
}

pub(super) fn migrate_observed(
    connection: &mut Connection,
) -> Result<migrations::MigrationRunSummary> {
    let mut pass = EvidencePass {
        consolidate: true,
        ..Default::default()
    };
    migrations::migrate_observed(connection, |tx, step| {
        apply_runtime_backfill(tx, step, &mut pass)
    })
}

pub(super) const LEGACY_DISPATCH_SEALS_BACKFILLED_KEY: &str = "legacy_dispatch_seals_backfilled_v1";

/// Seals current dispatches that the fixed v99 upgrade could not seal because a
/// clean shutdown had already cleared the State run (#4445). Runs directly for
/// targeted recovery/test callers without consulting the completion marker.
#[cfg(test)]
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

/// Runs `backfill_legacy_dispatch_seals_tx` at most once per migrated database,
/// recording completion in `runtime_metadata` so subsequent startups skip it.
pub(super) fn ensure_legacy_dispatch_seals_backfilled(connection: &mut Connection) -> Result<()> {
    use rusqlite::OptionalExtension as _;

    let metadata_ready: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='runtime_metadata')",
        [],
        |row| row.get(0),
    )?;
    if metadata_ready {
        let already_done: Option<String> = connection
            .query_row(
                "SELECT value FROM runtime_metadata WHERE key = ?1",
                [LEGACY_DISPATCH_SEALS_BACKFILLED_KEY],
                |row| row.get(0),
            )
            .optional()?;
        if already_done.as_deref() == Some("1") {
            return Ok(());
        }
    }

    let transaction = connection.transaction()?;
    let inserted = super::dispatch_memory::backfill_legacy_dispatch_seals_tx(&transaction)?;
    let can_persist_marker: bool = metadata_ready
        && transaction.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM sqlite_master WHERE type='table' AND name='schema_migrations'
             ) AND EXISTS(
                 SELECT 1 FROM schema_migrations WHERE version = 99
             )",
            [],
            |row| row.get(0),
        )?;
    if can_persist_marker {
        let now = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        transaction.execute(
            "INSERT INTO runtime_metadata (key, value, created_at, updated_at)
             VALUES (?1, '1', ?2, ?2)
             ON CONFLICT(key) DO UPDATE SET value = '1', updated_at = excluded.updated_at",
            rusqlite::params![LEGACY_DISPATCH_SEALS_BACKFILLED_KEY, now],
        )?;
    }
    transaction.commit()?;
    if inserted > 0 {
        tracing::info!(
            inserted,
            "sealed legacy current dispatches missed by the fixed v99 upgrade"
        );
    }
    Ok(())
}

fn apply_runtime_backfill(
    transaction: &Transaction<'_>,
    step: RuntimeBackfill<'_>,
    pass: &mut EvidencePass,
) -> Result<()> {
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
            pass.begin_step(transaction)?;
            input_evidence_ownership_upgrade::backfill_tx(transaction, pass)?;
        }
        RuntimeBackfill::CanonicalTaskOwnership => {
            super::task_ownership_upgrade::backfill_tx(transaction)?;
        }
        RuntimeBackfill::RepairInputEvidenceOwnership => {
            pass.begin_step(transaction)?;
            input_evidence_ownership_repair::repair_tx(transaction, pass)?;
        }
        RuntimeBackfill::RetireShadowQualificationTables(progress) => {
            pass.begin_step(transaction)?;
            input_evidence_ownership_repair::reclaim_tx(transaction, progress, pass)?;
        }
        RuntimeBackfill::DispatchMemory => {
            super::dispatch_memory::capture_legacy_dispatches_at_upgrade_tx(transaction)?;
        }
        RuntimeBackfill::ActiveEpisodeAliasBuilderRepair => {
            repair_active_episode_alias_builder_tx(transaction)?;
        }
    }
    Ok(())
}

const ACTIVE_EPISODE_ALIAS_BUILDER_REPAIR_REASON: &str = "active_episode_alias_builder_mismatch";

fn repair_active_episode_alias_builder_tx(transaction: &Transaction<'_>) -> Result<()> {
    let rows = transaction
        .prepare(
            "SELECT agent_id,
                    json_extract(payload_json, '$.working_memory.active_episode_id'),
                    json_extract(payload_json, '$.working_memory.active_episode_builder.id')
               FROM agent_states
              WHERE json_type(payload_json, '$.working_memory.active_episode_id') IS NOT NULL
                 OR json_type(payload_json, '$.working_memory.active_episode_builder') IS NOT NULL",
        )
        .context("prepare active episode alias/builder repair scan")?
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })
        .context("scan active episode alias/builder repair candidates")?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("collect active episode alias/builder repair candidates")?;

    for (agent_id, alias, builder_id) in rows {
        if alias == builder_id {
            continue;
        }

        let original_shape = match (alias.is_some(), builder_id.is_some()) {
            (true, false) => "alias_only",
            (false, true) => "builder_only",
            (true, true) => "id_mismatch",
            // Explicit JSON null is equivalent to an absent field for the
            // persisted working-memory contract.
            (false, false) => continue,
        };
        transaction
            .execute(
                "UPDATE agent_states
                    SET payload_json = json_remove(
                          payload_json,
                          '$.working_memory.active_episode_builder',
                          '$.working_memory.active_episode_id')
                  WHERE agent_id = ?1",
                [&agent_id],
            )
            .with_context(|| format!("clear mismatched active episode state for {agent_id}"))?;

        let event = crate::types::AuditEvent::legacy(
            "active_episode_state_repaired",
            json!({
                "agent_id": agent_id,
                "original_shape": original_shape,
                "original_alias": alias,
                "original_builder_id": builder_id,
                "reason": ACTIVE_EPISODE_ALIAS_BUILDER_REPAIR_REASON,
                "migration_version": migrations::ACTIVE_EPISODE_ALIAS_BUILDER_REPAIR_VERSION,
            }),
        );
        super::evidence::append_audit_event_tx(transaction, Some(&agent_id), &event)?;
    }
    Ok(())
}
