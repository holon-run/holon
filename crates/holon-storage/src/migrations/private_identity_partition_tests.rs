use super::*;
use crate::connection::configure_persistent_database;
use rusqlite::Connection;

const TOMBSTONE_SCHEMA: &str = "CREATE TABLE work_prune_tombstones (
         agent_id TEXT NOT NULL,
         identity_incarnation INTEGER NOT NULL CHECK (identity_incarnation > 0),
         family TEXT NOT NULL CHECK (family IN ('work','wait','frame')),
         record_id TEXT NOT NULL,
         prune_revision INTEGER NOT NULL CHECK (prune_revision > 0),
         PRIMARY KEY (agent_id,identity_incarnation,family,record_id)
     );
     CREATE INDEX idx_work_prune_tombstones_typed_id
         ON work_prune_tombstones(family,record_id);";

fn migration_fixture() -> Result<Connection> {
    let connection = Connection::open_in_memory()?;
    configure_persistent_database(&connection)?;
    ensure_migration_table(&connection)?;
    connection.execute_batch(
        "CREATE TABLE agent_identities (
             agent_id TEXT PRIMARY KEY,
             payload_json TEXT NOT NULL
         );
         CREATE TABLE work_domain_result_heads (
             agent_id TEXT NOT NULL,
             identity_incarnation INTEGER,
             work_item_id TEXT NOT NULL,
             revision INTEGER NOT NULL DEFAULT 1,
             head_json TEXT NOT NULL DEFAULT '{}'
         );",
    )?;
    Ok(connection)
}

fn insert_identity(connection: &Connection, agent_id: &str, incarnation: i64) -> Result<()> {
    connection.execute(
        "INSERT INTO agent_identities(agent_id,payload_json)
         VALUES (?1, json_object('incarnation', ?2))",
        (agent_id, incarnation),
    )?;
    Ok(())
}

#[test]
fn private_partition_migration_preserves_exact_birth_owners_and_retries() -> Result<()> {
    let mut connection = migration_fixture()?;
    insert_identity(&connection, "a", 3)?;
    insert_identity(&connection, "3:a", 1)?;
    connection.execute_batch(
        "CREATE TABLE runtime_sequences(domain TEXT,scope_key TEXT,last_value INTEGER,
             PRIMARY KEY(domain,scope_key));
         INSERT INTO runtime_sequences VALUES
            ('task_birth','1:3:a',11), ('task_birth','3:a',7),
            ('task_birth','2:a',5), ('input_evidence_birth','3:a',13), ('other','3:a',17);",
    )?;
    let migration = MIGRATIONS.iter().find(|row| row.version == 152).unwrap();
    let error = apply_migration(&mut connection, migration, unexpected_runtime_backfill)
        .expect_err("ambiguous counter cannot be merged");
    assert!(error
        .to_string()
        .contains("runtime_sequences: conflicting birth keys"));
    assert_eq!(current_schema_version(&connection)?, 0);
    assert_eq!(connection.execute(
        "DELETE FROM runtime_sequences WHERE domain='task_birth' AND scope_key='2:a' AND last_value=5",
        [],
    )?, 1);
    apply_migration(&mut connection, migration, unexpected_runtime_backfill)?;
    let mut statement = connection.prepare(
        "SELECT domain,scope_key,last_value FROM runtime_sequences ORDER BY domain,scope_key",
    )?;
    let actual = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        actual,
        [
            ("input_evidence_birth".into(), "a".into(), 13),
            ("other".into(), "3:a".into(), 17),
            ("task_birth".into(), "3:a".into(), 11),
            ("task_birth".into(), "a".into(), 7),
        ]
    );
    Ok(())
}

#[test]
fn private_partition_migration_reports_colliding_keys_without_merging() -> Result<()> {
    let mut connection = migration_fixture()?;
    insert_identity(&connection, "agent-a", 3)?;
    connection.execute_batch(TOMBSTONE_SCHEMA)?;
    connection.execute_batch(
        "INSERT INTO work_prune_tombstones VALUES
         ('agent-a',2,'work','same-id',8),('agent-a',3,'work','same-id',9)",
    )?;
    let migration = MIGRATIONS.iter().find(|row| row.version == 152).unwrap();
    let error = apply_migration(&mut connection, migration, unexpected_runtime_backfill)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("work_prune_tombstones: conflicting"),
        "{error}"
    );
    assert!(error.contains("mixed generations"), "{error}");
    assert_eq!(
        connection.query_row(
            "SELECT COUNT(DISTINCT identity_incarnation) FROM work_prune_tombstones",
            [],
            |row| row.get::<_, i64>(0),
        )?,
        2
    );
    assert_ne!(current_schema_version(&connection)?, migration.version);
    Ok(())
}

#[test]
fn private_partition_migration_rolls_back_ddl_and_retries() -> Result<()> {
    let mut connection = migration_fixture()?;
    insert_identity(&connection, "agent-a", 3)?;
    connection.execute_batch(TOMBSTONE_SCHEMA)?;
    // Interrupt a later rebuild after the Work table and index have been replaced.
    connection.execute_batch(
        "INSERT INTO work_prune_tombstones VALUES ('agent-a',3,'work','kept',9);
         CREATE TABLE scheduling_prune_tombstones AS SELECT * FROM work_prune_tombstones WHERE 0;
         CREATE TABLE scheduling_prune_tombstones_v152(blocker TEXT);",
    )?;
    let migration = MIGRATIONS.iter().find(|row| row.version == 152).unwrap();
    let error = apply_migration(&mut connection, migration, unexpected_runtime_backfill)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("scheduling_prune_tombstones_v152"),
        "{error}"
    );
    assert_ne!(current_schema_version(&connection)?, migration.version);
    assert_eq!(
        connection.query_row(
            "SELECT identity_incarnation FROM work_prune_tombstones
         INDEXED BY idx_work_prune_tombstones_typed_id WHERE record_id='kept'",
            [],
            |row| row.get::<_, i64>(0),
        )?,
        3
    );
    connection.execute_batch("DROP TABLE scheduling_prune_tombstones_v152")?;
    apply_migration(&mut connection, migration, unexpected_runtime_backfill)?;
    assert_eq!(current_schema_version(&connection)?, migration.version);
    assert_eq!(
        connection.query_row(
            "SELECT prune_revision FROM work_prune_tombstones WHERE record_id='kept'",
            [],
            |row| row.get::<_, i64>(0),
        )?,
        9
    );
    Ok(())
}

#[test]
fn private_partition_migration_preserves_current_snapshot_heads() -> Result<()> {
    let mut connection = migration_fixture()?;
    insert_identity(&connection, "agent-a", 3)?;
    let tables = [
        "task_domain_current",
        "work_domain_current",
        "scheduling_domain_current",
    ];
    for table in tables {
        connection.execute_batch(&format!(
            "CREATE TABLE {table} (
               agent_id TEXT NOT NULL, identity_incarnation INTEGER NOT NULL,
               revision INTEGER NOT NULL, coverage_json TEXT NOT NULL,
               PRIMARY KEY(agent_id, identity_incarnation)
             );
             INSERT INTO {table} VALUES ('agent-a',3,17,'{{ \"revision\": 17 }}');"
        ))?;
    }
    let migration = MIGRATIONS.iter().find(|row| row.version == 152).unwrap();
    connection.execute_batch("INSERT INTO work_domain_current VALUES ('agent-a',2,1,'{}')")?;
    let error = apply_migration(&mut connection, migration, unexpected_runtime_backfill)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("work_domain_current: conflicting"),
        "{error}"
    );
    connection.execute_batch("DELETE FROM work_domain_current WHERE identity_incarnation=2")?;
    apply_migration(&mut connection, migration, unexpected_runtime_backfill)?;
    for table in tables {
        let head: (i64, String) = connection.query_row(
            &format!("SELECT revision,coverage_json FROM {table} WHERE agent_id='agent-a'"),
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        assert_eq!(head, (17, "{ \"revision\": 17 }".into()));
        assert!(connection
            .execute(
                &format!("INSERT INTO {table} VALUES ('agent-a',18,'{{}}')"),
                []
            )
            .is_err());
        connection.execute(
            &format!("INSERT INTO {table} VALUES ('other',18,'{{}}')"),
            [],
        )?;
    }
    Ok(())
}

#[test]
fn private_partition_migration_accepts_current_generation_rows() -> Result<()> {
    let mut connection = migration_fixture()?;
    insert_identity(&connection, "agent-a", 3)?;
    connection.execute(
        "INSERT INTO work_domain_result_heads(agent_id,identity_incarnation,work_item_id)
         VALUES ('agent-a',3,'work-a')",
        [],
    )?;

    let migration = Migration {
        version: PRIVATE_IDENTITY_PARTITION_COLLAPSE_VERSION,
        name: PRIVATE_IDENTITY_PARTITION_COLLAPSE_NAME,
        sql: "",
    };
    apply_migration(&mut connection, &migration, unexpected_runtime_backfill)?;

    assert_eq!(current_schema_version(&connection)?, migration.version);
    Ok(())
}

#[test]
fn private_partition_migration_rejects_mixed_generations_without_recording() -> Result<()> {
    let mut connection = migration_fixture()?;
    insert_identity(&connection, "agent-a", 3)?;
    connection.execute_batch(
        "INSERT INTO work_domain_result_heads(agent_id,identity_incarnation,work_item_id)
         VALUES ('agent-a',3,'work-a'), ('agent-a',4,'work-b');",
    )?;

    let migration = Migration {
        version: PRIVATE_IDENTITY_PARTITION_COLLAPSE_VERSION,
        name: PRIVATE_IDENTITY_PARTITION_COLLAPSE_NAME,
        sql: "",
    };
    let error = apply_migration(&mut connection, &migration, unexpected_runtime_backfill)
        .expect_err("mixed private generations must block the migration");

    assert!(error.to_string().contains("mixed generations"));
    assert_eq!(current_schema_version(&connection)?, 0);
    Ok(())
}

#[test]
fn private_partition_migration_rejects_orphaned_generation_without_recording() -> Result<()> {
    let mut connection = migration_fixture()?;
    insert_identity(&connection, "agent-a", 3)?;
    connection.execute(
        "INSERT INTO work_domain_result_heads(agent_id,identity_incarnation,work_item_id)
         VALUES ('agent-a',4,'work-a')",
        [],
    )?;

    let migration = Migration {
        version: PRIVATE_IDENTITY_PARTITION_COLLAPSE_VERSION,
        name: PRIVATE_IDENTITY_PARTITION_COLLAPSE_NAME,
        sql: "",
    };
    let error = apply_migration(&mut connection, &migration, unexpected_runtime_backfill)
        .expect_err("wrong-generation private rows must block the migration");

    assert!(error.to_string().contains("orphaned or wrong-generation"));
    assert_eq!(current_schema_version(&connection)?, 0);
    Ok(())
}

#[test]
fn private_partition_migration_collapses_work_prune_tombstones_to_business_keys() -> Result<()> {
    let mut connection = migration_fixture()?;
    insert_identity(&connection, "agent-a", 3)?;
    insert_identity(&connection, "someone-else", 7)?;
    connection.execute_batch(TOMBSTONE_SCHEMA)?;
    connection.execute_batch(
        "INSERT INTO work_prune_tombstones(agent_id,identity_incarnation,family,record_id,prune_revision)
         VALUES ('agent-a',3,'work','pruned-work',9), ('someone-else',7,'wait','pruned-wait',11);",
    )?;

    let migration = Migration {
        version: PRIVATE_IDENTITY_PARTITION_COLLAPSE_VERSION,
        name: PRIVATE_IDENTITY_PARTITION_COLLAPSE_NAME,
        sql: "",
    };
    apply_migration(&mut connection, &migration, unexpected_runtime_backfill)?;

    assert_eq!(current_schema_version(&connection)?, migration.version);
    let columns: Vec<String> = connection
        .prepare("PRAGMA table_info(work_prune_tombstones)")?
        .query_map([], |row| row.get(1))?
        .collect::<rusqlite::Result<_>>()?;
    assert!(!columns
        .iter()
        .any(|column| column == "identity_incarnation"));
    let rows: Vec<(String, String, String, i64)> = connection
        .prepare(
            "SELECT agent_id,family,record_id,prune_revision FROM work_prune_tombstones
             ORDER BY agent_id,family,record_id",
        )?
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(
        rows,
        vec![
            (
                "agent-a".to_owned(),
                "work".to_owned(),
                "pruned-work".to_owned(),
                9
            ),
            (
                "someone-else".to_owned(),
                "wait".to_owned(),
                "pruned-wait".to_owned(),
                11
            ),
        ]
    );
    let index: i64 = connection.query_row(
        "SELECT COUNT(*) FROM sqlite_master
         WHERE type='index' AND name='idx_work_prune_tombstones_typed_id'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(index, 1);
    Ok(())
}

#[test]
fn private_partition_migration_refuses_to_drop_wrong_generation_tombstones() -> Result<()> {
    let mut connection = migration_fixture()?;
    insert_identity(&connection, "agent-a", 3)?;
    connection.execute_batch(TOMBSTONE_SCHEMA)?;
    connection.execute_batch(
        "INSERT INTO work_prune_tombstones(agent_id,identity_incarnation,family,record_id,prune_revision)
         VALUES ('agent-a',3,'work','current',1), ('agent-a',4,'work','stale',2);",
    )?;

    let migration = Migration {
        version: PRIVATE_IDENTITY_PARTITION_COLLAPSE_VERSION,
        name: PRIVATE_IDENTITY_PARTITION_COLLAPSE_NAME,
        sql: "",
    };
    let error = apply_migration(&mut connection, &migration, unexpected_runtime_backfill)
        .expect_err("stale tombstones must block the collapse");

    assert!(error.to_string().contains("work_prune_tombstones"));
    assert_eq!(current_schema_version(&connection)?, 0);
    let rows: i64 = connection.query_row(
        "SELECT COUNT(*) FROM work_prune_tombstones WHERE identity_incarnation IS NOT NULL",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(rows, 2);
    Ok(())
}

#[test]
fn private_partition_migration_rejects_tombstone_without_identity_row() -> Result<()> {
    let mut connection = migration_fixture()?;
    insert_identity(&connection, "agent-a", 3)?;
    connection.execute_batch(TOMBSTONE_SCHEMA)?;
    connection.execute_batch(
        "INSERT INTO work_prune_tombstones(agent_id,identity_incarnation,family,record_id,prune_revision)
         VALUES ('agent-a',3,'work','pruned-work',9), ('gone-agent',7,'wait','pruned-wait',11);",
    )?;

    let migration = Migration {
        version: PRIVATE_IDENTITY_PARTITION_COLLAPSE_VERSION,
        name: PRIVATE_IDENTITY_PARTITION_COLLAPSE_NAME,
        sql: "",
    };
    let error = apply_migration(&mut connection, &migration, unexpected_runtime_backfill)
        .expect_err("orphaned negative evidence must block the switch");
    assert!(error.to_string().contains("gone-agent"));
    assert_eq!(current_schema_version(&connection)?, 0);
    let rows: i64 =
        connection.query_row("SELECT COUNT(*) FROM work_prune_tombstones", [], |row| {
            row.get(0)
        })?;
    assert_eq!(rows, 2);
    Ok(())
}
