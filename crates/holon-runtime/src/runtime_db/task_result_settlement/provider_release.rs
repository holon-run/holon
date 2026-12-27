//! Close the gap between a failed consumer and the first actual fallback
//! admission. The producing parent Turn is not the consuming Turn.
use super::*;
use crate::{
    domain::execution_protocol::ExecutionAttemptState,
    runtime::{provider_recovery, resident_task::TaskKey},
    runtime_db::transitions::{queue_mutation_record, QueueMutation, QueueTransitionCommand},
    types::{AuditEvent, QueueEntryStatus},
};
use std::collections::BTreeSet;

// Both Task preparation and the final writer follow the same bounded edges.
// A proposed successor is not evidence that the final mutation enqueues it.
pub(crate) fn consumers_tx(
    tx: &Transaction<'_>,
    command: &QueueTransitionCommand,
) -> Result<BTreeMap<String, String>> {
    let queue = queue_mutation_record(&command.mutation);
    let mut consumers = BTreeMap::new();
    if !matches!(
        queue.status,
        QueueEntryStatus::Processed
            | QueueEntryStatus::Dropped
            | QueueEntryStatus::Aborted
            | QueueEntryStatus::Quarantined
    ) {
        return Ok(consumers);
    }
    let agent = &command.agent_id;
    let mut collect = |turn: &TurnRecord| {
        if turn.agent_id == *agent
            && turn
                .terminal
                .as_ref()
                .is_some_and(|t| provider_recovery::is_recoverable_terminal(t.kind))
        {
            for id in turn
                .idle_input_batch
                .iter()
                .filter_map(|b| b.activation_id.as_ref())
                .chain(turn.live_input_batches.iter().map(|b| &b.activation_id))
            {
                consumers.insert(id.clone(), turn.turn_id.clone());
            }
        }
    };
    if let Some(turn) = &command.turn_record {
        if turn.trigger.as_ref().and_then(|t| t.message_id.as_ref()) == Some(&queue.message_id) {
            // A later Upsert of the source must not release an already
            // committed successor. Only that successor's exit can do so.
            if tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM provider_recovery_successors
                 WHERE agent_id=?1 AND source_turn_id=?2)",
                params![agent, turn.turn_id],
                |row| row.get::<_, bool>(0),
            )? {
                return Ok(consumers);
            }
            collect(turn);
        }
    }
    let mut cursor = queue.message_id.clone();
    let mut seen = BTreeSet::new();
    for _ in 0..64 {
        if !seen.insert(cursor.clone()) {
            break;
        }
        let Some(payload) = tx
            .query_row(
                "SELECT payload_json FROM messages WHERE agent_id=?1 AND message_id=?2",
                params![agent, cursor],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        else {
            break;
        };
        let message: MessageEnvelope = serde_json::from_str(&payload)?;
        let Ok(Some((turn_id, source, kind))) = provider_recovery::continuity_sources(&message)
        else {
            break;
        };
        if message.agent_id != *agent || message.id != cursor {
            break;
        }
        // A directive alone cannot claim another Turn's results.
        let Some(payload) = tx
            .query_row(
                "SELECT t.payload_json FROM provider_recovery_successors p
             JOIN turn_records t ON t.agent_id=p.agent_id AND t.turn_id=p.source_turn_id
             WHERE p.agent_id=?1 AND p.source_turn_id=?2 AND p.successor_message_id=?3",
                params![agent, turn_id, cursor],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        else {
            break;
        };
        let turn: TurnRecord = serde_json::from_str(&payload)?;
        if turn.turn_id != turn_id
            || turn.agent_id != *agent
            || turn.trigger.as_ref().and_then(|t| t.message_id.as_ref()) != Some(&source)
            || turn.terminal.as_ref().map(|t| t.kind) != Some(kind)
        {
            break;
        }
        collect(&turn);
        cursor = source;
    }
    Ok(consumers)
}

enum Release {
    Keep,
    Recheck,
    Settle(TaskResultSettlementDisposition),
}

fn decide_tx(
    tx: &Transaction<'_>,
    record: &TaskResultSettlementRecord,
    now: DateTime<Utc>,
) -> Result<Release> {
    use TaskResultSettlementDisposition as D;
    let Some(task) =
        matching_durable_task_read(&TaskResultSourceRead::new(tx, &record.agent_id), record)?
    else {
        return Ok(Release::Keep);
    };
    if latest_for_message_tx(tx, &record.message_id)?.as_ref() != Some(record) {
        return Ok(Release::Keep);
    }
    let continuation = exact_waiter::closed_continuation_tx(tx, record)?
        .filter(|wait| wait.cancelled_at.is_none() && wait.expires_at.is_none_or(|at| at > now));
    let owner = continuation
        .as_ref()
        .map_or(record.work_item_id.as_deref(), |wait| {
            wait.work_item_id.as_deref()
        });
    if classify_obligation_tx(tx, record, None, owner)? != TaskResultObligation::Recoverable {
        return Ok(Release::Keep);
    }
    if let Some(id) = &record.work_item_id {
        let state: Option<String> = tx
            .query_row(
                "SELECT state FROM work_items WHERE agent_id=?1 AND work_item_id=?2",
                params![record.agent_id, id],
                |row| row.get(0),
            )
            .optional()?;
        match state.as_deref() {
            None => return Ok(Release::Settle(D::OwnerMissing)),
            Some("open") => (),
            _ => return Ok(Release::Settle(D::OwnerClosed)),
        }
    } else if continuation.is_none() && !task.terminal_reentry() {
        let Some(parent) = record.source.parent_turn_id() else {
            return Ok(Release::Keep);
        };
        let payload: String = tx.query_row(
            "SELECT payload_json FROM messages WHERE message_id=?1",
            [&record.message_id],
            |row| row.get(0),
        )?;
        let message: MessageEnvelope = serde_json::from_str(&payload)?;
        if crate::wake_contract::agent_message_reply_reference(&message).is_none()
            && !live_turn::anchor_turn_live_tx(tx, &record.agent_id, parent)?
        {
            return Ok(Release::Settle(D::InvalidOrStale));
        }
    }
    if record.recovery_attempts >= TASK_RESULT_RECOVERY_LIMIT {
        return Ok(Release::Keep);
    }
    Ok(Release::Recheck)
}

pub(crate) fn release_tx(
    tx: &Transaction<'_>,
    command: &QueueTransitionCommand,
    keys: &mut BTreeSet<TaskKey>,
    audits: &mut Vec<AuditEvent>,
) -> Result<()> {
    if matches!(
        command.mutation,
        QueueMutation::SettleWithProviderRecovery { .. }
    ) {
        return Ok(());
    }
    let agent = &command.agent_id;
    let now = queue_mutation_record(&command.mutation).updated_at;
    for (activation, turn_id) in consumers_tx(tx, command)? {
        let rows = admitted_for_activation_tx(tx, agent, &activation)?;
        if rows.is_empty() {
            continue;
        }
        let Some(attempt) = reply_admission_attempt_tx(tx, agent, &activation)? else {
            continue;
        };
        if attempt.state != ExecutionAttemptState::Settled || attempt.agent_id != *agent {
            continue;
        }
        let Some(turn) = live_turn::attached_turn_for_activation_tx(tx, &attempt, true)? else {
            continue;
        };
        if turn.turn_id != turn_id
            || !turn
                .terminal
                .as_ref()
                .is_some_and(|t| provider_recovery::is_recoverable_terminal(t.kind))
        {
            continue;
        }
        let mut disposition = None;
        let mut unanimous = true;
        let mut released = Vec::new();
        let limits = TaskResultWriteLimits::default();
        let mut changed = BTreeSet::new();
        for row in &rows {
            if row.agent_id != *agent
                || row.activation_id.as_ref() != Some(&activation)
                || row.state != TaskResultSettlementState::CallerAdmitted
                || row.next_recheck_at.is_some()
                || row.recovery_paused_at.is_some()
            {
                continue;
            }
            let historical: bool = tx.query_row(
                &format!(
                "SELECT EXISTS(SELECT 1 FROM ({ADMISSION_EVIDENCE_SQL}
                    AND s.agent_id=?1 AND s.activation_id=?2 AND s.result_identity=?3) r
                 WHERE historical=1 AND parent_turn_id IS NOT NULL AND next_recheck_at IS NULL
                   AND recovery_paused_at IS NULL AND NOT EXISTS (
                    SELECT 1 FROM queue_entries q WHERE q.agent_id=r.agent_id
                    AND q.message_id IN (r.message_id,json_extract(r.attempt_payload,'$.source_message_id'),
                      json_extract(r.attempt_source,'$.message_id'),json_extract(r.attempt_source,'$.result_message_id'),
                      json_extract(r.attempt_source,'$.trigger_message_id'))
                    AND q.status IN ('queued','dequeued','interrupted')))"
                ),
                params![agent, activation, row.result_identity],
                |r| r.get(0),
            )?;
            if !historical {
                continue;
            }
            match decide_tx(tx, row, now)? {
                Release::Keep => continue,
                Release::Recheck => unanimous = false,
                Release::Settle(d) => unanimous &= *disposition.get_or_insert(d) == d,
            }
            released.push(row);
        }
        let settled = disposition.filter(|_| unanimous && released.len() == rows.len());
        if let Some(d) = settled {
            let ack =
                prepare_settle_activation_tx(tx, agent, &activation, d, now, limits)?.execute()?;
            ensure!(
                ack.actual_result_ids.len() == rows.len(),
                "provider Result batch changed"
            );
            changed.extend(ack.actual_result_ids);
        } else {
            // Settlement is activation-wide, but each released identity needs
            // a deadline even when a sibling prevents its terminal write.
            for row in released {
                let deadline = row.last_recovery_admitted_at.map_or(now, |at| {
                    now.max(at + recovery_budget::recheck_delay(row.recovery_attempts))
                });
                let ack = select_mark_deferred_tx(
                    tx,
                    &row.message_id,
                    "provider_consumer_released",
                    now,
                    deadline,
                    limits,
                )?
                .materialize(limits)?
                .execute()?;
                ensure!(
                    ack.actual_result_ids == BTreeSet::from([row.result_identity.clone()]),
                    "provider Result recheck changed identity"
                );
                changed.extend(ack.actual_result_ids);
            }
        }
        if !changed.is_empty() {
            audits.push(AuditEvent::legacy(
                "provider_result_responsibility_released",
                serde_json::json!({
                    "agent_id": agent,
                    "activation_id": activation,
                    "turn_id": turn_id,
                    "count": changed.len(),
                    "reason": "provider_chain_terminal",
                    "disposition": settled.map_or("result_recheck", |d| d.as_str()),
                }),
            ));
            keys.extend(
                changed
                    .into_iter()
                    .map(|id| TaskKey::new(TaskFamily::ResultSettlement, id)),
            );
        }
    }
    Ok(())
}
