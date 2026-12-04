//! Golden-DB historical snapshot fixtures (#4716).
//!
//! Regeneration is opt-in and never happens in CI: run
//! `GOLDEN_DB_REGEN=1 RUSTFLAGS='--cfg holon_lib_test_shard="d"' \
//! cargo test --manifest-path crates/holon-runtime/Cargo.toml --lib golden_db`
//! to rebuild the snapshot
//! files under `tests/fixtures/golden_db/` from the scenarios below.
//! `tests/golden_db_recovery.rs` replays the checked-in snapshots on every
//! PR through the normal test shards. The checked-in artifacts and the
//! desensitization checklist live in `tests/fixtures/golden_db/` (see
//! README.md and manifest.json there); `scripts/golden_db/verify.py`
//! validates them.

mod golden_db_scenarios_v123;
mod golden_db_scenarios_v125;
mod golden_db_scenarios_v46;
mod golden_db_scenarios_v95;

use super::*;
use crate::runtime_db::migrations::{ensure_migration_table, MIGRATIONS};
use rusqlite::Connection;

pub(crate) fn fixtures_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/golden_db")
}

/// Build an empty database at exactly `version` by applying the real
/// migration chain, mirroring the lineage matrix in `migration_data_tests`.
pub(super) fn build_to_version(connection: &mut Connection, version: i64) -> Result<()> {
    ensure_migration_table(connection)?;
    for migration in MIGRATIONS
        .iter()
        .take_while(|migration| migration.version <= version)
    {
        crate::runtime_db::migrations::apply_migration(connection, migration)?;
    }
    Ok(())
}

/// Snapshot write contract: settle the file into a single self-contained
/// SQLite database with a predictable size. 512-byte pages keep the era's
/// full schema (which dominates these fixtures) inside the checked-in size
/// budget; the page-size change takes effect at the following VACUUM.
pub(super) fn finalize_snapshot(connection: &mut Connection) -> Result<()> {
    // journal-mode and VACUUM need the file exclusively, but the RuntimeDb
    // writer thread closes asynchronously once the last handle drops.
    // Retry briefly instead of racing the teardown.
    let mut delay = std::time::Duration::from_millis(50);
    for attempt in 0..60 {
        match connection.execute_batch(
            "PRAGMA wal_checkpoint(TRUNCATE);
             PRAGMA journal_mode = DELETE;
             PRAGMA page_size = 512;
             VACUUM;
             PRAGMA optimize;",
        ) {
            Ok(()) => return Ok(()),
            Err(error) => {
                let busy = matches!(
                    &error,
                    rusqlite::Error::SqliteFailure(failure, _)
                        if failure.code == rusqlite::ErrorCode::DatabaseBusy
                            || failure.code == rusqlite::ErrorCode::DatabaseLocked
                );
                if !busy || attempt == 59 {
                    return Err(
                        anyhow::Error::new(error).context("finalizing golden-db snapshot file")
                    );
                }
                std::thread::sleep(delay);
                delay = (delay * 2).min(std::time::Duration::from_millis(500));
            }
        }
    }
    anyhow::bail!("golden-db snapshot file stayed locked through finalize retries")
}

/// Fixed fictional timestamps keep the constructed snapshots independent of
/// wall-clock time.
pub(super) fn scenario_time() -> chrono::DateTime<chrono::Utc> {
    "2026-08-01T00:00:00.123456789Z"
        .parse()
        .expect("fixed scenario timestamp")
}

/// Raw insert for historical `work_items` shapes: the current typed writer
/// targets the `blocked_by` column family that pre-v96 tables lack, so
/// pre-qualification snapshots write the era column set directly.
pub(super) fn insert_work_item_pre_v96(
    tx: &rusqlite::Transaction<'_>,
    record: &crate::types::WorkItemRecord,
) -> Result<()> {
    tx.execute(
        "INSERT INTO work_items(
           work_item_id, agent_id, state, objective, plan_status, revision,
           created_at, updated_at, completed_at, plan_artifact_path, last_turn_id,
           last_message_id, causation_id, correlation_id, payload_json
         ) VALUES(?1,?2,?3,?4,?5,?6,?7,?7,NULL,NULL,NULL,NULL,NULL,NULL,?8)",
        rusqlite::params![
            record.id,
            record.agent_id,
            serde_json::to_value(&record.state)?.as_str(),
            record.objective,
            serde_json::to_value(record.plan_status)?.as_str(),
            i64::try_from(record.revision)?,
            crate::runtime_db::repositories::timestamp(record.created_at),
            serde_json::to_string(record)?,
        ],
    )?;
    Ok(())
}

/// Head schema version the regeneration must agree on; the replay test in
/// `tests/golden_db_recovery.rs` asserts the same value after migration.
pub(super) fn head_schema_version() -> i64 {
    MIGRATIONS
        .last()
        .map(|migration| migration.version)
        .unwrap_or_default()
}

/// Regenerate the checked-in Golden-DB snapshots. Dev-only;
/// CI replays the artifacts instead. Regeneration is a procedure, not a
/// byte-stable function: backfills and host bootstrap stamp wall-clock times,
/// so `scripts/golden_db/verify.py --update` must refresh manifest digests
/// after every regeneration.
#[tokio::test]
async fn golden_db_regenerate_snapshots() -> Result<()> {
    let mode = std::env::var("GOLDEN_DB_REGEN").unwrap_or_default();
    if !matches!(mode.as_str(), "1" | "123" | "125") {
        return Ok(());
    }
    let fixtures = fixtures_dir();
    let dir = std::env::var_os("GOLDEN_DB_REGEN_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| fixtures.clone());
    std::fs::create_dir_all(&dir)?;
    if mode == "1" {
        golden_db_scenarios_v46::regenerate(&dir)?;
        golden_db_scenarios_v95::regenerate(&dir)?;
    }
    if matches!(mode.as_str(), "1" | "123") {
        golden_db_scenarios_v123::regenerate(&dir).await?;
    }
    if matches!(mode.as_str(), "1" | "125") {
        let parent = if mode == "1" { &dir } else { &fixtures };
        golden_db_scenarios_v125::regenerate(&parent.join(golden_db_scenarios_v123::FILE), &dir)?;
    }
    println!("golden-db snapshots regenerated under {}", dir.display());
    Ok(())
}

/// Development aid: `GOLDEN_DB_DUMP=46,95,123,125` prints the table shapes the
/// scenario authors write against. Not part of CI.
#[test]
fn golden_db_dump_schema() -> Result<()> {
    let requested = std::env::var("GOLDEN_DB_DUMP").unwrap_or_default();
    if requested.is_empty() {
        return Ok(());
    }
    for version in requested
        .split(',')
        .filter_map(|value| value.trim().parse::<i64>().ok())
    {
        let home = tempfile::tempdir()?;
        let path = home.path().join("runtime.sqlite");
        let mut connection = Connection::open(&path)?;
        build_to_version(&mut connection, version)?;
        let user_version: i64 =
            connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        println!("==== SCHEMA v{version} (user_version={user_version}) ====");
        let mut statement = connection
            .prepare("SELECT name, sql FROM sqlite_master WHERE type='table' ORDER BY name")?;
        let tables = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (name, ddl) in tables {
            let count: i64 =
                connection.query_row(&format!("SELECT COUNT(*) FROM \"{name}\""), [], |row| {
                    row.get(0)
                })?;
            println!("---- {name} ({count} rows) ----\n{ddl}");
        }
    }
    Ok(())
}
