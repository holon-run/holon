//! Durable Wait rows shared by runtime writes and SQLite tests.

use anyhow::{Context, Result};
use holon_domain::{WaitConditionKind, WaitConditionRecord, WaitConditionStatus};
use rusqlite::{params, Connection, Statement, Transaction};
use serde::{de::value::BorrowedStrDeserializer, Deserialize};

use crate::codec::{borrowed_sql_text, parse_optional_timestamp, parse_timestamp};

pub struct WaitRow<'a> {
    pub created_at: &'a str,
    pub updated_at: &'a str,
    pub expires_at: Option<&'a str>,
    pub resolved_at: Option<&'a str>,
    pub cancelled_at: Option<&'a str>,
    pub triggered_at: Option<&'a str>,
    pub wake_sources_json: &'a str,
    pub continuation_json: Option<&'a str>,
    pub payload_json: &'a str,
}

pub fn upsert_wait_row_tx(
    tx: &Transaction<'_>,
    record: &WaitConditionRecord,
    status: &str,
    kind: &str,
    row: WaitRow<'_>,
) -> Result<usize> {
    Ok(tx.execute(
        "INSERT INTO wait_conditions (
            wait_condition_id, agent_id, work_item_id, status, kind, source,
            subject_ref, waiting_for, created_at, updated_at, expires_at,
            resolved_at, cancelled_at, last_turn_id, trigger_message_id, triggered_at,
            wake_sources_json, continuation_json, payload_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
         ON CONFLICT(wait_condition_id) DO UPDATE SET
            agent_id = excluded.agent_id,
            work_item_id = excluded.work_item_id,
            status = excluded.status,
            kind = excluded.kind,
            source = excluded.source,
            subject_ref = excluded.subject_ref,
            waiting_for = excluded.waiting_for,
            created_at = excluded.created_at,
            updated_at = excluded.updated_at,
            expires_at = excluded.expires_at,
            resolved_at = excluded.resolved_at,
            cancelled_at = excluded.cancelled_at,
            last_turn_id = excluded.last_turn_id,
            trigger_message_id = excluded.trigger_message_id,
            triggered_at = excluded.triggered_at,
            wake_sources_json = excluded.wake_sources_json,
            continuation_json = excluded.continuation_json,
            payload_json = excluded.payload_json
         WHERE excluded.updated_at >= wait_conditions.updated_at",
        params![
            record.id,
            record.agent_id,
            record.work_item_id,
            status,
            kind,
            record.source,
            record.subject_ref,
            record.waiting_for,
            row.created_at,
            row.updated_at,
            row.expires_at,
            row.resolved_at,
            row.cancelled_at,
            record.turn_id,
            record.trigger_message_id(),
            row.triggered_at,
            row.wake_sources_json,
            row.continuation_json,
            row.payload_json,
        ],
    )?)
}

pub fn cancel_wait_row_tx(
    tx: &Transaction<'_>,
    wait_id: &str,
    updated_at: &str,
    payload_json: &str,
) -> Result<usize> {
    Ok(tx.execute(
        "UPDATE wait_conditions
             SET status = 'cancelled',
                 updated_at = ?1,
                 resolved_at = NULL,
                 cancelled_at = ?1,
                 payload_json = ?2
             WHERE wait_condition_id = ?3",
        params![updated_at, payload_json, wait_id],
    )?)
}

pub fn prepare_unresolved_replacements<'tx>(tx: &'tx Transaction<'_>) -> Result<Statement<'tx>> {
    tx.prepare(
        "SELECT wait_condition_id, payload_json FROM wait_conditions
             WHERE agent_id = ?1
               AND work_item_id IS ?2
               AND wait_condition_id != ?3
               AND status IN ('active', 'triggered')",
    )
    .map_err(Into::into)
}

/// Convert an [`anyhow::Error`] from row decoding into a [`rusqlite::Error`]
/// that preserves the original message. Previously these errors were mapped to
/// [`rusqlite::Error::InvalidQuery`] whose Display text ("Query is not
/// read-only") is completely unrelated to the actual failure (e.g. a malformed
/// timestamp or invalid enum value), making diagnosis nearly impossible.
pub fn wait_condition_decode_error(e: anyhow::Error) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        0,
        rusqlite::types::Type::Text,
        format!("{e:#}").into(),
    )
}

fn optional_sql_text<'row>(
    row: &'row rusqlite::Row<'_>,
    column: usize,
) -> rusqlite::Result<Option<&'row str>> {
    if row.get_ref(column)?.data_type() == rusqlite::types::Type::Null {
        Ok(None)
    } else {
        borrowed_sql_text(row, column).map(Some)
    }
}

pub fn decode_wait_condition_row(row: &rusqlite::Row<'_>) -> Result<WaitConditionRecord> {
    // Validate column types before parsing JSON or timestamps to preserve error order.
    let id = borrowed_sql_text(row, 0)?;
    let agent_id = borrowed_sql_text(row, 1)?;
    let work_item_id = optional_sql_text(row, 2)?;
    let status_str = borrowed_sql_text(row, 3)?;
    let kind_str = borrowed_sql_text(row, 4)?;
    let source = optional_sql_text(row, 5)?;
    let subject_ref = optional_sql_text(row, 6)?;
    let waiting_for = borrowed_sql_text(row, 7)?;
    let created_at_str = borrowed_sql_text(row, 8)?;
    let updated_at_str = borrowed_sql_text(row, 9)?;
    let expires_at_str = optional_sql_text(row, 10)?;
    let resolved_at_str = optional_sql_text(row, 11)?;
    let cancelled_at_str = optional_sql_text(row, 12)?;
    let turn_id = optional_sql_text(row, 13)?;
    let trigger_message_id = optional_sql_text(row, 14)?;
    let triggered_at_str = optional_sql_text(row, 15)?;
    let wake_sources_json = borrowed_sql_text(row, 16)?;
    let continuation_json = optional_sql_text(row, 17)?;

    let status = WaitConditionStatus::deserialize(
        BorrowedStrDeserializer::<serde_json::Error>::new(status_str),
    )
    .context("parsing wait condition status")?;
    let kind =
        WaitConditionKind::deserialize(BorrowedStrDeserializer::<serde_json::Error>::new(kind_str))
            .context("parsing wait condition kind")?;
    let wake_sources =
        serde_json::from_str(wake_sources_json).context("parsing wake_sources_json")?;
    let continuation = continuation_json
        .map(serde_json::from_str)
        .transpose()
        .context("parsing continuation_json")?;
    Ok(WaitConditionRecord {
        id: id.to_owned(),
        agent_id: agent_id.to_owned(),
        work_item_id: work_item_id.map(str::to_owned),
        status,
        kind,
        source: source.map(str::to_owned),
        subject_ref: subject_ref.map(str::to_owned),
        waiting_for: waiting_for.to_owned(),
        wake_sources,
        continuation,
        created_at: parse_timestamp(created_at_str)?,
        updated_at: parse_timestamp(updated_at_str)?,
        expires_at: parse_optional_timestamp(expires_at_str)?,
        resolved_at: parse_optional_timestamp(resolved_at_str)?,
        cancelled_at: parse_optional_timestamp(cancelled_at_str)?,
        turn_id: turn_id.map(str::to_owned),
        trigger_message_id: trigger_message_id.map(str::to_owned),
        triggered_at: parse_optional_timestamp(triggered_at_str)?,
    })
}

pub fn context_active_waits_on(
    connection: &Connection,
    agent_id: &str,
) -> Result<Vec<WaitConditionRecord>> {
    let mut statement = connection.prepare(
        "SELECT wait_condition_id, agent_id, work_item_id, status, kind, source,
            subject_ref, waiting_for, created_at, updated_at, expires_at,
            resolved_at, cancelled_at, last_turn_id, trigger_message_id, triggered_at,
            wake_sources_json, continuation_json
         FROM wait_conditions
         WHERE agent_id = ?1 AND status = 'active'
         ORDER BY updated_at DESC, created_at DESC, wait_condition_id ASC",
    )?;
    active_wait_records(&mut statement, [agent_id])
}

pub fn all_active_waits_on(connection: &Connection) -> Result<Vec<WaitConditionRecord>> {
    let mut statement = connection.prepare(
        "SELECT wait_condition_id, agent_id, work_item_id, status, kind, source,
            subject_ref, waiting_for, created_at, updated_at, expires_at,
            resolved_at, cancelled_at, last_turn_id, trigger_message_id, triggered_at,
            wake_sources_json, continuation_json
         FROM wait_conditions
         WHERE status = 'active'
         ORDER BY updated_at DESC, created_at DESC, wait_condition_id ASC",
    )?;
    active_wait_records(&mut statement, [])
}

fn active_wait_records(
    statement: &mut rusqlite::Statement<'_>,
    params: impl rusqlite::Params,
) -> Result<Vec<WaitConditionRecord>> {
    let mut rows = statement.query(params)?;
    let mut records = Vec::<WaitConditionRecord>::new();
    while let Some(row) = rows
        .next()
        .map_err(|error| anyhow::anyhow!("reading wait conditions: {error}"))?
    {
        crate::codec::reserve_source_vec_slot(&mut records)?;
        let record = decode_wait_condition_row(row).map_err(|error| {
            anyhow::anyhow!(
                "reading wait conditions: {}",
                wait_condition_decode_error(error)
            )
        })?;
        records.push(record);
    }
    Ok(records)
}
