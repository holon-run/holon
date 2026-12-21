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
