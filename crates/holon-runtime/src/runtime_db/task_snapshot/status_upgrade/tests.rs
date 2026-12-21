use super::*;
use crate::runtime_db::migrations::{apply_migration, ensure_migration_table, MIGRATIONS};
use crate::types::WorkItemDelegationRecord;

fn old_connection() -> Result<Connection> {
    let mut connection = Connection::open_in_memory()?;
    connection.pragma_update(None, "foreign_keys", true)?;
    ensure_migration_table(&connection)?;
    for migration in MIGRATIONS
        .iter()
        .filter(|m| m.version < TASK_DOMAIN_VERSION)
    {
        apply_migration(&mut connection, migration)?;
    }
    Ok(connection)
}

fn seed_delegation(connection: &Connection) -> Result<()> {
    let mut record = WorkItemDelegationRecord::new(
        "another-parent",
        "old-parent-work",
        "shared-child",
        "old-child-work",
    );
    record.delegation_id = "fixed-delegation".into();
    record.created_at = super::super::tests::at();
    record.updated_at = record.created_at;
    connection.execute("INSERT INTO work_item_delegations(delegation_id,parent_agent_id,parent_work_item_id,child_agent_id,child_work_item_id,state,created_at,updated_at,payload_json) VALUES(?1,?2,?3,?4,?5,'open',?6,?6,?7)", params![record.delegation_id,record.parent_agent_id,record.parent_work_item_id,record.child_agent_id,record.child_work_item_id,repositories::timestamp(record.created_at),serde_json::to_string(&record)?])?;
    Ok(())
}

fn seed_control(connection: &Connection, evidence: &str) -> Result<()> {
    connection.execute("INSERT INTO control_command_receipts VALUES('old-parent',7,'fixed-control',1,'stop','invocation','command','2026-10-01T00:00:00Z','{}','{}')", [])?;
    let generation = serde_json::json!({"created_at":"2026-10-01T00:00:00Z","rejoin":null,"artifact":{"path":"/original"}});
    let target = serde_json::json!({"obligation_id":"fixed-worktree","target_kind":"worktree","target_identity":"original-task","target_generation":generation});
    connection.execute("INSERT INTO control_cancellation_obligations VALUES('old-parent',7,'fixed-control','fixed-worktree','worktree','original-task',?1,'2026-10-01T00:00:00Z','completed','2026-10-01T00:00:01Z',?2,?3)",params![generation.to_string(),target.to_string(),evidence])?;
    Ok(())
}

fn migrate_task(connection: &mut Connection) -> Result<()> {
    apply_migration(
        connection,
        MIGRATIONS
            .iter()
            .find(|m| m.version == TASK_DOMAIN_VERSION)
            .unwrap(),
    )
}

#[test]
fn original_task_schema_cut_freezes_global_status_headers_and_never_reads_late_tail() -> Result<()>
{
    let mut connection = old_connection()?;
    seed_delegation(&connection)?;
    seed_control(
        &connection,
        r#"{"detail":{"worktree":{"cleanup_status":"retained","changed_files":["a.rs"],"auto_cleaned_up":false,"path":"/forbidden"}}}"#,
    )?;
    migrate_task(&mut connection)?;
    let fields: String=connection.query_row("SELECT fields_json FROM task_status_control_sources WHERE agent_id='old-parent' AND identity_incarnation=7", [], |row|row.get(0))?;
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&fields)?,
        serde_json::json!({"cleanup_status":"retained","changed_files":["a.rs"],"auto_cleaned_up":false})
    );
    let manifest: (bool,bool,u64,u64,usize)=connection.query_row("SELECT control_observed,delegation_observed,control_count,delegation_count,length(metadata_digest) FROM task_status_source_inventory WHERE singleton=1 AND sealed=1", [], |row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?)))?;
    assert_eq!(manifest, (true, true, 1, 1, 64));
    connection.execute_batch("ALTER TABLE work_item_delegations RENAME TO status_raw_delegations_forbidden; ALTER TABLE control_cancellation_obligations RENAME TO status_raw_controls_forbidden;")?;
    let tx = connection.transaction()?;
    capture_status_sources_upgrade_tx(&tx)?;
    let parent:String=tx.query_row("SELECT parent_work_item_id FROM task_status_delegation_sources WHERE child_agent_id='shared-child'", [], |row|row.get(0))?;
    assert_eq!(parent, "old-parent-work");
    assert!(tx
        .execute(
            "UPDATE task_status_fixed_delegations SET parent_work_item_id='raw'",
            []
        )
        .is_err());
    assert!(tx
        .execute("DELETE FROM task_status_fixed_controls", [])
        .is_err());
    tx.commit()?;
    Ok(())
}

#[test]
fn missing_original_status_tables_stay_unavailable_at_the_task_cut() -> Result<()> {
    let mut connection = old_connection()?;
    connection.execute_batch(
        "DROP TABLE control_cancellation_obligations; DROP TABLE work_item_delegations;",
    )?;
    migrate_task(&mut connection)?;
    let flags:(bool,bool)=connection.query_row("SELECT control_observed,delegation_observed FROM task_status_source_inventory WHERE singleton=1 AND sealed=1", [], |row|Ok((row.get(0)?,row.get(1)?)))?;
    assert_eq!(flags, (false, false));
    Ok(())
}

#[test]
fn oversized_original_status_material_fails_before_json_decode_and_rolls_back_task_migration(
) -> Result<()> {
    let mut connection = old_connection()?;
    seed_control(&connection, &"invalid original JSON ".repeat(500_000))?;
    let error = migrate_task(&mut connection).unwrap_err();
    assert!(format!("{error:#}").contains("fixed TaskStatus Control source JSON is invalid"));
    assert!(!connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM schema_migrations WHERE version=?1)",
        [TASK_DOMAIN_VERSION],
        |row| row.get::<_, bool>(0)
    )?);
    assert!(!connection.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='task_status_source_inventory')", [], |row|row.get::<_,bool>(0))?);
    assert_eq!(
        connection.query_row(
            "SELECT COUNT(*) FROM control_cancellation_obligations",
            [],
            |row| row.get::<_, u64>(0)
        )?,
        1
    );
    Ok(())
}
