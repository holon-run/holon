//! Automatic verified backups before cross-version schema upgrades (#4708).
//!
//! The positive case — an existing database behind this binary's schema
//! gets exactly one verified backup — is covered by the golden-db replay
//! gate in `tests/golden_db_recovery.rs` with real historical snapshots.
//! These unit tests pin the negative invariants: a brand-new database and a
//! same-version reopen must never pay for a backup.

use anyhow::Result;

use super::RuntimeDb;

fn upgrade_backups(state_dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(state_dir)
        .expect("runtime db state dir readable")
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| {
            name.starts_with("runtime.sqlite.schema-upgrade.") && name.ends_with(".bak")
        })
        .collect();
    names.sort();
    names
}

#[test]
fn fresh_database_and_same_version_reopen_create_no_upgrade_backup() -> Result<()> {
    let home = tempfile::tempdir()?;
    let state_dir = home.path().join("state");
    std::fs::create_dir_all(&state_dir)?;
    let db_path = state_dir.join("runtime.sqlite");
    let lock_path = state_dir.join("runtime.lock");

    // A brand-new database migrates from schema version 0: no upgrade is
    // in flight, so no backup may appear.
    {
        let _db = RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
        assert!(
            upgrade_backups(&state_dir).is_empty(),
            "fresh database must not create a pre-upgrade backup"
        );
    }
    // Reopening at the current schema version is an ordinary reopen, not
    // an upgrade, and must stay backup-free.
    {
        let _db = RuntimeDb::open_and_migrate(&db_path, &lock_path)?;
        assert!(
            upgrade_backups(&state_dir).is_empty(),
            "same-version reopen must not create a pre-upgrade backup"
        );
    }
    Ok(())
}
