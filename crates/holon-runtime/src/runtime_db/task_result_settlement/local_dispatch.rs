//! A local send rejection parks the existing grant; it is not delivery.

use super::*;
use crate::{
    domain::execution_protocol::{
        ExecutionAttempt, ExecutionAttemptState, ExecutionSourceIdentity, ExecutionWaitIngress,
    },
    runtime_error::RuntimeErrorDomain,
    types::{
        AdmissionContext, AuthorityClass, MessageDeliverySurface, MessageEnvelope, MessageKind,
        MessageOrigin, QueueEntryRecord, QueueEntryStatus, TurnRecord, TurnTerminalKind,
        WaitConditionRecord, WaitConditionStatus,
    },
};
use rusqlite::OptionalExtension;

fn is_local_dispatch_rejection(turn: &TurnRecord) -> bool {
    turn.terminal
        .as_ref()
        .is_some_and(|terminal| terminal.kind == TurnTerminalKind::Aborted)
        && turn.runtime_failure.as_ref().is_some_and(|failure| {
            failure.domain == RuntimeErrorDomain::Conflict
                && failure.code == "provider_dispatch_rejected"
                && !failure.retryable
        })
}

pub(crate) fn pause_local_dispatch_rejected_tx(
    tx: &Transaction<'_>,
    queue: &QueueEntryRecord,
    turn: &TurnRecord,
    activation_id: &str,
    delivery: Option<&TaskResultActivationSettlement>,
) -> Result<Vec<String>> {
    if queue.status != QueueEntryStatus::Aborted || !is_local_dispatch_rejection(turn) {
        return Ok(Vec::new());
    }
    anyhow::ensure!(
        delivery.is_none(),
        "local dispatch rejection cannot settle task-result delivery"
    );
    let records = admitted_for_activation_tx(tx, &queue.agent_id, activation_id)?;
    if records.is_empty() {
        return Ok(Vec::new());
    }
    let attempt = reply_admission_attempt_tx(tx, &queue.agent_id, activation_id)?
        .ok_or_else(|| anyhow::anyhow!("local dispatch stop lost its execution attempt"))?;
    anyhow::ensure!(
        attempt.state == ExecutionAttemptState::Settled
            && attempt.source_message_id.as_deref() == Some(queue.message_id.as_str()),
        "local dispatch stop must retain its canonical selected grant"
    );
    let attached = live_turn::attached_turn_for_activation_tx(tx, &attempt, true)?;
    if attached.as_ref() != Some(turn) {
        for record in &records {
            anyhow::ensure!(
                batchless_exact_root_matches_tx(tx, &attempt, turn, record)?,
                "local dispatch stop must retain its canonical selected grant"
            );
        }
    }
    let now = queue.updated_at;
    let mut changed = Vec::new();
    for mut record in records {
        if !record_matches_durable_task_tx(tx, &record)?
            || (record.recovery_paused_at.is_some()
                && record.deferred_reason.as_deref() == Some("provider_dispatch_rejected")
                && record.next_recheck_at.is_none())
        {
            continue;
        }
        record.recovery_paused_at = Some(now);
        record.deferred_reason = Some("provider_dispatch_rejected".into());
        record.deferred_at = Some(now);
        record.next_recheck_at = None;
        record.updated_at = now;
        if update_tx(tx, &record)? {
            changed.push(record.result_identity);
        }
    }
    Ok(changed)
}

// Exact WaitFor roots admit their selected grant without a sender-input batch.
// The resolved wait and its source retain the captured task and consuming owner.
fn batchless_exact_root_matches_tx(
    tx: &Transaction<'_>,
    attempt: &ExecutionAttempt,
    turn: &TurnRecord,
    record: &TaskResultSettlementRecord,
) -> Result<bool> {
    let ExecutionSourceIdentity::TriggeredWait {
        wait_id,
        trigger_message_id,
        ingress,
    } = &attempt.source.identity
    else {
        return Ok(false);
    };
    // Direct task-result wakes have no synthetic marker or recovery charge.
    // A synthetic wake must never fall through to this original-ingress path.
    let direct = ingress.is_none() && trigger_message_id == &record.message_id;
    if !direct && *ingress != Some(ExecutionWaitIngress::RuntimeOwnedInternalFollowup) {
        return Ok(false);
    }
    if !attempt.has_scheduler_attribution() {
        return Ok(false);
    }
    let owner = attempt.turn_owner();
    if attempt.state != ExecutionAttemptState::Settled
        || record.state != TaskResultSettlementState::CallerAdmitted
        || record.agent_id != attempt.agent_id
        || attempt.source_message_id.as_ref() != Some(trigger_message_id)
        || attempt.recovery_of_attempt_id.is_some()
        || attempt
            .turn_id
            .as_ref()
            .is_some_and(|id| id != &turn.turn_id)
        || turn.replay.is_some()
        || turn.idle_input_batch.is_some()
        || !turn.live_input_batches.is_empty()
        || turn.agent_id != attempt.agent_id
        || turn.effective_owner() != owner
        || turn.current_work_item_id.as_deref() != owner.work_item_id()
        || attempt
            .run_id
            .as_ref()
            .is_some_and(|run| turn.run_id.as_ref() != Some(run))
        || !is_local_dispatch_rejection(turn)
        || turn
            .trigger
            .as_ref()
            .and_then(|trigger| trigger.message_id.as_ref())
            != Some(trigger_message_id)
        || !turn.input_message_ids.contains(trigger_message_id)
    {
        return Ok(false);
    }
    if reply_admission_attempt_tx(tx, &attempt.agent_id, &attempt.attempt_id)?.as_ref()
        != Some(attempt)
        || latest_for_message_tx(tx, &record.message_id)?.as_ref() != Some(record)
        || !record_matches_durable_task_tx(tx, record)?
        || (!direct
            && !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM task_result_recovery_admissions
             WHERE result_identity = ?1 AND root_attempt_id = ?2 AND recovery_epoch <= ?3)",
                params![
                    record.result_identity,
                    attempt.attempt_id,
                    record.recovery_epoch
                ],
                |row| row.get::<_, bool>(0),
            )?)
    {
        return Ok(false);
    }
    let source: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM messages WHERE message_id = ?1",
            [trigger_message_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(source) = source else {
        return Ok(false);
    };
    let source: MessageEnvelope = serde_json::from_str(&source)?;
    if source.id != *trigger_message_id {
        return Ok(false);
    }
    let original: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM messages WHERE message_id = ?1",
            [&record.message_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(original) = original else {
        return Ok(false);
    };
    let original: MessageEnvelope = serde_json::from_str(&original)?;
    if original.id != record.message_id
        || original.agent_id != record.agent_id
        || original.work_item_id != record.work_item_id
        || original.task_id.as_deref() != Some(record.task_id.as_str())
        || original.kind != MessageKind::TaskResult
        || !matches!(&original.origin, MessageOrigin::Task { task_id } if task_id == &record.task_id)
        || original.authority_class != AuthorityClass::RuntimeInstruction
        || original.delivery_surface != Some(MessageDeliverySurface::TaskRejoin)
        || original.admission_context != Some(AdmissionContext::RuntimeOwned)
    {
        return Ok(false);
    }
    let queue: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM queue_entries WHERE message_id = ?1 AND agent_id = ?2",
            params![trigger_message_id, attempt.agent_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(queue) = queue else {
        return Ok(false);
    };
    let queue: QueueEntryRecord = serde_json::from_str(&queue)?;
    if queue.message_id != *trigger_message_id
        || queue.agent_id != attempt.agent_id
        || queue.status != QueueEntryStatus::Aborted
    {
        return Ok(false);
    }
    let payload: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM wait_conditions
             WHERE agent_id = ?1 AND wait_condition_id = ?2",
            params![attempt.agent_id, wait_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(false);
    };
    let wait: WaitConditionRecord = serde_json::from_str(&payload)?;
    let claims_result = if direct {
        exact_waiter::direct_wait_claims_result(&source, &wait, record)
    } else {
        exact_waiter::wait_claims_result_tx(tx, &wait, record)?
    };
    if wait.status != WaitConditionStatus::Resolved
        || wait.id != *wait_id
        || wait.work_item_id.as_deref() != owner.work_item_id()
        || wait.trigger_message_id() != Some(trigger_message_id.as_str())
        || !claims_result
    {
        return Ok(false);
    }
    Ok(batchless_root_turn_tx(tx, attempt)?.as_ref() == Some(turn))
}

fn batchless_root_turn_tx(
    tx: &Transaction<'_>,
    attempt: &ExecutionAttempt,
) -> Result<Option<TurnRecord>> {
    // Without an activation batch, never guess between multiple root Turns.
    let mut statement = tx.prepare(
        "SELECT turn_id, payload_json FROM turn_records
         WHERE agent_id = ?1 AND trigger_message_id = ?2 LIMIT 2",
    )?;
    let mut rows = statement.query(params![attempt.agent_id, attempt.source_message_id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let turn_id: String = row.get(0)?;
    let payload: String = row.get(1)?;
    let durable: TurnRecord = serde_json::from_str(&payload)?;
    Ok((durable.turn_id == turn_id && rows.next()?.is_none()).then_some(durable))
}

pub(super) fn source_was_locally_rejected_tx(
    tx: &Transaction<'_>,
    record: &TaskResultSettlementRecord,
) -> Result<bool> {
    if record.state != TaskResultSettlementState::CallerAdmitted {
        return Ok(false);
    }
    // Keep the canonical rejection witness after operator rearm clears the
    // pause and a successor inherits the grant. Interrupted cooling is not repair.
    let mut statement = tx.prepare(
        "SELECT payload_json FROM turn_records
         WHERE agent_id = ?1 AND trigger_message_id = ?2 AND terminal_kind = 'aborted'",
    )?;
    let turns = statement.query_map(params![record.agent_id, record.message_id], |row| {
        row.get::<_, String>(0)
    })?;
    for payload in turns {
        let turn: TurnRecord = serde_json::from_str(&payload?)?;
        if !is_local_dispatch_rejection(&turn) {
            continue;
        }
        let activations = turn
            .idle_input_batch
            .iter()
            .filter_map(|batch| batch.activation_id.as_deref())
            .chain(
                turn.live_input_batches
                    .iter()
                    .map(|batch| batch.activation_id.as_str()),
            );
        for activation_id in activations {
            let Some(attempt) = reply_admission_attempt_tx(tx, &record.agent_id, activation_id)?
            else {
                continue;
            };
            if attempt.state == ExecutionAttemptState::Settled
                && attempt.source_message_id.as_deref() == Some(record.message_id.as_str())
                && live_turn::attached_turn_for_activation_tx(tx, &attempt, true)?.as_ref()
                    == Some(&turn)
            {
                return Ok(true);
            }
        }
    }
    // Direct exact waits use the original ingress; synthetic waits require
    // this identity's charged root as well as their distinct queue message.
    let mut statement = tx.prepare(
        "SELECT DISTINCT attempts.payload_json FROM execution_protocol_attempts attempts
         LEFT JOIN task_result_recovery_admissions admissions
           ON admissions.root_attempt_id = attempts.attempt_id
         WHERE attempts.agent_id = ?1 AND attempts.lifecycle_state = 'settled'
           AND (json_extract(attempts.payload_json, '$.source_message_id') = ?4 OR
                (admissions.result_identity = ?2 AND admissions.recovery_epoch <= ?3))",
    )?;
    let attempts = statement.query_map(
        params![
            record.agent_id,
            record.result_identity,
            record.recovery_epoch,
            record.message_id
        ],
        |row| row.get::<_, String>(0),
    )?;
    for payload in attempts {
        let attempt: ExecutionAttempt = serde_json::from_str(&payload?)?;
        let Some(turn) = batchless_root_turn_tx(tx, &attempt)? else {
            continue;
        };
        if batchless_exact_root_matches_tx(tx, &attempt, &turn, record)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A `caller_admitted` row whose replay source was locally dispatch-rejected and
/// is still explicitly paused (no rearm, no live owner). Only this strictly
/// matched shape may be finalized during DeleteAgent cleanup or bounded repair;
/// the ordinary recovery loop and obligation classifier never settle it.
pub(crate) fn is_paused_provider_dispatch_rejected_tx(
    tx: &Transaction<'_>,
    record: &TaskResultSettlementRecord,
) -> Result<bool> {
    if record.state != TaskResultSettlementState::CallerAdmitted
        || record.recovery_paused_at.is_none()
        || record.deferred_reason.as_deref() != Some("provider_dispatch_rejected")
        || record.next_recheck_at.is_some()
    {
        return Ok(false);
    }
    Ok(source_was_locally_rejected_tx(tx, record)?)
}

pub(crate) fn is_paused_provider_dispatch_rejected_by_identity_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    result_identity: &str,
) -> Result<bool> {
    let Some(record) = super::recovery_budget::by_identity_tx(tx, result_identity)?
        .filter(|record| record.agent_id == agent_id)
    else {
        return Ok(false);
    };
    is_paused_provider_dispatch_rejected_tx(tx, &record)
}

fn strict_provider_dispatch_rejected_record_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    result_identity: &str,
) -> Result<Option<TaskResultSettlementRecord>> {
    let Some(record) = super::recovery_budget::by_identity_tx(tx, result_identity)?
        .filter(|record| record.agent_id == agent_id)
    else {
        return Ok(None);
    };
    if !is_paused_provider_dispatch_rejected_tx(tx, &record)?
        || !record_matches_durable_task_tx(tx, &record)?
        || latest_for_message_tx(tx, &record.message_id)?.as_ref() != Some(&record)
    {
        return Ok(None);
    }
    let Some(activation_id) = record.activation_id.as_deref() else {
        return Ok(None);
    };
    let Some(attempt) = reply_admission_attempt_tx(tx, &record.agent_id, activation_id)? else {
        return Ok(None);
    };
    if attempt.agent_id != record.agent_id
        || attempt.source_message_id.as_deref() != Some(record.message_id.as_str())
    {
        return Ok(None);
    }
    Ok(Some(record))
}

fn agent_incarnation_tx(tx: &Transaction<'_>, agent_id: &str) -> Result<Option<u64>> {
    let incarnation: Option<i64> = tx
        .query_row(
            "SELECT json_extract(payload_json, '$.incarnation')
             FROM agent_identities WHERE agent_id = ?1",
            [agent_id],
            |row| row.get(0),
        )
        .optional()?;
    incarnation
        .map(|value| {
            u64::try_from(value).context("agent identity incarnation must be non-negative")
        })
        .transpose()
}

/// Finalize one strictly matched, unrecoverable paused row in the caller's
/// transaction. The row is re-read and fenced by identity, state, pause marker
/// and the unchanged local-rejection witness before the single conditional
/// update, so repeats and concurrent cleanups are idempotent.

pub(crate) fn reconcile_provider_dispatch_rejected_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    result_identity: &str,
    reason: &str,
    now: DateTime<Utc>,
) -> Result<bool> {
    let Some(mut record) =
        strict_provider_dispatch_rejected_record_tx(tx, agent_id, result_identity)?
    else {
        return Ok(false);
    };
    let prior_state = record.state;
    let prior_disposition = record.disposition;
    record.state = TaskResultSettlementState::Settled;
    record.disposition = Some(TaskResultSettlementDisposition::InterruptedReplaySourceFinal);
    record.settled_at = Some(now);
    record.updated_at = now;
    record.next_recheck_at = None;
    let changed = tx.execute(
        "UPDATE task_result_settlements
         SET state = ?2, disposition = ?3, settled_at = ?4, updated_at = ?5,
             next_recheck_at = NULL, payload_json = ?6
         WHERE result_identity = ?1
           AND agent_id = ?7
           AND state = 'caller_admitted'
           AND recovery_paused_at IS NOT NULL
           AND deferred_reason = 'provider_dispatch_rejected'
           AND next_recheck_at IS NULL",
        params![
            record.result_identity,
            record.state.as_str(),
            record
                .disposition
                .map(TaskResultSettlementDisposition::as_str),
            timestamp(now),
            timestamp(now),
            serde_json::to_string(&record)?,
            agent_id,
        ],
    )?;
    if changed == 0 {
        return Ok(false);
    }
    let agent_incarnation = agent_incarnation_tx(tx, agent_id)?;
    let mut event = crate::types::AuditEvent::legacy(
        "task_result_provider_dispatch_recovery_reconciled",
        serde_json::json!({
            "agent_id": agent_id,
            "agent_incarnation": agent_incarnation,
            "reason": reason,
            "result_identity": record.result_identity,
            "task_id": record.task_id,
            "work_item_id": record.work_item_id,
            "message_id": record.message_id,
            "activation_id": record.activation_id,
            "recovery_epoch": record.recovery_epoch,
            "prior_state": prior_state.as_str(),
            "prior_disposition": prior_disposition.map(|d| d.as_str()),
            "new_state": record.state.as_str(),
            "new_disposition": record.disposition.map(|d| d.as_str()),
            "settled_at": timestamp(now),
        }),
    );
    event.created_at = now;
    crate::runtime_db::evidence::append_audit_event_tx(tx, Some(agent_id), &event)?;
    Ok(true)
}

/// Strict predicate for the final DeleteAgent cleanup gate: only paused
/// provider-dispatch-rejected rows settle; every other unsettled category
/// keeps blocking deletion.
pub(crate) fn final_cleanup_reconcilable_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    result_identity: &str,
) -> Result<bool> {
    Ok(strict_provider_dispatch_rejected_record_tx(tx, agent_id, result_identity)?.is_some())
}

/// Idempotent re-check of one row right before deletion commits.
pub(crate) fn final_cleanup_reconcile_row_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    result_identity: &str,
    now: DateTime<Utc>,
) -> Result<bool> {
    if !final_cleanup_reconcilable_tx(tx, agent_id, result_identity)? {
        return Ok(false);
    }
    reconcile_provider_dispatch_rejected_tx(
        tx,
        agent_id,
        result_identity,
        "delete_agent_cleanup",
        now,
    )
}

/// Bounded, idempotent repair of legacy paused rows for one target agent.
/// Never touches active/recoverable rows; returns settled identities and
/// blockers retained because they do not satisfy the strict predicate.
pub(crate) struct ProviderDispatchRepairReport {
    pub settled: Vec<String>,
    pub retained: Vec<String>,
}

pub(crate) fn repair_provider_dispatch_rejected_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    limit: usize,
    now: DateTime<Utc>,
) -> Result<ProviderDispatchRepairReport> {
    let mut statement = tx.prepare(
        "SELECT result_identity FROM task_result_settlements
         WHERE agent_id = ?1 AND state = 'caller_admitted'
           AND recovery_paused_at IS NOT NULL
           AND deferred_reason = 'provider_dispatch_rejected'
           AND next_recheck_at IS NULL
         ORDER BY created_at ASC, result_identity ASC LIMIT ?2",
    )?;
    let rows: Vec<String> = statement
        .query_map(params![agent_id, limit as i64], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    drop(statement);
    let mut report = ProviderDispatchRepairReport {
        settled: Vec::new(),
        retained: Vec::new(),
    };
    for identity in rows {
        if reconcile_provider_dispatch_rejected_tx(tx, agent_id, &identity, "bounded_repair", now)?
        {
            report.settled.push(identity);
        } else {
            report.retained.push(identity);
        }
    }
    Ok(report)
}
