//! Pre-canonical Scheduling at v125, derived only from the synthetic v123
//! crash scenario. Run the real v124 and v125 migrations before stamping the
//! snapshot; later migrations are left for the end-to-end replay.

use super::{finalize_snapshot, golden_db_scenarios_v123, Connection, Result, MIGRATIONS};
use std::path::Path;

const FILE: &str = "v125_pre_canonical_scheduling.sqlite";
const VERSION: i64 = 125;

pub(super) fn regenerate(source: &Path, dir: &Path) -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join(FILE);
    std::fs::copy(source, &path)?;
    let mut connection = Connection::open(&path)?;
    let source_version = golden_db_scenarios_v123::SNAPSHOT_VERSION;
    let applied_version = |connection: &Connection| {
        connection.query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
            row.get::<_, i64>(0)
        })
    };
    anyhow::ensure!(
        applied_version(&connection)? == source_version,
        "v125 Golden-DB source must be the v123 cross-section"
    );
    for migration in MIGRATIONS
        .iter()
        .filter(|migration| (source_version + 1..=VERSION).contains(&migration.version))
    {
        crate::runtime_db::migrations::apply_migration(&mut connection, migration)?;
    }
    anyhow::ensure!(applied_version(&connection)? == VERSION);

    // A historically pruned timer has no body or fingerprint, only scoped
    // negative evidence. Its tombstone must survive the Scheduling migration.
    let rows = connection.execute(
        "INSERT INTO scheduling_domain_records
           (agent_id,identity_incarnation,family,record_id,revision,availability)
         SELECT agent_id,identity_incarnation,'timer','golden-pruned-timer-v125',
                revision,'pruned'
         FROM scheduling_domain_current WHERE agent_id=?1",
        [golden_db_scenarios_v123::AGENT],
    )?;
    anyhow::ensure!(rows == 1, "v125 Golden-DB requires one Scheduling scope");
    connection.pragma_update(None, "user_version", VERSION)?;
    finalize_snapshot(&mut connection)?;
    std::fs::copy(path, dir.join(FILE))?;
    Ok(())
}
