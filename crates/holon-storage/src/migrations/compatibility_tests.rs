use super::*;
use crate::migrations::{apply_migration, ensure_migration_table, migrate};

fn changes(db: &Connection) -> i64 {
    db.query_row("SELECT total_changes()", [], |r| r.get(0))
        .unwrap()
}

fn seed(db: &Connection, last: i64) -> Result<()> {
    ensure_migration_table(db)?;
    for m in MIGRATIONS.iter().filter(|m| m.version <= last) {
        db.execute(
            "INSERT INTO schema_migrations VALUES (?1,?2,'original')",
            (m.version, m.name),
        )?;
    }
    Ok(())
}

#[test]
fn interruption_rolls_back_ddl_and_retry_records_declaration() -> Result<()> {
    for version in [153, 155] {
        let mut db = Connection::open_in_memory()?;
        seed(&db, version - 1)?;
        db.execute_batch(
            "CREATE TRIGGER interrupt BEFORE INSERT ON schema_migrations
                          BEGIN SELECT RAISE(ABORT,'interrupt'); END",
        )?;
        let step = MIGRATIONS.iter().find(|m| m.version == version).unwrap();
        assert!(apply_migration(&mut db, step, |_, _| Ok(())).is_err());
        assert!(!has_declaration(&db)?);
        assert!(!table_exists_tx_on_connection(
            &db,
            QUEUE_INJECTION_REQUESTS_NAME
        )?);
        db.execute_batch("DROP TRIGGER interrupt")?;
        apply_migration(&mut db, step, |_, _| Ok(()))?;
        assert!(check_history(&db, version, version)?);
        if version == 155 {
            assert!(has_declaration(&db)?);
            assert!(!inspect_upgrade(&db)?.verified_backup);
        } else {
            validate_queue_table(&db, true)?;
            assert!(inspect_upgrade(&db)?.verified_backup);
        }
    }
    Ok(())
}

#[test]
fn extra_history_requires_every_flag_and_complete_prefix_before_ddl() -> Result<()> {
    let mut db = Connection::open_in_memory()?;
    seed(&db, 154)?;
    migrate(&mut db, |_, _| Ok(()))?;
    db.execute_batch(
        "DROP TABLE schema_migration_baselines;
        INSERT INTO schema_migrations VALUES(156,'one','at',1),(157,'two','at',1)",
    )?;
    let before = changes(&db);
    migrate(&mut db, |_, _| unreachable!())?;
    assert_eq!(changes(&db), before);
    for edit in [
        "UPDATE schema_migrations SET backward_compatible=0 WHERE version=156",
        "UPDATE schema_migrations SET backward_compatible=2 WHERE version=157",
        "UPDATE schema_migrations SET backward_compatible='bad' WHERE version=156",
        "UPDATE schema_migrations SET backward_compatible=1 WHERE version=153",
        "UPDATE schema_migrations SET name='wrong' WHERE version=1",
        "DELETE FROM schema_migrations WHERE version=92",
        "DELETE FROM schema_migrations WHERE version=156",
        "ALTER TABLE schema_migrations DROP COLUMN backward_compatible",
    ] {
        db.execute_batch("SAVEPOINT edit")?;
        db.execute_batch(edit)?;
        let before = changes(&db);
        assert!(migrate(&mut db, |_, _| unreachable!()).is_err(), "{edit}");
        assert_eq!(changes(&db), before);
        assert!(!table_exists_tx_on_connection(
            &db,
            "schema_migration_baselines"
        )?);
        db.execute_batch("ROLLBACK TO edit; RELEASE edit")?;
    }
    Ok(())
}

#[test]
fn offline_recovery_rejects_conflicts_extra_versions_and_concurrent_writer() -> Result<()> {
    let home = tempfile::tempdir()?;
    let path = home.path().join("runtime.sqlite");
    let db = Connection::open(&path)?;
    seed(&db, 153)?;
    assert!(recover_queue_injection_v152(&path).is_err());
    db.execute_batch("CREATE TABLE queue_injection_requests (id TEXT)")?;
    assert!(recover_queue_injection_v152(&path).is_err());
    db.execute_batch("DROP TABLE queue_injection_requests")?;
    db.execute_batch(QUEUE_INJECTION_REQUESTS)?;
    db.execute_batch("CREATE INDEX extra ON queue_injection_requests(turn_id)")?;
    assert!(recover_queue_injection_v152(&path).is_err());
    db.execute_batch(
        "DROP INDEX extra;
        INSERT INTO schema_migrations VALUES(154,'workspace_usage_active_reference_indexes','at')",
    )?;
    assert!(recover_queue_injection_v152(&path).is_err());
    db.execute_batch(
        "DELETE FROM schema_migrations WHERE version=154;
        UPDATE schema_migrations SET name='wrong' WHERE version=1",
    )?;
    assert!(recover_queue_injection_v152(&path).is_err());
    db.execute_batch(
        "UPDATE schema_migrations SET name='runtime_db_foundation' WHERE version=1;
        BEGIN IMMEDIATE",
    )?;
    assert!(recover_queue_injection_v152(&path).is_err());
    db.execute_batch("ROLLBACK")?;
    assert!(check_history(&db, 153, 153)?);
    let backup = recover_queue_injection_v152(&path)?;
    assert!(check_history(&Connection::open(backup)?, 153, 153)?);
    assert!(check_history(&db, 152, 152)?);
    validate_queue_table(&db, true)?;
    Ok(())
}
