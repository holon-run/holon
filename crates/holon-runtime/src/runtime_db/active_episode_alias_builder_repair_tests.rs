use crate::runtime_db::migrations::{
    apply_migration, current_schema_version, ensure_migration_table, MIGRATIONS,
};
use anyhow::Result;
use rusqlite::{params, Connection};

const TARGET_VERSION: i64 = 151;

fn migrate_through(connection: &mut Connection, version: i64) -> Result<()> {
    ensure_migration_table(connection)?;
    let current = current_schema_version(connection)?;
    for migration in MIGRATIONS
        .iter()
        .filter(|migration| migration.version > current && migration.version <= version)
    {
        apply_migration(connection, migration)?;
    }
    assert_eq!(current_schema_version(connection)?, version);
    Ok(())
}

fn state(connection: &Connection, agent_id: &str) -> Result<serde_json::Value> {
    let payload: String = connection.query_row(
        "SELECT payload_json FROM agent_states WHERE agent_id = ?1",
        [agent_id],
        |row| row.get(0),
    )?;
    Ok(serde_json::from_str(&payload)?)
}

#[test]
fn migration_151_repairs_only_mismatched_active_episode_states_and_audits_shapes() -> Result<()> {
    let mut connection = Connection::open_in_memory()?;
    migrate_through(&mut connection, TARGET_VERSION - 1)?;
    connection.execute(
        "INSERT INTO runtime_metadata (key, value, created_at, updated_at)
         VALUES ('event_log_epoch', 'test-epoch', '2026-12-22T00:00:00Z', '2026-12-22T00:00:00Z')",
        [],
    )?;

    let insert = |agent_id: &str, working_memory: serde_json::Value| {
        connection.execute(
            "INSERT INTO agent_states (agent_id, status, updated_at, payload_json)
             VALUES (?1, 'idle', '2026-12-22T00:00:00Z', ?2)",
            params![
                agent_id,
                serde_json::json!({ "id": agent_id, "working_memory": working_memory }).to_string()
            ],
        )
    };
    insert(
        "alias-only",
        serde_json::json!({ "active_episode_id": "ep-alias", "compression_epoch": 4 }),
    )?;
    insert(
        "builder-only",
        serde_json::json!({
            "active_episode_builder": { "id": "ep-builder", "source_turn_ids": [] },
            "compression_epoch": 5
        }),
    )?;
    insert(
        "id-mismatch",
        serde_json::json!({
            "active_episode_id": "ep-alias",
            "active_episode_builder": { "id": "ep-builder", "source_turn_ids": [] },
            "compression_epoch": 6
        }),
    )?;
    insert(
        "matching",
        serde_json::json!({
            "active_episode_id": "ep-match",
            "active_episode_builder": { "id": "ep-match", "source_turn_ids": ["turn-a"] },
            "compression_epoch": 7
        }),
    )?;
    insert(
        "explicit-null",
        serde_json::json!({
            "active_episode_id": null,
            "active_episode_builder": null,
            "compression_epoch": 8
        }),
    )?;

    let before_matching = state(&connection, "matching")?;
    let before_null = state(&connection, "explicit-null")?;
    migrate_through(&mut connection, TARGET_VERSION)?;

    for agent_id in ["alias-only", "builder-only", "id-mismatch"] {
        let payload = state(&connection, agent_id)?;
        assert_eq!(
            payload["working_memory"]["active_episode_id"],
            serde_json::Value::Null
        );
        assert_eq!(
            payload["working_memory"]["active_episode_builder"],
            serde_json::Value::Null
        );
        assert!(payload["working_memory"]["compression_epoch"].is_number());
    }
    assert_eq!(state(&connection, "matching")?, before_matching);
    assert_eq!(state(&connection, "explicit-null")?, before_null);

    let repairs = {
        let mut statement = connection.prepare(
            "SELECT agent_id, json_extract(data_json, '$.data.original_shape')
               FROM audit_events
              WHERE kind = 'active_episode_state_repaired'
              ORDER BY agent_id",
        )?;
        let repairs = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        repairs
    };
    assert_eq!(
        repairs,
        vec![
            ("alias-only".to_string(), "alias_only".to_string()),
            ("builder-only".to_string(), "builder_only".to_string()),
            ("id-mismatch".to_string(), "id_mismatch".to_string()),
        ]
    );

    let repaired = state(&connection, "id-mismatch")?;
    migrate_through(&mut connection, TARGET_VERSION)?;
    assert_eq!(state(&connection, "id-mismatch")?, repaired);
    let audit_count: i64 = connection.query_row(
        "SELECT COUNT(*) FROM audit_events WHERE kind = 'active_episode_state_repaired'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(audit_count, 3);
    Ok(())
}
