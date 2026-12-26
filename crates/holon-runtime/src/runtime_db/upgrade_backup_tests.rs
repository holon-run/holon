//! Automatic verified backups before cross-version schema upgrades (#4708).
//!
//! The positive case — an existing database behind this binary's schema
//! gets exactly one verified backup — is covered by the golden-db replay
//! gate in `tests/golden_db_recovery.rs` with real historical snapshots.
//! These unit tests pin the negative invariants: a brand-new database and a
//! same-version reopen must never pay for a backup.

use anyhow::Result;

use super::RuntimeDb;

#[test]
fn mixed_range_and_unclassified_step_require_verified_backup_before_mutation() -> Result<()> {
    use holon_storage::maintenance::test_hooks::{install, Faults};
    use rusqlite::Connection;

    for version in [152, 154] {
        let home = tempfile::tempdir()?;
        let path = home.path().join("runtime.sqlite");
        let lock = home.path().join("runtime.lock");
        drop(RuntimeDb::open_and_migrate(&path, &lock)?);
        let db = Connection::open(&path)?;
        db.execute("DELETE FROM schema_migrations WHERE version>?1", [version])?;
        db.execute_batch("ALTER TABLE schema_migrations DROP COLUMN backward_compatible")?;
        if version == 152 {
            db.execute_batch("DROP TABLE queue_injection_requests")?;
        }
        let head = |db: &Connection| {
            db.query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
                row.get::<_, i64>(0)
            })
        };
        {
            let _guard = install(Faults {
                free_space_override: None,
                vacuum_failure: None,
                integrity_result: Some("invalid".to_owned()),
            });
            let err = RuntimeDb::open_and_migrate(&path, &lock).unwrap_err();
            assert!(format!("{err:#}").contains("integrity"), "{err:#}");
            assert_eq!(head(&db)?, version);
            assert!(upgrade_backups(home.path()).is_empty());
            assert_eq!(
                holon_storage::migrations::table_exists(&db, "queue_injection_requests")?,
                version != 152
            );
        }
        drop(RuntimeDb::open_and_migrate(&path, &lock)?);
        let backups = upgrade_backups(home.path());
        assert_eq!(backups.len(), 1);
        assert_eq!(
            head(&Connection::open(home.path().join(&backups[0]))?)?,
            version
        );
        assert_eq!(head(&db)?, super::max_known_migration_version());
    }
    Ok(())
}

#[test]
fn alternating_compatible_opens_preserve_history_and_shared_writes() -> Result<()> {
    use rusqlite::Connection;
    let home = tempfile::tempdir()?;
    let path = home.path().join("runtime.sqlite");
    let lock = home.path().join("runtime.lock");
    drop(RuntimeDb::open_and_migrate(&path, &lock)?);
    let db = Connection::open(&path)?;
    db.execute_batch(
        "CREATE TABLE shared(value INTEGER);
        INSERT INTO shared VALUES(0);
        CREATE TABLE history AS SELECT * FROM schema_migrations",
    )?;
    for step in 1..=2 {
        let version = super::max_known_migration_version() + step;
        db.execute(
            "INSERT INTO schema_migrations VALUES (?1,?2,'at',1)",
            (version, format!("add{step}")),
        )?;
        db.execute(
            "INSERT INTO history SELECT * FROM schema_migrations WHERE version=?1",
            [version],
        )?;
        db.execute("UPDATE shared SET value=value+1", [])?;
        for cli in [true, false] {
            let runtime = if cli {
                RuntimeDb::open_for_cli(&path, &lock)?
            } else {
                RuntimeDb::open_and_migrate(&path, &lock)?
            };
            runtime
                .connection()?
                .execute("UPDATE shared SET value=value+1", [])?;
            assert_eq!(runtime.current_schema_version()?, version);
        }
        assert_eq!(
            db.query_row("SELECT value FROM shared", [], |row| row.get::<_, i64>(0))?,
            3 * step
        );
        for (lhs, rhs) in [
            ("schema_migrations", "history"),
            ("history", "schema_migrations"),
        ] {
            assert_eq!(
                db.query_row(
                    &format!(
                        "SELECT COUNT(*) FROM (SELECT * FROM {lhs} EXCEPT SELECT * FROM {rhs})"
                    ),
                    [],
                    |row| row.get::<_, i64>(0)
                )?,
                0
            );
        }
    }
    db.execute_batch("UPDATE schema_migrations SET backward_compatible=0 WHERE name='add1'")?;
    assert!(RuntimeDb::open_for_cli(&path, &lock).is_err());
    assert!(RuntimeDb::open_and_migrate(&path, &lock).is_err());
    assert!(upgrade_backups(home.path()).is_empty());
    Ok(())
}

fn upgrade_backups(state_dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(state_dir)
        .expect("runtime db state dir readable")
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with("runtime.sqlite.schema-upgrade.") && name.ends_with(".bak"))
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
