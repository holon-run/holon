//! Same-transaction recovery predicates for a finite Task capture.
use super::*;
use crate::runtime::task_reads::{
    durable_recovery_source_digest, exact_recovery_source_digest, TaskRecoveryCandidate,
    TaskRecoveryReplayObservation, TaskRecoverySourceObservation,
};

pub(in crate::runtime_db) fn paused_replay_root_is_charged_tx(
    tx: &Transaction<'_>,
    source: &MessageEnvelope,
    record: &TaskResultSettlementRecord,
) -> Result<bool> {
    let root = format!("activation:message:{}", source.id);
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_result_recovery_admissions
         WHERE result_identity=?1 AND recovery_epoch=?2 AND root_attempt_id=?3)",
        params![record.result_identity, record.recovery_epoch, root],
        |row| row.get(0),
    )?)
}

pub(in crate::runtime_db) fn observe_recovery_source_tx(
    tx: &Transaction<'_>,
    source: &MessageEnvelope,
    paused: &[&TaskResultSettlementRecord],
    _now: DateTime<Utc>,
) -> Result<TaskRecoverySourceObservation> {
    let candidate = obligation::exact_waiter_recovery_source_tx(tx, source, None)?;
    let wait = if candidate.is_some() {
        exact_waiter::exact_wait_for_source_tx(tx, source, None)?
    } else {
        None
    };
    let wait_has_successor = match &wait {
        Some(wait) => tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM wait_conditions newer
             WHERE newer.agent_id=?1 AND newer.work_item_id IS ?2
               AND newer.rowid>(SELECT rowid FROM wait_conditions WHERE wait_condition_id=?3))",
            params![source.agent_id, source.work_item_id, wait.id],
            |row| row.get(0),
        )?,
        None => false,
    };
    let queue_interrupted = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM queue_entries
         WHERE agent_id=?1 AND message_id=?2 AND status='interrupted')",
        params![source.agent_id, source.id],
        |row| row.get(0),
    )?;
    let agent_not_stopped = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM agent_states WHERE agent_id=?1 AND status!='stopped')",
        [&source.agent_id],
        |row| row.get(0),
    )?;
    let mut paused_replays = BTreeMap::new();
    for record in paused {
        anyhow::ensure!(
            record.agent_id == source.agent_id,
            "recovery observation crosses Task owner"
        );
        let root_is_charged = paused_replay_root_is_charged_tx(tx, source, record)?;
        let anchor = if root_is_charged {
            live_turn::observe_interrupted_result_anchor_tx(
                tx,
                &source.agent_id,
                &record.message_id,
            )?
        } else {
            None
        };
        paused_replays.insert(
            record.result_identity.clone(),
            TaskRecoveryReplayObservation {
                recovery_epoch: record.recovery_epoch,
                root_is_charged,
                interrupted_anchor: anchor.as_ref().map(|(id, _)| id.clone()),
                interrupted_anchor_not_before: anchor.map(|(_, not_before)| not_before),
            },
        );
    }
    let settled = obligation::settled_recovery_source_tx(tx, source)?;
    // #4707: canonical tables still serve reads, but a settled recovery
    // source whose Task body drifted away from what the settlement record
    // acknowledged (owner, work, terminal status, or rejoin fence) is drift,
    // not acknowledged progress. A missing Task row is normal cleanup, not
    // drift. The judgment is independent of the settled gate above: a
    // corrupted Task body breaks that gate itself, so the drift flag reads
    // the settlement record and the canonical body directly.
    let task_body_drift = settled_task_body_drift_tx(tx, source)?;
    Ok(TaskRecoverySourceObservation {
        time_independent: true,
        exact_source_digest: Some(exact_recovery_source_digest(source)?),
        durable_source_digest: Some(durable_recovery_source_digest(source)?),
        candidate: candidate.map(|record| TaskRecoveryCandidate {
            result_identity: record.result_identity,
            task_id: record.task_id,
        }),
        exact_wait_id: wait.map(|wait| wait.id),
        wait_has_successor,
        queue_interrupted,
        agent_not_stopped,
        settled,
        task_body_drift,
        paused_replays,
    })
}

fn settled_task_body_drift_tx(tx: &Transaction<'_>, source: &MessageEnvelope) -> Result<bool> {
    let Some(result_id) = source.source_refs.get("task_result_message_id") else {
        return Ok(false);
    };
    let Some(record) = super::latest_for_message_tx(tx, result_id)? else {
        return Ok(false);
    };
    if record.agent_id != source.agent_id
        || record.state != TaskResultSettlementState::Settled
        || source.source_refs.get("task_result_identity") != Some(&record.result_identity)
    {
        return Ok(false);
    }
    let payload: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM tasks WHERE task_id=?1",
            [&record.task_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(false);
    };
    let task = crate::runtime_db::repositories::decode_task_payload(&payload)?;
    let semantic_match = task.agent_id == record.agent_id
        && task.effective_work_item_id() == record.work_item_id.as_deref()
        && crate::runtime_db::repositories::is_terminal_task_status(&task.status)
        && task.rejoin_fence().is_ok_and(|fence| {
            fence.generation == record.rejoin_generation && fence.source == record.source
        });
    if semantic_match {
        return Ok(false);
    }
    // The settlement record and the canonical body disagree. Distinguish a
    // qualified replacement (the shadow alias was rewritten in the same
    // writer transaction; the rejoin fence then refuses the stale source as
    // reducer-only) from raw corruption (the alias still carries the
    // pre-drift digest, so the source is not acknowledged progress).
    let canonical_digest = format!("{:x}", Sha256::digest(payload.as_bytes()));
    let alias_agrees: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM task_domain_records
          WHERE agent_id=?1 AND family='task' AND record_id=?2
            AND availability='present' AND content_digest=?3)",
        params![record.agent_id, record.task_id, canonical_digest],
        |row| row.get(0),
    )?;
    Ok(!alias_agrees)
}
