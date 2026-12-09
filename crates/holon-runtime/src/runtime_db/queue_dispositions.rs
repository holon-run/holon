//! Metadata-only operator views; never consult the original Message.
use anyhow::{ensure, Result};
use chrono::{DateTime, Utc};
use holon_client::wire::{
    QueueDispositionCounts, QueueDispositionEntry, QueueDispositionsPage, QueueDispositionsQuery,
};
use holon_domain::{
    runtime_event::RuntimeEventKind, AuditEvent, QueueDisposition, QueueDispositionAuditEvent,
};
use holon_storage::codec::{parse_timestamp, timestamp};
use rusqlite::{params, Transaction, TransactionBehavior};

use super::{context_inputs::ContextDurableRead, RuntimeDb};
use crate::types::AgentRegistryStatus;

fn active_incarnation(tx: &Transaction<'_>, agent_id: &str) -> Result<Option<u64>> {
    Ok(ContextDurableRead::new(tx, agent_id)
        .identity_fact()?
        .filter(|identity| identity.status == AgentRegistryStatus::Active)
        .map(|identity| identity.incarnation))
}

/// Append the audit and its metadata-only operator projection in the caller's
/// queue transition transaction. A duplicate decision aborts the transaction.
pub(super) fn append_queue_disposition_tx(
    tx: &Transaction<'_>,
    decision: &QueueDispositionAuditEvent,
    disposed_at: DateTime<Utc>,
    activation_id: Option<&str>,
) -> Result<()> {
    let kind = match decision.disposition {
        QueueDisposition::Degraded => RuntimeEventKind::QueueMessageDegraded,
        QueueDisposition::DeadLettered => RuntimeEventKind::QueueMessageDeadLettered,
    };
    let mut event = AuditEvent::typed(kind, decision)?;
    event.created_at = disposed_at;
    let (event, _) = super::evidence::append_audit_event_tx(tx, Some(&decision.agent_id), &event)?;
    tx.execute(
        "INSERT INTO queue_message_dispositions (
            agent_id, identity_incarnation, message_id, disposition, event_seq,
            audit_event_id, disposed_at, payload_json, activation_id
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        params![
            decision.agent_id,
            decision.identity_incarnation,
            decision.message_id,
            decision.disposition.as_str(),
            event.event_seq,
            event.id,
            timestamp(disposed_at),
            serde_json::to_string(decision)?,
            activation_id,
        ],
    )?;
    Ok(())
}

impl RuntimeDb {
    pub fn queue_dispositions(
        &self,
        agent_id: &str,
        query: &QueueDispositionsQuery,
    ) -> Result<Option<QueueDispositionsPage>> {
        let cursor = query.cursor_position().map_err(anyhow::Error::msg)?;
        let limit = usize::from(query.limit.unwrap_or(50).clamp(1, 200));
        let disposition = query.disposition.map(QueueDisposition::as_str);
        self.with_read(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
            let Some(incarnation) = active_incarnation(&tx, agent_id)? else {
                return Ok(None);
            };
            if cursor.is_some_and(|(cursor_incarnation, _)| cursor_incarnation != incarnation) {
                return Ok(None);
            }
            let counts = tx.query_row(
                "SELECT COUNT(*) FILTER (WHERE disposition='degraded'),
                        COUNT(*) FILTER (WHERE disposition='dead_lettered'),
                        COUNT(*) FILTER (WHERE disposition='dead_lettered' AND acknowledged_at IS NULL)
                 FROM queue_message_dispositions
                 WHERE agent_id=?1 AND identity_incarnation=?2",
                params![agent_id, incarnation],
                |row| {
                    Ok(QueueDispositionCounts {
                        degraded: row.get(0)?,
                        dead_lettered: row.get(1)?,
                        unacknowledged_dead_letters: row.get(2)?,
                    })
                },
            )?;
            let (entries, next_cursor) = {
                let mut stmt = tx.prepare(
                    "SELECT event_seq, payload_json, disposed_at, acknowledged_at
                     FROM queue_message_dispositions
                     WHERE agent_id=?1 AND identity_incarnation=?2
                       AND (?3 IS NULL OR event_seq < ?3)
                       AND (?4 IS NULL OR disposition = ?4)
                       AND (?5 OR acknowledged_at IS NULL)
                     ORDER BY event_seq DESC LIMIT ?6",
                )?;
                let mut rows = stmt.query(params![
                    agent_id,
                    incarnation,
                    cursor.map(|(_, seq)| seq),
                    disposition,
                    query.include_acknowledged,
                    limit + 1,
                ])?;
                let mut entries = Vec::new();
                let mut last_seq = 0_i64;
                let mut next_cursor = None;
                while let Some(row) = rows.next()? {
                    if entries.len() == limit {
                        next_cursor = Some(format!("{incarnation}:{last_seq}"));
                        break;
                    }
                    last_seq = row.get(0)?;
                    let payload: String = row.get(1)?;
                    let decision: QueueDispositionAuditEvent = serde_json::from_str(&payload)?;
                    ensure!(
                        decision.agent_id == agent_id && decision.identity_incarnation == incarnation,
                        "queue disposition does not match its stored scope"
                    );
                    let disposed_at: String = row.get(2)?;
                    let acknowledged_at: Option<String> = row.get(3)?;
                    entries.push(QueueDispositionEntry {
                        decision,
                        disposed_at: parse_timestamp(&disposed_at)?,
                        acknowledged_at: acknowledged_at.as_deref().map(parse_timestamp).transpose()?,
                    });
                }
                (entries, next_cursor)
            };
            tx.commit()?;
            Ok(Some(QueueDispositionsPage {
                agent_id: agent_id.to_owned(),
                identity_incarnation: incarnation,
                counts,
                entries,
                next_cursor,
            }))
        })
    }

    /// False deliberately conflates stale incarnation, missing agent/entry,
    /// and a non-dead-letter disposition. Repeat acknowledgements are no-ops.
    pub fn acknowledge_queue_dead_letter(
        &self,
        agent_id: &str,
        incarnation: u64,
        message_id: &str,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        self.transaction(|tx| {
            if active_incarnation(tx, agent_id)? != Some(incarnation) {
                return Ok(false);
            }
            let changed = tx.execute(
                "UPDATE queue_message_dispositions SET acknowledged_at=?4
                 WHERE agent_id=?1 AND identity_incarnation=?2 AND message_id=?3
                   AND disposition='dead_lettered' AND acknowledged_at IS NULL",
                params![agent_id, incarnation, message_id, timestamp(now)],
            )?;
            Ok(changed != 0
                || tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM queue_message_dispositions
                     WHERE agent_id=?1 AND identity_incarnation=?2 AND message_id=?3
                       AND disposition='dead_lettered' AND acknowledged_at IS NOT NULL)",
                    params![agent_id, incarnation, message_id],
                    |row| row.get::<_, bool>(0),
                )?)
        })
    }
}
