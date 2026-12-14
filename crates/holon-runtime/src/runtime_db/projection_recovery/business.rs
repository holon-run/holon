use std::collections::BTreeMap;

use anyhow::Result;
use chrono::DateTime;
use rusqlite::Connection;

use crate::runtime_db::task_result_settlement::ADMISSION_EVIDENCE_SQL;

const IN_FLIGHT: &str = "in_flight_business";
const LIVE_ADMISSION: &str = "live_task_result_admission";
const CLAIM_CONFLICT: &str = "projection_claim_evidence_conflict";

// v18 renamed queue_entries_current back to queue_entries: it has one
// current row per message. Interjected is the record of an attachment, not
// an independent scheduler claim; its live attempt is checked separately.
// Read the claims and their evidence in one SQLite snapshot.
static EVIDENCE_SQL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    format!(
        r#"
WITH claims AS (
    SELECT agent_id, message_id, identity_incarnation, updated_at
    FROM queue_entries
    WHERE agent_id = ?1 AND status = 'dequeued'
),
attempt_sources AS (
    SELECT a.agent_id, a.attempt_id, a.lifecycle_state, a.identity_incarnation,
           a.terminal_outcome_id,
           json_extract(a.payload_json, '$.terminal_at') AS terminal_at,
           json_extract(a.payload_json, '$.source_message_id') AS explicit_source,
           CASE json_extract(a.source_identity_json, '$.kind')
               WHEN 'queue_message' THEN json_extract(a.source_identity_json, '$.message_id')
               WHEN 'internal_followup' THEN json_extract(a.source_identity_json, '$.message_id')
               WHEN 'task_result' THEN json_extract(a.source_identity_json, '$.result_message_id')
               WHEN 'child_result' THEN json_extract(a.source_identity_json, '$.result_message_id')
               WHEN 'triggered_wait' THEN json_extract(a.source_identity_json, '$.trigger_message_id')
           END AS identity_source
    FROM execution_protocol_attempts a
    WHERE a.agent_id = ?1
),
admissions AS ({ADMISSION_EVIDENCE_SQL} AND s.agent_id = ?1)
SELECT 'active', NULL, NULL, NULL
WHERE EXISTS (SELECT 1 FROM execution_protocol_attempts
              WHERE agent_id = ?1 AND lifecycle_state = 'open')
   OR EXISTS (SELECT 1 FROM tasks
              WHERE owner_agent_id = ?1 AND status IN ('running', 'cancelling'))
UNION ALL
SELECT 'admissions', COUNT(*) - SUM(historical), SUM(historical), NULL
FROM admissions HAVING COUNT(*) > 0
UNION ALL
SELECT 'claim', message_id, updated_at, NULL FROM claims
UNION ALL
SELECT CASE WHEN o.outcome_id IS NOT NULL
                 AND COALESCE(a.explicit_source, a.identity_source) = c.message_id
                 AND (a.identity_source IS NULL OR a.identity_source = c.message_id)
                 AND (a.identity_incarnation IS NULL OR c.identity_incarnation IS NULL
                      OR a.identity_incarnation = c.identity_incarnation)
            THEN CASE WHEN a.lifecycle_state = 'settled' THEN 'terminal' ELSE 'unclear' END
            ELSE 'invalid' END,
       c.message_id, c.updated_at, a.terminal_at
FROM claims c
JOIN attempt_sources a ON a.agent_id = c.agent_id
    AND (a.explicit_source = c.message_id OR a.identity_source = c.message_id
         OR a.attempt_id = 'activation:message:' || c.message_id)
LEFT JOIN execution_protocol_outcomes o ON o.agent_id = a.agent_id
    AND o.outcome_id = a.terminal_outcome_id AND o.attempt_id = a.attempt_id
    AND (o.identity_incarnation IS NULL OR a.identity_incarnation IS NULL
         OR o.identity_incarnation = a.identity_incarnation)
WHERE a.lifecycle_state <> 'open'
UNION ALL
SELECT CASE WHEN t.identity_incarnation IS NULL OR c.identity_incarnation IS NULL
                 OR t.identity_incarnation = c.identity_incarnation
            THEN 'terminal' ELSE 'invalid' END,
       c.message_id, c.updated_at, t.completed_at
FROM claims c
JOIN turn_records t ON t.agent_id = c.agent_id AND t.trigger_message_id = c.message_id
WHERE t.terminal_kind IN ('completed', 'aborted', 'baseline_over_budget',
                          'deferred_to_fallback', 'provider_failed_needs_recovery')
UNION ALL
SELECT CASE WHEN d.target_agent_id = c.agent_id THEN 'terminal' ELSE 'invalid' END,
       c.message_id, c.updated_at, d.terminal_at
FROM claims c
JOIN agent_message_deliveries d ON d.message_id = c.message_id
WHERE d.state IN ('consumed', 'failed', 'cancelled_by_deletion')
UNION ALL
SELECT CASE WHEN s.agent_id <> c.agent_id
                 OR (s.identity_incarnation IS NOT NULL AND c.identity_incarnation IS NOT NULL
                     AND s.identity_incarnation <> c.identity_incarnation)
            THEN 'invalid'
            WHEN s.state = 'settled' THEN 'terminal' ELSE 'pending_result' END,
       c.message_id, c.updated_at, s.settled_at
FROM claims c
JOIN task_result_settlements s ON s.message_id = c.message_id
"#
    )
});

#[derive(Default)]
struct ClaimEvidence {
    settled: bool,
    stale: bool,
    invalid: bool,
    pending_result: bool,
}

pub(crate) fn persisted_business_blocker(
    connection: &Connection,
    agent_id: &str,
) -> Result<Option<&'static str>> {
    let mut statement = connection.prepare_cached(&EVIDENCE_SQL)?;
    let mut rows = statement.query([agent_id])?;
    let mut claims = BTreeMap::<String, ClaimEvidence>::new();
    while let Some(row) = rows.next()? {
        let kind: String = row.get(0)?;
        if kind == "active" {
            return Ok(Some(IN_FLIGHT));
        }
        if kind == "admissions" {
            let live: i64 = row.get(1)?;
            let historical: i64 = row.get(2)?;
            tracing::info!(
                agent_id,
                live,
                historical,
                "projection task result admissions"
            );
            if live > 0 {
                return Ok(Some(LIVE_ADMISSION));
            }
            continue;
        }
        let claim = claims.entry(row.get(1)?).or_default();
        match kind.as_str() {
            "claim" => {}
            "invalid" => claim.invalid = true,
            "pending_result" => claim.pending_result = true,
            "terminal" | "unclear" => {
                let claimed_at: String = row.get(2)?;
                let settled_at: Option<String> = row.get(3)?;
                match (
                    DateTime::parse_from_rfc3339(&claimed_at),
                    settled_at.and_then(|time| DateTime::parse_from_rfc3339(&time).ok()),
                ) {
                    (Ok(claimed_at), Some(settled_at))
                        if settled_at >= claimed_at && kind == "terminal" =>
                    {
                        claim.settled = true;
                    }
                    (Ok(claimed_at), Some(settled_at)) if settled_at >= claimed_at => {
                        claim.invalid = true;
                    }
                    (Ok(_), Some(_)) => claim.stale = true,
                    _ => claim.invalid = true,
                }
            }
            _ => unreachable!("unexpected projection claim evidence kind"),
        }
    }

    // Queue rows have no attempt-generation fence. A terminal record older
    // than the claim may belong to a prior admission and cannot clear it.
    // A second, valid settlement can supersede an older terminal record.
    let mut conflict = false;
    for claim in claims.values() {
        if claim.invalid
            || (claim.settled && claim.pending_result)
            || (!claim.settled && claim.stale)
        {
            conflict = true;
        } else if !claim.settled {
            return Ok(Some(IN_FLIGHT));
        }
    }
    Ok(conflict.then_some(CLAIM_CONFLICT))
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime_db::RuntimeDb;
    use rusqlite::params;

    const AGENT: &str = "projection-recovery-test";
    const CLAIMED: &str = "2026-01-02T03:04:05.000002+00:00";
    const BEFORE: &str = "2026-01-02T03:04:05.000001Z";
    const AFTER: &str = "2026-01-02T03:04:05.000003Z";

    fn with_db(test: impl Fn(&Connection) -> Result<()>) -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = RuntimeDb::open_and_migrate(&dir.path().join("db"), &dir.path().join("lock"))?;
        db.transaction(|tx| {
            test(tx)?;
            Ok(())
        })
    }

    fn queue(conn: &Connection, message: &str, status: &str) -> Result<()> {
        conn.execute(
            "INSERT INTO queue_entries
             (message_id,agent_id,priority,status,created_at,updated_at,payload_json)
             VALUES (?1,?2,'normal',?3,?4,?4,'{}')",
            params![message, AGENT, status, CLAIMED],
        )?;
        Ok(())
    }

    fn attempt(
        conn: &Connection,
        id: &str,
        source: &str,
        state: &str,
        terminal_at: Option<&str>,
    ) -> Result<()> {
        conn.execute(
            "INSERT INTO execution_protocol_attempts
             (agent_id,attempt_id,lifecycle_state,source_identity_json,source_generation,
              terminal_outcome_id,payload_json)
             VALUES (?1,?2,?3,json_object('kind','queue_message','message_id',?4),
                     1,CASE WHEN ?5 IS NOT NULL THEN ?2 END,json_object('terminal_at',?5))",
            params![AGENT, id, state, source, terminal_at],
        )?;
        Ok(())
    }

    fn outcome(conn: &Connection, id: &str) -> Result<()> {
        conn.execute(
            "INSERT INTO execution_protocol_outcomes (agent_id,outcome_id,attempt_id,payload_json)
             VALUES (?1,?2,?2,'{}')",
            params![AGENT, id],
        )?;
        Ok(())
    }

    #[test]
    fn historical_queue_states_do_not_block_but_a_current_claim_does() -> Result<()> {
        with_db(|conn| {
            queue(conn, "interjected", "interjected")?;
            queue(conn, "processed", "processed")?;
            queue(conn, "interrupted", "interrupted")?;
            queue(conn, "queued", "queued")?;
            assert_eq!(persisted_business_blocker(conn, AGENT)?, None);
            queue(conn, "dequeued", "dequeued")?;
            assert_eq!(persisted_business_blocker(conn, AGENT)?, Some(IN_FLIGHT));
            assert_eq!(persisted_business_blocker(conn, "other")?, None);
            Ok(())
        })
    }

    #[test]
    fn open_attempt_and_running_or_cancelling_task_block_without_a_queue_claim() -> Result<()> {
        with_db(|conn| {
            for status in ["running", "cancelling", "completed"] {
                conn.execute(
                    "INSERT INTO tasks
                     (task_id,owner_agent_id,kind,status,revision,created_at,updated_at,payload_json)
                     VALUES ('task',?1,'command',?2,1,?3,?3,'{}')
                     ON CONFLICT(task_id) DO UPDATE SET status=excluded.status",
                    params![AGENT, status, CLAIMED],
                )?;
                assert_eq!(
                    persisted_business_blocker(conn, AGENT)?,
                    (status != "completed").then_some(IN_FLIGHT),
                );
            }
            attempt(conn, "open", "source", "open", None)?;
            assert_eq!(persisted_business_blocker(conn, AGENT)?, Some(IN_FLIGHT));
            Ok(())
        })
    }

    #[test]
    fn settled_current_claim_requires_matching_outcome_and_time() -> Result<()> {
        with_db(|conn| {
            queue(conn, "dequeued", "dequeued")?;
            attempt(conn, "older", "dequeued", "interrupted", Some(BEFORE))?;
            outcome(conn, "older")?;
            assert_eq!(
                persisted_business_blocker(conn, AGENT)?,
                Some(CLAIM_CONFLICT)
            );

            attempt(conn, "newer", "dequeued", "settled", Some(AFTER))?;
            assert_eq!(
                persisted_business_blocker(conn, AGENT)?,
                Some(CLAIM_CONFLICT)
            );
            outcome(conn, "newer")?;
            assert_eq!(persisted_business_blocker(conn, AGENT)?, None);
            // This read does not fix a stale dequeued marker.
            assert_eq!(
                conn.query_row("SELECT status FROM queue_entries", [], |row| row
                    .get::<_, String>(0))?,
                "dequeued",
            );
            Ok(())
        })
    }

    #[test]
    fn terminal_admission_does_not_pin_a_missing_projection() -> Result<()> {
        with_db(|conn| {
            admission(conn)?;
            attempt(conn, "activation", "source", "settled", Some(AFTER))?;
            conn.execute(
                "INSERT INTO turn_records(turn_id,turn_index,agent_id,created_at,payload_json)
                 VALUES ('turn',1,?1,?2,'{}')",
                params![AGENT, BEFORE],
            )?;
            assert_eq!(
                persisted_business_blocker(conn, AGENT)?,
                Some(LIVE_ADMISSION)
            );
            for kind in [
                "completed",
                "provider_failed_needs_recovery",
                "aborted",
                "interrupted",
            ] {
                conn.execute(
                    "UPDATE turn_records SET terminal_kind=?1, completed_at=?2",
                    params![kind, AFTER],
                )?;
                assert_eq!(persisted_business_blocker(conn, AGENT)?, None, "{kind}");
            }
            conn.execute(
                "UPDATE execution_protocol_attempts SET lifecycle_state='interrupted'",
                [],
            )?;
            assert_eq!(persisted_business_blocker(conn, AGENT)?, None);
            conn.execute(
                "UPDATE execution_protocol_attempts SET lifecycle_state='open'",
                [],
            )?;
            assert_eq!(persisted_business_blocker(conn, AGENT)?, Some(IN_FLIGHT));
            Ok(())
        })
    }

    fn admission(conn: &Connection) -> Result<()> {
        conn.execute(
            "INSERT INTO task_result_settlements
                 (result_identity,agent_id,task_id,message_id,rejoin_generation,parent_turn_id,
                  state,activation_id,created_at,updated_at,admitted_at,payload_json)
                 VALUES ('result',?1,'task','result',1,'turn','caller_admitted',
                         'activation',?2,?2,?2,'{}')",
            params![AGENT, CLAIMED],
        )?;
        Ok(())
    }

    #[test]
    fn task_result_admission_blocks_and_its_settlement_clears_the_claim() -> Result<()> {
        with_db(|conn| {
            queue(conn, "result", "dequeued")?;
            admission(conn)?;
            assert_eq!(
                persisted_business_blocker(conn, AGENT)?,
                Some(LIVE_ADMISSION)
            );
            conn.execute(
                "UPDATE task_result_settlements SET state='settled', disposition='model_delivered',
                 settled_at=?1, updated_at=?1",
                [AFTER],
            )?;
            assert_eq!(persisted_business_blocker(conn, AGENT)?, None);
            Ok(())
        })
    }
}
