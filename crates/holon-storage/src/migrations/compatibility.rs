//! Read-only admission and backup planning. Never use current_schema_version
//! here: it creates ledger tables even when admission should fail.
use super::{
    history, max_known_migration_version, table_exists_tx_on_connection, Migration,
    INPUT_TRUSTED_OPERATOR_INDEX_NAME, INPUT_TRUSTED_OPERATOR_INDEX_VERSION, MIGRATIONS,
    MIGRATION_COMPATIBILITY_VERSION, QUEUE_INJECTION_REQUESTS, QUEUE_INJECTION_REQUESTS_NAME,
    QUEUE_INJECTION_REQUESTS_VERSION, RECENT_EVIDENCE_INDEXES_NAME,
    RECENT_EVIDENCE_INDEXES_VERSION, STORAGE_DOMAINS_RETIREMENT_VERSION,
    TOOL_EXECUTIONS_CACHE_HEADER_INDEX_NAME, TOOL_EXECUTIONS_CACHE_HEADER_INDEX_VERSION,
    WORKSPACE_STATE_EXECUTION_ROOT_INDEXES_NAME, WORKSPACE_STATE_EXECUTION_ROOT_INDEXES_VERSION,
    WORKSPACE_USAGE_AGENT_STATES_INDEXES_NAME, WORKSPACE_USAGE_AGENT_STATES_INDEXES_VERSION,
};
use anyhow::{ensure, Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use std::path::{Path, PathBuf};

impl Migration {
    // Explicit allowlist, not a SQL classifier. Review the entire supported
    // read/write window and recovery procedure before adding a pair.
    pub(super) fn backward_compatible(&self) -> bool {
        matches!(
            (self.version, self.name),
            (
                QUEUE_INJECTION_REQUESTS_VERSION,
                QUEUE_INJECTION_REQUESTS_NAME
            ) | (
                WORKSPACE_USAGE_AGENT_STATES_INDEXES_VERSION,
                WORKSPACE_USAGE_AGENT_STATES_INDEXES_NAME
            ) | (
                WORKSPACE_STATE_EXECUTION_ROOT_INDEXES_VERSION,
                WORKSPACE_STATE_EXECUTION_ROOT_INDEXES_NAME
            ) | (
                RECENT_EVIDENCE_INDEXES_VERSION,
                RECENT_EVIDENCE_INDEXES_NAME
            ) | (
                INPUT_TRUSTED_OPERATOR_INDEX_VERSION,
                INPUT_TRUSTED_OPERATOR_INDEX_NAME
            ) | (
                TOOL_EXECUTIONS_CACHE_HEADER_INDEX_VERSION,
                TOOL_EXECUTIONS_CACHE_HEADER_INDEX_NAME
            )
        )
    }
}

#[derive(Debug)]
pub struct UpgradePlan {
    pub current: i64,
    pub verified_backup: bool,
    pub reason: &'static str,
}

pub(super) fn has_declaration(db: &Connection) -> Result<bool> {
    let valid: Option<bool> = db.query_row(
        "SELECT upper(type)='INTEGER' AND \"notnull\" AND coalesce(dflt_value,'')='0' AND hidden=0
         FROM pragma_table_xinfo('schema_migrations') WHERE name='backward_compatible' COLLATE NOCASE",
        [], |row| row.get(0),
    ).optional()?;
    ensure!(
        valid != Some(false),
        "invalid migration compatibility column"
    );
    Ok(valid.is_some())
}

pub fn inspect_upgrade(db: &Connection) -> Result<UpgradePlan> {
    let supported = max_known_migration_version();
    let current = if table_exists_tx_on_connection(db, "schema_migrations")? {
        db.query_row(
            "SELECT COALESCE(MAX(version),0) FROM schema_migrations",
            [],
            |row| row.get(0),
        )?
    } else {
        0
    };
    let plan = |verified_backup, reason| UpgradePlan {
        current,
        verified_backup,
        reason,
    };
    if current == 0 {
        let empty: bool = db.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*'
             AND name NOT IN ('schema_migrations','schema_migration_baselines'))",
            [],
            |r| r.get(0),
        )?;
        return Ok(if empty {
            plan(false, "fresh")
        } else {
            plan(true, "unclassified database")
        });
    }
    if current > supported {
        check_history(db, current, supported).with_context(|| {
            format!(
            "runtime db schema version {current} is newer than this binary supports ({supported})")
        })?;
        return Ok(plan(false, "compatible newer schema"));
    }
    if let Some((records, offset)) = history::feature_remap(db)? {
        // Validate the rest of the ledger too, before any remap can commit.
        check_records(db, current, supported, Some((records[0].0, offset)))?;
        return Ok(plan(true, "feature history reconciliation"));
    }
    if !check_history(db, current, supported)? {
        return Ok(plan(true, "incomplete history"));
    }
    if current == supported {
        return Ok(plan(false, "current"));
    }
    let compatible = range_is_reviewed_compatible(current, supported);
    if compatible && current == 152 {
        validate_legacy_ledger(db)?;
        validate_queue_table(db, false)?;
    }
    Ok(if compatible {
        plan(false, "reviewed compatible range")
    } else {
        plan(true, "incompatible or unclassified range")
    })
}

fn range_is_reviewed_compatible(current: i64, supported: i64) -> bool {
    MIGRATIONS.iter().filter(|m| m.version > current).all(|m| {
        m.backward_compatible()
            && (current >= MIGRATION_COMPATIBILITY_VERSION
                || (current == 152 && supported == QUEUE_INJECTION_REQUESTS_VERSION))
    })
}

/// Returns `(base_version, pending_migrations)` for the highest known schema
/// version `< max_known_migration_version()` whose upgrade to `HEAD` requires a
/// verified pre-upgrade backup.
pub fn latest_backup_required_base_version() -> Option<(i64, usize)> {
    let supported = max_known_migration_version();
    for base in MIGRATIONS.iter().rev().skip(1) {
        let current = base.version;
        if !range_is_reviewed_compatible(current, supported) {
            let pending = MIGRATIONS.iter().filter(|m| m.version > current).count();
            return Some((current, pending));
        }
    }
    None
}

// Missing known migrations may still be replayable by the normal runner.
// Never repair them on a newer schema or the offline recovery path.
fn check_history(db: &Connection, current: i64, supported: i64) -> Result<bool> {
    check_records(db, current, supported, None)
}

fn check_records(
    db: &Connection,
    current: i64,
    supported: i64,
    remap: Option<(i64, i64)>,
) -> Result<bool> {
    let declared = has_declaration(db)?;
    ensure!(
        declared || current < MIGRATION_COMPATIBILITY_VERSION,
        "missing migration compatibility"
    );
    let mut query = db.prepare(if declared {
        "SELECT version,name,backward_compatible FROM schema_migrations ORDER BY version"
    } else {
        "SELECT version,name,0 FROM schema_migrations ORDER BY version"
    })?;
    let mut rows = query.query([])?;
    let mut expected = 1;
    let mut complete = true;
    while let Some(row) = rows.next()? {
        let version: i64 = row.get(0)?;
        let name: String = row.get(1)?;
        let flag: i64 = row.get(2)?;
        ensure!(version >= expected, "invalid migration version {version}");
        complete &= version == expected;
        if version <= supported {
            let canonical = match remap {
                Some((start, offset)) if version >= start => version + offset,
                _ => version,
            };
            let migration = MIGRATIONS
                .iter()
                .find(|m| m.version == canonical)
                .context("unknown migration")?;
            ensure!(
                name == migration.name,
                "runtime db migration {version} name mismatch"
            );
            let reviewed =
                version >= MIGRATION_COMPATIBILITY_VERSION && migration.backward_compatible();
            ensure!(
                flag == i64::from(reviewed),
                "invalid migration compatibility at v{version}"
            );
        } else {
            ensure!(
                complete && !name.trim().is_empty() && flag == 1,
                "incompatible migration v{version}"
            );
        }
        expected = version
            .checked_add(1)
            .context("invalid migration version")?;
    }
    if current > supported {
        ensure!(
            complete && expected - 1 == current,
            "incomplete migration history"
        );
        ensure!(
            supported < STORAGE_DOMAINS_RETIREMENT_VERSION
                || !table_exists_tx_on_connection(db, "storage_domains")?,
            "retired storage_domains table is still present"
        );
    }
    Ok(complete && expected - 1 == current)
}

fn validate_legacy_ledger(db: &Connection) -> Result<()> {
    ensure!(
        !has_declaration(db)?,
        "expected pre-contract migration ledger"
    );
    let safe: bool = db.query_row(
        "SELECT (SELECT group_concat(name, ',') FROM pragma_table_xinfo('schema_migrations'))
            = 'version,name,applied_at'
         AND NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger'
         AND tbl_name='schema_migrations' COLLATE NOCASE)
         AND NOT EXISTS(SELECT 1 FROM sqlite_schema s, pragma_foreign_key_list(s.name) fk
          WHERE s.type='table' AND fk.\"table\"='schema_migrations' COLLATE NOCASE)",
        [],
        |r| r.get(0),
    )?;
    ensure!(safe, "unexpected migration trigger or foreign key");
    Ok(())
}

pub(super) fn validate_queue_table(db: &Connection, required: bool) -> Result<()> {
    let mut stmt = db.prepare(
        "SELECT sql FROM sqlite_schema WHERE name=?1 COLLATE NOCASE OR tbl_name=?1 COLLATE NOCASE",
    )?;
    let mut rows = stmt.query([QUEUE_INJECTION_REQUESTS_NAME])?;
    if let Some(row) = rows.next()? {
        // SQLite strips IF NOT EXISTS and the trailing semicolon in sqlite_schema.
        let expected = QUEUE_INJECTION_REQUESTS
            .trim()
            .trim_end_matches(';')
            .replace("IF NOT EXISTS ", "");
        ensure!(
            row.get::<_, String>(0)? == expected && rows.next()?.is_none(),
            "conflicting queue_injection_requests schema"
        );
        tracing::warn!("preserving injection hints; revalidate against live queue and turn state before delivery");
    } else {
        ensure!(!required, "missing queue_injection_requests");
    }
    Ok(())
}

/// Offline only. Hold SQLite's writer reservation across validation, backup
/// (on a separate reader) and marker removal. No CREATE on a mistyped path.
pub fn recover_queue_injection_v152(path: &Path) -> Result<PathBuf> {
    let mut db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    validate_legacy_ledger(&tx)?;
    ensure!(check_history(&tx, 153, 153)?, "expected exact v153 history");
    validate_queue_table(&tx, true)?;
    let backup = crate::maintenance::create_verified_backup(
        path,
        "queue-injection-v153-to-v152",
        || {
            Ok(Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY,
            )?)
        },
        &crate::diagnostics::NO_DIAGNOSTICS,
    )?;
    ensure!(
        tx.execute(
            "DELETE FROM schema_migrations WHERE version=153 AND name=?1",
            [QUEUE_INJECTION_REQUESTS_NAME]
        )? == 1,
        "expected one v153 marker"
    );
    ensure!(check_history(&tx, 152, 152)?, "expected exact v152 history");
    tx.commit()?;
    Ok(backup)
}

#[cfg(test)]
#[path = "compatibility_tests.rs"]
mod tests;
