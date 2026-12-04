//! Terminal queue status decides dropped-reply source availability.

use anyhow::Result;
use rusqlite::{OptionalExtension, Transaction};

use super::TaskResultSettlementRecord;
use crate::types::QueueEntryStatus;

/// Recheck the terminal source in the transaction that admits rendered bytes.
#[cfg(test)]
pub(super) fn terminal_source_admits_tx(
    tx: &Transaction<'_>,
    record: &TaskResultSettlementRecord,
    reply_id: &str,
) -> Result<bool> {
    reply_id_is_available_tx(tx, record, reply_id)
}

pub(super) fn exact_source_is_available_tx(
    tx: &Transaction<'_>,
    record: &TaskResultSettlementRecord,
) -> Result<bool> {
    let Some(result): Option<crate::types::MessageEnvelope> = load(
        tx,
        "SELECT payload_json FROM messages WHERE message_id = ?1",
        &record.message_id,
    )?
    else {
        return Ok(false);
    };
    let Some(reply_id) = crate::wake_contract::agent_message_reply_reference(&result) else {
        return Ok(true);
    };
    reply_id_is_available_tx(tx, record, reply_id)
}

fn reply_id_is_available_tx(
    tx: &Transaction<'_>,
    record: &TaskResultSettlementRecord,
    reply_id: &str,
) -> Result<bool> {
    let Some(queue): Option<crate::types::QueueEntryRecord> = load(
        tx,
        "SELECT payload_json FROM queue_entries WHERE message_id = ?1",
        reply_id,
    )?
    else {
        return Ok(false);
    };
    match queue.status {
        QueueEntryStatus::Dropped | QueueEntryStatus::Quarantined => Ok(false),
        QueueEntryStatus::Aborted => {
            Ok(super::live_turn::closed_admitted_reply_owner_tx(tx, record)?.is_some())
        }
        _ => Ok(true),
    }
}

fn load<T: serde::de::DeserializeOwned>(
    tx: &Transaction<'_>,
    sql: &str,
    id: &str,
) -> Result<Option<T>> {
    tx.query_row(sql, [id], |row| row.get::<_, String>(0))
        .optional()?
        .map(|payload| serde_json::from_str(&payload).map_err(Into::into))
        .transpose()
}
