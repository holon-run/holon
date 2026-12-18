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

fn insert_brief_only(
    connection: &Connection,
    agent_id: &str,
    brief_id: &str,
    event_seq: Option<i64>,
) -> Result<()> {
    connection.execute(
        "INSERT INTO briefs (
           evidence_id, agent_id, created_at, kind, preview, payload_json, created_event_seq
         ) VALUES (?1, ?2, '2026-01-01T00:00:00.000Z', 'result', 'preview', '{}', ?3)",
        params![brief_id, agent_id, event_seq],
    )?;
    Ok(())
}

fn insert_linked_brief(
    connection: &Connection,
    agent_id: &str,
    brief_id: &str,
    event_id: &str,
    event_seq: i64,
) -> Result<()> {
    insert_brief_only(connection, agent_id, brief_id, Some(event_seq))?;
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

fn set_retention_watermark(
    connection: &Connection,
    scope_key: &str,
    oldest_retained_seq: i64,
) -> Result<()> {
    connection.execute(
        "INSERT INTO audit_event_retention_watermarks (scope_key, oldest_retained_seq)
         VALUES (?1, ?2)
         ON CONFLICT(scope_key) DO UPDATE SET oldest_retained_seq = excluded.oldest_retained_seq",
        params![scope_key, oldest_retained_seq],
    )?;
    Ok(())
}

#[test]
fn brief_atomic_linkage_scopes_sequences_per_agent() -> Result<()> {
    let connection = super::migrated_connection()?;
    insert_linked_brief(&connection, "alpha", "brief_alpha", "event_alpha", 1)?;
    insert_linked_brief(&connection, "beta", "brief_beta", "event_beta", 1)?;
    let report = verify_brief_atomic_linkage(&connection)?;
    assert!(report.verified);
    assert_eq!(report.unmatched_linkages(), 0);
    assert_eq!(report.shared_sequences, 0);

    connection.execute_batch(
        "DROP INDEX briefs_agent_created_event_seq;
         DROP INDEX idx_audit_events_agent_event_seq_unique;",
    )?;
    insert_linked_brief(&connection, "alpha", "brief_two", "event_two", 1)?;
    let report = verify_brief_atomic_linkage(&connection)?;
    assert!(!report.verified);
    assert_eq!(report.shared_sequences, 1);
    Ok(())
}

#[test]
fn brief_atomic_linkage_exempts_missing_events_only_strictly_below_same_agent_watermark(
) -> Result<()> {
    // 1. Strictly below same-agent watermark (0 < seq < oldest_retained_seq) is exempt;
    //    NULL linkage remains acceptable.
    let connection = super::migrated_connection()?;
    insert_brief_only(&connection, "alpha", "brief_null", None)?;
    insert_brief_only(&connection, "alpha", "brief_pruned", Some(4))?;
    set_retention_watermark(&connection, "agent:alpha", 5)?;
    let report = verify_brief_atomic_linkage(&connection)?;
    assert!(report.verified, "{report:?}");
    assert_eq!(report.pruned_exempt_linkages, 1);
    assert_eq!(report.missing_linkages, 0);
    assert_eq!(report.mismatched_linkages, 0);
    assert_eq!(report.shared_sequences, 0);

    // 2. Boundary seq == oldest_retained_seq and seq > oldest_retained_seq are NOT exempt.
    for (brief_id, seq) in [("brief_at_boundary", 5), ("brief_above_boundary", 6)] {
        let connection = super::migrated_connection()?;
        insert_brief_only(&connection, "alpha", brief_id, Some(seq))?;
        set_retention_watermark(&connection, "agent:alpha", 5)?;
        let report = verify_brief_atomic_linkage(&connection)?;
        assert!(!report.verified, "{brief_id}: {report:?}");
        assert_eq!(report.missing_linkages, 1, "{brief_id}");
        assert_eq!(report.pruned_exempt_linkages, 0, "{brief_id}");
    }

    // 3. seq <= 0 is NEVER exempt even when watermark > 0.
    for (brief_id, seq) in [("brief_zero", 0), ("brief_negative", -1)] {
        let connection = super::migrated_connection()?;
        insert_brief_only(&connection, "alpha", brief_id, Some(seq))?;
        set_retention_watermark(&connection, "agent:alpha", 10)?;
        let report = verify_brief_atomic_linkage(&connection)?;
        assert!(!report.verified, "{brief_id}: {report:?}");
        assert_eq!(report.missing_linkages, 1, "{brief_id}");
        assert_eq!(report.pruned_exempt_linkages, 0, "{brief_id}");
    }

    // 4. Absent watermark, other agent watermark, host watermark, empty audit_events,
    //    or MIN(event_seq) > created_event_seq must NEVER infer a watermark.
    {
        let connection = super::migrated_connection()?;
        insert_brief_only(&connection, "alpha", "brief_no_wm", Some(3))?;
        set_retention_watermark(&connection, "agent:beta", 100)?;
        set_retention_watermark(&connection, "host", 100)?;
        // Higher retained event for alpha does NOT imply a watermark.
        insert_linked_brief(&connection, "alpha", "brief_later", "event_later", 10)?;
        let report = verify_brief_atomic_linkage(&connection)?;
        assert!(!report.verified, "{report:?}");
        assert_eq!(report.missing_linkages, 1);
        assert_eq!(report.pruned_exempt_linkages, 0);
    }

    // 5. Explicit zero watermark (if CHECK constraint is bypassed) must NOT exempt.
    {
        let connection = super::migrated_connection()?;
        connection.execute_batch(
            "DROP TABLE audit_event_retention_watermarks;
             CREATE TABLE audit_event_retention_watermarks (
               scope_key TEXT PRIMARY KEY,
               oldest_retained_seq INTEGER NOT NULL
             );",
        )?;
        insert_brief_only(&connection, "alpha", "brief_zero_wm", Some(1))?;
        set_retention_watermark(&connection, "agent:alpha", 0)?;
        let report = verify_brief_atomic_linkage(&connection)?;
        assert!(!report.verified, "{report:?}");
        assert_eq!(report.missing_linkages, 1);
        assert_eq!(report.pruned_exempt_linkages, 0);
    }

    Ok(())
}

#[test]
fn brief_atomic_linkage_rejects_present_mismatched_and_duplicate_events_even_below_watermark(
) -> Result<()> {
    // 1. Wrong kind below watermark is a mismatch, NOT an exempt absence.
    {
        let connection = super::migrated_connection()?;
        insert_brief_only(&connection, "alpha", "brief_wrong_kind", Some(3))?;
        set_retention_watermark(&connection, "agent:alpha", 10)?;
        connection.execute(
            "INSERT INTO audit_events (
               audit_event_id, event_seq, agent_id, kind, created_at, data_json
             ) VALUES (
               'event_wrong_kind', 3, 'alpha', 'task_created', '2026-01-01T00:00:00.000Z',
               json_object('data', json_object('agent_id', 'alpha', 'brief_id', 'brief_wrong_kind'))
             )",
            [],
        )?;
        let report = verify_brief_atomic_linkage(&connection)?;
        assert!(!report.verified, "{report:?}");
        assert_eq!(report.mismatched_linkages, 1);
        assert_eq!(report.missing_linkages, 0);
        assert_eq!(report.pruned_exempt_linkages, 0);
    }

    // 2. Wrong brief_id below watermark is a mismatch, NOT an exempt absence.
    {
        let connection = super::migrated_connection()?;
        insert_brief_only(&connection, "alpha", "brief_expected", Some(3))?;
        set_retention_watermark(&connection, "agent:alpha", 10)?;
        connection.execute(
            "INSERT INTO audit_events (
               audit_event_id, event_seq, agent_id, kind, created_at, data_json
             ) VALUES (
               'event_wrong_brief', 3, 'alpha', 'brief_created', '2026-01-01T00:00:00.000Z',
               json_object('data', json_object('agent_id', 'alpha', 'brief_id', 'brief_other'))
             )",
            [],
        )?;
        let report = verify_brief_atomic_linkage(&connection)?;
        assert!(!report.verified, "{report:?}");
        assert_eq!(report.mismatched_linkages, 1);
        assert_eq!(report.pruned_exempt_linkages, 0);
    }

    // 3. Mismatched payload agent_id (while row agent_id matches) below watermark is rejected.
    {
        let connection = super::migrated_connection()?;
        insert_brief_only(&connection, "alpha", "brief_wrong_agent", Some(3))?;
        set_retention_watermark(&connection, "agent:alpha", 10)?;
        connection.execute(
            "INSERT INTO audit_events (
               audit_event_id, event_seq, agent_id, kind, created_at, data_json
             ) VALUES (
               'event_wrong_agent', 3, 'alpha', 'brief_created', '2026-01-01T00:00:00.000Z',
               json_object('data', json_object('agent_id', 'beta', 'brief_id', 'brief_wrong_agent'))
             )",
            [],
        )?;
        let report = verify_brief_atomic_linkage(&connection)?;
        assert!(!report.verified, "{report:?}");
        assert_eq!(report.mismatched_linkages, 1);
        assert_eq!(report.pruned_exempt_linkages, 0);
    }

    // 4. Duplicate events at same (agent_id, seq) below watermark (including one matching +
    //    one extra non-brief event) violate uniqueness and are rejected.
    {
        let connection = super::migrated_connection()?;
        connection.execute_batch("DROP INDEX idx_audit_events_agent_event_seq_unique;")?;
        insert_linked_brief(&connection, "alpha", "brief_dup", "event_dup_1", 3)?;
        set_retention_watermark(&connection, "agent:alpha", 10)?;
        connection.execute(
            "INSERT INTO audit_events (
               audit_event_id, event_seq, agent_id, kind, created_at, data_json
             ) VALUES (
               'event_dup_2', 3, 'alpha', 'task_created', '2026-01-01T00:00:00.000Z', '{}'
             )",
            [],
        )?;
        let report = verify_brief_atomic_linkage(&connection)?;
        assert!(!report.verified, "{report:?}");
        assert_eq!(report.mismatched_linkages, 1);
        assert_eq!(report.pruned_exempt_linkages, 0);
    }

    // 5. A valid unique matching event below watermark still passes cleanly.
    {
        let connection = super::migrated_connection()?;
        insert_linked_brief(&connection, "alpha", "brief_valid_below", "event_valid", 3)?;
        set_retention_watermark(&connection, "agent:alpha", 10)?;
        let report = verify_brief_atomic_linkage(&connection)?;
        assert!(report.verified, "{report:?}");
        assert_eq!(report.pruned_exempt_linkages, 0);
        assert_eq!(report.unmatched_linkages(), 0);
    }

    Ok(())
}

#[test]
fn brief_atomic_linkage_isolates_cross_agent_sequences_and_checks_shared_sequences_globally(
) -> Result<()> {
    // Cross-agent same sequence: alpha pruned below alpha's watermark while beta has a live
    // event at the same sequence -> passes; beta missing without watermark still fails.
    {
        let connection = super::migrated_connection()?;
        insert_brief_only(&connection, "alpha", "brief_alpha_pruned", Some(5))?;
        set_retention_watermark(&connection, "agent:alpha", 10)?;
        insert_linked_brief(&connection, "beta", "brief_beta_live", "event_beta_5", 5)?;
        let report = verify_brief_atomic_linkage(&connection)?;
        assert!(report.verified, "{report:?}");
        assert_eq!(report.pruned_exempt_linkages, 1);
        assert_eq!(report.unmatched_linkages(), 0);

        // Removing beta's event without a beta watermark must fail even though alpha has one.
        connection.execute(
            "DELETE FROM audit_events WHERE audit_event_id = 'event_beta_5'",
            [],
        )?;
        let report = verify_brief_atomic_linkage(&connection)?;
        assert!(!report.verified, "{report:?}");
        assert_eq!(report.pruned_exempt_linkages, 1);
        assert_eq!(report.missing_linkages, 1);
        assert_eq!(report.unmatched_linkages(), 1);
    }

    // Shared sequences below watermark remain forbidden even when all events are pruned.
    {
        let connection = super::migrated_connection()?;
        connection.execute_batch("DROP INDEX briefs_agent_created_event_seq;")?;
        insert_brief_only(&connection, "alpha", "brief_shared_1", Some(4))?;
        insert_brief_only(&connection, "alpha", "brief_shared_2", Some(4))?;
        set_retention_watermark(&connection, "agent:alpha", 10)?;
        let report = verify_brief_atomic_linkage(&connection)?;
        assert!(!report.verified, "{report:?}");
        assert_eq!(report.pruned_exempt_linkages, 2);
        assert_eq!(report.unmatched_linkages(), 0);
        assert_eq!(report.shared_sequences, 1);
    }

    Ok(())
}

#[test]
fn brief_atomic_linkage_persisted_diagnostics_distinguish_exempt_from_real_anomaly() -> Result<()> {
    let mut connection = super::migrated_connection()?;
    // Three legitimately pruned briefs below alpha's watermark...
    insert_brief_only(&connection, "alpha", "brief_pruned_1", Some(1))?;
    insert_brief_only(&connection, "alpha", "brief_pruned_2", Some(2))?;
    insert_brief_only(&connection, "alpha", "brief_pruned_3", Some(3))?;
    set_retention_watermark(&connection, "agent:alpha", 5)?;
    // ...mixed with one real unexempt missing brief (at boundary seq == 5)
    // and one present-but-mismatched event below watermark (seq == 4).
    insert_brief_only(&connection, "alpha", "brief_missing_at_boundary", Some(5))?;
    insert_brief_only(&connection, "alpha", "brief_mismatched_below", Some(4))?;
    connection.execute(
        "INSERT INTO audit_events (
           audit_event_id, event_seq, agent_id, kind, created_at, data_json
         ) VALUES (
           'event_mismatch_4', 4, 'alpha', 'brief_created', '2026-01-01T00:00:00.000Z',
           json_object('data', json_object('agent_id', 'alpha', 'brief_id', 'wrong_id'))
         )",
        [],
    )?;

    SYNC.verify_observer_sync_foundations(&mut connection)?;
    let (verified, detail): (bool, String) = connection.query_row(
        "SELECT verified, detail FROM observer_sync_capability_verifications
         WHERE capability = ?1",
        [BRIEF_ATOMIC_LINKAGE_VERIFIED],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert!(!verified);
    let detail: serde_json::Value = serde_json::from_str(&detail)?;
    assert_eq!(detail["verified"], false);
    assert_eq!(detail["pruned_exempt_linkages"], 3);
    assert_eq!(detail["missing_linkages"], 1);
    assert_eq!(detail["mismatched_linkages"], 1);
    assert_eq!(detail["unmatched_linkages"], 2);
    assert_eq!(detail["shared_sequences"], 0);
    Ok(())
}
