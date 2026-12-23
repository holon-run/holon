use anyhow::Result;
use holon_storage::{
    conversation::{
        CONVERSATION_ACTIVITY_BEFORE_SQL, CONVERSATION_HISTORY_BEFORE_SQL, HISTORY_AFTER_SQL,
    },
    migrations::{migrate, CONVERSATION_REPLAY_INPUT_SOURCE_SELECT_SQL},
};
use rusqlite::{params, Connection};

const AGENT_ID: &str = "agent-conversation-test";

fn migrated_connection() -> Result<Connection> {
    let mut connection = Connection::open_in_memory()?;
    // The query plans depend on the schema and indexes. The runtime backfills
    // populate business rows in existing databases.
    migrate(&mut connection, |_, _| Ok(()))?;
    Ok(connection)
}

#[test]
fn private_snapshot_lookups_use_business_keys_without_scans_or_sorting() -> Result<()> {
    let connection = migrated_connection()?;
    for (query, keys) in [
        (
            "SELECT prune_revision FROM work_prune_tombstones
             WHERE agent_id=?1 AND family=?2 AND record_id=?3",
            "(agent_id=? AND family=? AND record_id=?)",
        ),
        (
            "SELECT wait_id,availability,revision FROM work_domain_wait_edges
             WHERE agent_id=?1 AND edge_kind=?2 AND source_id=?3 ORDER BY wait_id",
            "(agent_id=? AND edge_kind=? AND source_id=?)",
        ),
        (
            "SELECT 1 FROM work_domain_wait_edges
             WHERE agent_id=?1 AND wait_id=?2 AND availability='pruned'",
            "(agent_id=? AND wait_id=?)",
        ),
        (
            "SELECT head_json FROM work_domain_result_heads
             WHERE agent_id=?1 AND work_item_id=?2",
            "(agent_id=? AND work_item_id=?)",
        ),
    ] {
        let mut statement = connection.prepare(&format!("EXPLAIN QUERY PLAN {query}"))?;
        let count = statement.parameter_count();
        let details = statement
            .query_map(rusqlite::params_from_iter(vec![AGENT_ID; count]), |row| {
                row.get::<_, String>(3)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert!(
            matches!(&details[..], [search] if search.starts_with("SEARCH ") && search.contains(keys)),
            "{query}: {details:?}"
        );
    }
    Ok(())
}

#[test]
fn current_read_queries_use_scoped_indexes() -> Result<()> {
    let connection = migrated_connection()?;
    let bounds = "agent_id=?1 AND identity_incarnation=?2 AND event_seq>?3 AND event_seq<=?4
        AND NOT EXISTS(SELECT 1 FROM current_read_prune_tombstones t
          WHERE t.agent_id=audit_events.agent_id
            AND t.family='event' AND t.record_id=audit_events.audit_event_id)";
    let columns = "audit_event_id,event_seq,data_json,kind,created_at,current_read_revision";
    let key = holon_storage::schema::EVENT_PAGE_KIND_KEY;
    for (sql, index, scans) in [
        (
            format!(
                "SELECT {columns} FROM audit_events WHERE {bounds} ORDER BY event_seq,created_at"
            ),
            "idx_audit_events_current_scope_seq",
            1,
        ),
        (
            format!(
                "SELECT {columns} FROM audit_events WHERE {bounds} AND ({key})=?5
                 UNION ALL
                 SELECT {columns} FROM audit_events WHERE {bounds} AND ({key}) IS NULL
                 ORDER BY event_seq,created_at"
            ),
            "idx_audit_events_current_scope_canonical_kind_seq",
            2,
        ),
    ] {
        let mut statement = connection.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
        let bindings = params![AGENT_ID, 1, 0, 100, "test-event"];
        let bindings = &bindings[..statement.parameter_count()];
        let details = statement
            .query_map(bindings, |row| row.get::<_, String>(3))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(
            details
                .iter()
                .filter(|detail| detail.contains(index)
                    && detail.contains("identity_incarnation=?")
                    && detail.contains("event_seq>? AND event_seq<?"))
                .count(),
            scans,
            "{details:?}"
        );
        assert!(
            details
                .iter()
                .all(|detail| !detail.contains("USE TEMP B-TREE")),
            "{details:?}"
        );
    }

    let plan = connection.query_row(
        "EXPLAIN QUERY PLAN SELECT message_id FROM queue_entries
         WHERE agent_id=?1 AND identity_incarnation=?2 AND status IN ('queued','interrupted')",
        params![AGENT_ID, 1],
        |row| row.get::<_, String>(3),
    )?;
    assert!(
        plan.contains("idx_queue_entries_current_scope_status"),
        "{plan}"
    );
    Ok(())
}

#[test]
fn current_read_scope_watermark_uses_revision_order() -> Result<()> {
    let connection = migrated_connection()?;
    let mut statement = connection.prepare(
        "EXPLAIN QUERY PLAN SELECT MAX(
           COALESCE((SELECT MAX(current_read_revision) FROM queue_entries
                     WHERE agent_id=?1 AND identity_incarnation=?2),0),
           COALESCE((SELECT MAX(current_read_revision) FROM audit_events
                     WHERE agent_id=?1 AND identity_incarnation=?2 AND current_read_revision IS NOT NULL),0),
           COALESCE((SELECT MAX(prune_revision) FROM current_read_prune_tombstones
                     WHERE agent_id=?1),0)
         )",
    )?;
    let details = statement
        .query_map(params![AGENT_ID, 1], |row| row.get::<_, String>(3))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for index in [
        "idx_queue_entries_current_scope_revision",
        "idx_audit_events_current_scope_revision",
    ] {
        assert!(
            details.iter().any(|detail| detail.contains(&format!(
                "USING COVERING INDEX {index} (agent_id=? AND identity_incarnation=?"
            ))),
            "{details:?}"
        );
    }
    assert!(
        details.iter().any(|detail| detail.contains(
            "USING COVERING INDEX idx_current_read_prune_tombstones_scope_revision (agent_id=?)"
        )),
        "{details:?}"
    );
    Ok(())
}

#[test]
fn migration_replay_scan_query_plan_has_no_correlated_turn_scan() -> Result<()> {
    let connection = migrated_connection()?;
    let mut statement = connection.prepare(&format!(
        "EXPLAIN QUERY PLAN {CONVERSATION_REPLAY_INPUT_SOURCE_SELECT_SQL}"
    ))?;
    let details = statement
        .query_map([], |row| row.get::<_, String>(3))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    assert_eq!(
        details
            .iter()
            .filter(|detail| detail.contains("SCAN replay_turn"))
            .count(),
        1,
        "{details:?}"
    );
    assert!(
        details.iter().all(|detail| !detail.contains("CORRELATED")),
        "{details:?}"
    );
    Ok(())
}

#[test]
fn keyset_queries_use_declared_indexes_without_temp_sorting() -> Result<()> {
    let connection = migrated_connection()?;

    let history_plan = connection
        .prepare(&format!(
            "EXPLAIN QUERY PLAN {CONVERSATION_HISTORY_BEFORE_SQL}"
        ))?
        .query_map(params![AGENT_ID, 10_i64, "z", 5_i64, "m", 10_i64], |row| {
            row.get::<_, String>(3)
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    assert!(
        history_plan
            .iter()
            .any(|detail| detail.contains("idx_turn_records_agent_keyset")),
        "history plan did not use keyset index: {history_plan:?}"
    );
    assert!(
        history_plan
            .iter()
            .all(|detail| !detail.contains("USE TEMP B-TREE")),
        "history plan used a temporary sort: {history_plan:?}"
    );

    let forward_plan = connection
        .prepare(&format!("EXPLAIN QUERY PLAN {HISTORY_AFTER_SQL}"))?
        .query_map(params![AGENT_ID, 5_i64, "m", 10_i64, "z", 10_i64], |row| {
            row.get::<_, String>(3)
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    assert!(
        forward_plan
            .iter()
            .any(|detail| detail.contains("idx_turn_records_agent_keyset")),
        "forward history did not seek the native keyset index: {forward_plan:?}"
    );
    assert!(
        forward_plan
            .iter()
            .all(|detail| !detail.contains("USE TEMP B-TREE")),
        "forward history used a temporary sort: {forward_plan:?}"
    );

    let activity_plan = connection
        .prepare(&format!(
            "EXPLAIN QUERY PLAN {CONVERSATION_ACTIVITY_BEFORE_SQL}"
        ))?
        .query_map(
            params![AGENT_ID, "turn", 10_i64, 5_i64, "tool:z", 10_i64],
            |row| row.get::<_, String>(3),
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    assert!(
        activity_plan
            .iter()
            .any(|detail| detail.contains("idx_conversation_sources_agent_turn_activity")),
        "activity plan did not use keyset index: {activity_plan:?}"
    );
    assert!(
        activity_plan
            .iter()
            .all(|detail| !detail.contains("USE TEMP B-TREE")),
        "activity plan used a temporary sort: {activity_plan:?}"
    );
    Ok(())
}

#[test]
fn latest_non_open_work_items_use_agent_updated_index() -> Result<()> {
    let connection = migrated_connection()?;
    let sql = holon_storage::work_item::NON_OPEN_WORK_ITEMS_SQL;
    let mut statement = connection.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
    let query_plan = statement
        .query_map(params![AGENT_ID, 128], |row| row.get::<_, String>(3))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    assert!(
        query_plan
            .iter()
            .any(|detail| detail.contains("idx_work_items_agent_updated")),
        "latest non-open work item query must use the agent/order index: {query_plan:?}"
    );
    assert!(
        query_plan
            .iter()
            .all(|detail| !detail.contains("TEMP B-TREE")),
        "latest non-open work item query must not sort the agent backlog: {query_plan:?}"
    );
    Ok(())
}
