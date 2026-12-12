use super::*;
use rusqlite::params;

#[test]
fn roster_latest_brief_uses_covering_index_then_fetches_one_payload_per_member() -> Result<()> {
    let connection = super::migrated_connection()?;
    let mut statement = connection.prepare(&format!(
        "EXPLAIN QUERY PLAN {AGENT_ROSTER_LATEST_BRIEFS_SQL}"
    ))?;
    let details = statement
        .query_map([], |row| row.get::<_, String>(3))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert!(
        details.iter().any(|detail| detail
            .contains("SEARCH b2 USING COVERING INDEX idx_briefs_agent_latest (agent_id=?)")),
        "{details:?}"
    );
    assert!(
        details
            .iter()
            .any(|detail| detail.starts_with("SEARCH b USING INDEX")
                && detail.ends_with("(evidence_id=?)")),
        "{details:?}"
    );
    assert!(
        details
            .iter()
            .all(|detail| !detail.contains("USE TEMP B-TREE") && !detail.starts_with("SCAN b")),
        "{details:?}"
    );
    Ok(())
}

fn insert_linked_brief(
    connection: &Connection,
    agent_id: &str,
    brief_id: &str,
    event_id: &str,
    event_seq: i64,
) -> Result<()> {
    connection.execute(
        "INSERT INTO briefs (
           evidence_id, agent_id, created_at, kind, preview, payload_json, created_event_seq
         ) VALUES (?1, ?2, '2026-01-01T00:00:00.000Z', 'result', 'preview', '{}', ?3)",
        params![brief_id, agent_id, event_seq],
    )?;
    connection.execute(
        "INSERT INTO audit_events (
           audit_event_id, event_seq, agent_id, kind, created_at, data_json
         ) VALUES (
           ?1, ?2, ?3, 'brief_created', '2026-01-01T00:00:00.000Z',
           json_object('data', json_object('agent_id', ?3, 'brief_id', ?4))
         )",
        params![event_id, event_seq, agent_id, brief_id],
    )?;
    Ok(())
}

#[test]
fn brief_atomic_linkage_scopes_sequences_per_agent() -> Result<()> {
    let connection = super::migrated_connection()?;
    insert_linked_brief(&connection, "alpha", "brief_alpha", "event_alpha", 1)?;
    insert_linked_brief(&connection, "beta", "brief_beta", "event_beta", 1)?;
    assert!(verify_brief_atomic_linkage(&connection)?);

    connection.execute_batch(
        "DROP INDEX briefs_agent_created_event_seq;
         DROP INDEX idx_audit_events_agent_event_seq_unique;",
    )?;
    insert_linked_brief(&connection, "alpha", "brief_two", "event_two", 1)?;
    assert!(!verify_brief_atomic_linkage(&connection)?);
    Ok(())
}
