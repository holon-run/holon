//! External trigger lists within a caller-owned read view.

use anyhow::{Context, Result};
use holon_domain::ExternalTriggerRecord;
use rusqlite::{params, Connection};

pub fn decode_external_trigger_payload(payload: &str) -> Result<ExternalTriggerRecord> {
    serde_json::from_str(payload).context("decoding external trigger payload from runtime db")
}

pub fn context_external_triggers_on(
    connection: &Connection,
    agent_id: &str,
) -> Result<Vec<ExternalTriggerRecord>> {
    external_trigger_list_on(
        connection,
        "SELECT payload_json
         FROM external_triggers
         WHERE target_agent_id = ?1
         ORDER BY created_at DESC, external_trigger_id ASC",
        [agent_id],
    )
}

pub fn recent_external_triggers_on(
    connection: &Connection,
    agent_id: &str,
    limit: usize,
) -> Result<Vec<ExternalTriggerRecord>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    external_trigger_list_on(
        connection,
        "SELECT payload_json
         FROM external_triggers
         WHERE target_agent_id = ?1
         ORDER BY created_at DESC, external_trigger_id ASC
         LIMIT ?2",
        params![agent_id, limit],
    )
}

pub fn all_external_triggers_on(connection: &Connection) -> Result<Vec<ExternalTriggerRecord>> {
    let mut records = external_trigger_list_on(
        connection,
        "SELECT payload_json
         FROM external_triggers
         ORDER BY created_at DESC, external_trigger_id ASC",
        [],
    )?;
    records.reverse();
    Ok(records)
}

fn external_trigger_list_on(
    connection: &Connection,
    sql: &str,
    params: impl rusqlite::Params,
) -> Result<Vec<ExternalTriggerRecord>> {
    let mut statement = connection.prepare(sql)?;
    let mut rows = statement.query(params)?;
    let mut records = Vec::<ExternalTriggerRecord>::new();
    while let Some(row) = rows.next()? {
        crate::codec::reserve_source_vec_slot(&mut records)
            .context("trigger list slots allocation")?;
        records.push(decode_external_trigger_payload(row.get_ref(0)?.as_str()?)?);
    }
    Ok(records)
}

pub fn active_external_triggers_on(
    connection: &Connection,
    agent_id: &str,
) -> Result<Vec<ExternalTriggerRecord>> {
    external_trigger_list_on(
        connection,
        "SELECT payload_json FROM external_triggers
         WHERE target_agent_id = ?1 AND status = 'active'
         ORDER BY created_at DESC, external_trigger_id ASC",
        [agent_id],
    )
}
