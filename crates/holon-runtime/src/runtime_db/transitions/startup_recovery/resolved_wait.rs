//! Exclusive startup only. The queue is terminal; never put the original input
//! back on it. Retire only the exact residual scheduling edge.
use super::*;
use crate::domain::execution_protocol as ep;
use crate::runtime::resident_input_evidence::{
    InputEvidenceFamily as Family, InputEvidenceKey as Key,
};
use crate::types::{WaitConditionKind, WorkItemState};

pub(super) fn is_external_owner_tx(
    tx: &Transaction<'_>,
    attempt: &ep::ExecutionAttempt,
) -> Result<bool> {
    let ep::ExecutionSourceIdentity::TriggeredWait { wait_id, .. } = &attempt.source.identity
    else {
        return Ok(false);
    };
    Ok(attempt.binding.work_item_id().is_some()
        && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM wait_conditions WHERE agent_id=?1 AND wait_condition_id=?2
         AND json_extract(payload_json,'$.kind')='external')",
            [&attempt.agent_id, wait_id],
            |row| row.get(0),
        )?)
}

fn next_batch_tx(
    tx: &Transaction<'_>,
    recovery_agent_ids_json: Option<&str>,
    now: chrono::DateTime<Utc>,
) -> Result<Vec<(String, String, String)>> {
    // Advance past skipped rows too. The cursor is only a scan hint; every
    // candidate still has to pass the same incarnation and identity fences.
    const CURSOR: &str = "startup.resolved_wait.scan_after";
    const LIMIT: usize = 128;
    let after: Option<(String, String)> = tx
        .query_row(
            "SELECT value FROM runtime_metadata WHERE key=?1",
            [CURSOR],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .and_then(|raw| serde_json::from_str(&raw).ok());
    let (agent, owner) = after.clone().unwrap_or_default();
    let mut statement = tx.prepare(
        "SELECT w.agent_id,w.work_item_id,c.payload_json
         FROM execution_protocol_work_items w JOIN wait_conditions c
           ON c.agent_id=w.agent_id AND c.wait_condition_id=json_extract(w.payload_json,'$.state.wait.wait_id')
         WHERE w.lifecycle_state='waiting' AND c.status='resolved'
           AND json_extract(c.payload_json,'$.kind')='external'
           AND (?1 IS NULL OR w.agent_id IN (SELECT value FROM json_each(?1)))
           AND (w.agent_id,w.work_item_id) > (?2,?3)
         ORDER BY w.agent_id,w.work_item_id LIMIT ?4",
    )?;
    let candidates = statement
        .query_map(
            params![recovery_agent_ids_json, agent, owner, LIMIT],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if candidates.len() == LIMIT {
        let (agent, owner, _) = &candidates[LIMIT - 1];
        tx.execute(
            "INSERT INTO runtime_metadata (key,value,created_at,updated_at) VALUES (?1,?2,?3,?3)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value,updated_at=excluded.updated_at",
            params![
                CURSOR,
                serde_json::to_string(&(agent, owner))?,
                now.to_rfc3339()
            ],
        )?;
    } else if after.is_some() {
        tx.execute("DELETE FROM runtime_metadata WHERE key=?1", [CURSOR])?;
    }
    Ok(candidates)
}

#[cfg(all(test, holon_lib_test_shard = "e"))]
#[test]
fn resolved_wait_scan_rotates_past_unchanged_prefix() -> Result<()> {
    let mut db = rusqlite::Connection::open_in_memory()?;
    db.execute_batch(
        "CREATE TABLE runtime_metadata(key TEXT PRIMARY KEY,value,created_at,updated_at);
         CREATE TABLE execution_protocol_work_items(agent_id,work_item_id,lifecycle_state,payload_json);
         CREATE TABLE wait_conditions(agent_id,wait_condition_id,status,payload_json);
         WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<129)
         INSERT INTO execution_protocol_work_items
           SELECT 'a',printf('w%03d',i),'waiting',json_object('state',
             json_object('wait',json_object('wait_id',printf('w%03d',i)))) FROM n;
         INSERT INTO wait_conditions
           SELECT agent_id,work_item_id,'resolved',json_object('kind','external')
           FROM execution_protocol_work_items;",
    )?;
    let tx = db.transaction()?;
    assert_eq!(next_batch_tx(&tx, None, Utc::now())?.len(), 128);
    tx.commit()?;
    let tx = db.transaction()?;
    let tail = next_batch_tx(&tx, None, Utc::now())?;
    assert_eq!(tail.len(), 1);
    assert_eq!(tail[0].1, "w129");
    tx.commit()?;
    assert_eq!(
        next_batch_tx(&db.transaction()?, None, Utc::now())?[0].1,
        "w001"
    );
    Ok(())
}

pub(super) fn reconcile_tx(
    tx: &Transaction<'_>,
    scopes: Option<&[StartupInputRecoveryScope]>,
    recovery_agent_ids_json: Option<&str>,
    now: chrono::DateTime<Utc>,
    writes: &mut FinalizedInterruptedWrites,
    report: &mut StartupRuntimeRecoveryReport,
    members: &mut BTreeMap<String, BTreeSet<Key>>,
) -> Result<()> {
    // The scan cursor, generation CAS, receipt and audit commit together.
    let candidates = next_batch_tx(tx, recovery_agent_ids_json, now)?;
    'scan: for (agent, owner, payload) in candidates {
        let wait: WaitConditionRecord = serde_json::from_str(&payload)?;
        let message = wait.trigger_message_id().unwrap_or_default();
        let scope = startup_current_recovery_scope(scopes, &agent);
        let mut detail = serde_json::json!({
            "agent_id":agent,"incarnation":scope.map(|s|s.identity_incarnation),
            "work_item_id":owner,"wait_id":wait.id,"message_id":message,
        });
        let reason = 'candidate: {
            if scopes.is_some() && scope.is_none() {
                break 'candidate "inactive_incarnation";
            }
            if wait.agent_id != agent
                || wait.work_item_id.as_deref() != Some(&owner)
                || wait.kind != WaitConditionKind::External
                || wait.source.as_deref() != Some("WaitFor")
                || wait.status != WaitConditionStatus::Resolved
                || wait.cancelled_at.is_some()
                || wait.resolved_at.is_none()
                || message.is_empty()
            {
                break 'candidate "wait_mismatch";
            }
            let Some((raw_input, raw_queue, raw_work, status)) = tx
                .query_row(
                    "SELECT m.payload_json,q.payload_json,w.payload_json,q.status FROM messages m
                 JOIN queue_entries q ON q.agent_id=m.agent_id AND q.message_id=m.message_id
                 JOIN work_items w ON w.agent_id=m.agent_id AND w.work_item_id=?3
                 WHERE m.agent_id=?1 AND m.message_id=?2",
                    [&agent, message, &owner],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                        ))
                    },
                )
                .optional()?
            else {
                break 'candidate "missing_or_nonterminal_input";
            };
            let input: MessageEnvelope = serde_json::from_str(&raw_input)?;
            let queue: QueueEntryRecord = serde_json::from_str(&raw_queue)?;
            // An interrupted wake is retained for exact replay, not a failed
            // settlement. Repeated startup must leave that path a no-op.
            if status == "interrupted" && queue.status == QueueEntryStatus::Interrupted {
                continue 'scan;
            }
            if status != "aborted" {
                break 'candidate "missing_or_nonterminal_input";
            }
            let work: WorkItemRecord = serde_json::from_str(&raw_work)?;
            if work.id != owner || work.agent_id != agent || work.state != WorkItemState::Open {
                break 'candidate "owner_not_open";
            }
            if input.id != message
                || input.agent_id != agent
                || input.source_refs.get("wait_id") != Some(&wait.id)
                || queue.status != QueueEntryStatus::Aborted
                || queue.message_id != message
                || queue.agent_id != agent
            {
                break 'candidate "source_mismatch";
            }
            if db::current_run_abort::input_aborted_tx(tx, &agent, message)? {
                break 'candidate "operator_aborted";
            }
            let state = execution_protocol_repository::load_state_tx(tx, &agent)?;
            let Some(record) = state.work_items.get(&owner) else {
                break 'candidate "owner_missing";
            };
            if record.source_revision != work.revision || state.open_attempt().is_some() {
                break 'candidate "owner_changed_or_in_flight";
            }
            let mut matching = state.attempts.values().filter(|a| {
                a.source_message_id.as_deref() == Some(message)
                    && a.binding.work_item_id() == Some(owner.as_str())
                    && a.admitted_fences.work_item_generation.and_then(|n| n.checked_add(1))
                        == Some(record.generation())
                    && matches!(&a.source.identity,
                        ep::ExecutionSourceIdentity::TriggeredWait { wait_id, trigger_message_id, .. }
                            if wait_id == &wait.id && trigger_message_id == message)
            });
            let Some(attempt) = matching.next() else {
                break 'candidate "no_matching_attempt";
            };
            detail["attempt_id"] = attempt.attempt_id.clone().into();
            if matching.next().is_some()
                || input.message_seq != Some(attempt.source.generation)
                || attempt.admitted_fences.source_revision != attempt.source.generation
                || state
                    .attempts
                    .values()
                    .any(|a| a.recovery_of_attempt_id.as_ref() == Some(&attempt.attempt_id))
            {
                break 'candidate "ambiguous_or_superseded";
            }
            let Some(outcome) = attempt
                .terminal_outcome_id
                .as_ref()
                .and_then(|id| state.outcomes.get(id))
            else {
                break 'candidate "missing_outcome";
            };
            if !matches!(&outcome.outcome,ep::ExecutionOutcome::Turn(ep::TurnSettlement{
                outcome:ep::TurnOutcome::Interrupted{interruption:ep::TurnInterruption::Interrupted{reason}},
                work_item_effect:Some(ep::TurnWorkItemEffect::ResumeInterrupted)
            }) if reason=="runtime_interrupted")
            {
                break 'candidate "outcome_mismatch";
            }
            // A single system wake need not have an idle/live input batch.
            // Require a unique trigger Turn and its canonical input assignment.
            let mut turns = tx.prepare_cached(
                "SELECT turn_id FROM turn_records WHERE agent_id=?1 AND trigger_message_id=?2 LIMIT 2",
            )?;
            let ids = turns
                .query_map([agent.as_str(), message], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let [turn_id] = ids.as_slice() else {
                break 'candidate "ambiguous_or_missing_turn";
            };
            let turn = db::repositories::committed_turn_record_tx(tx, &agent, turn_id)?.record;
            detail["turn_id"] = turn.turn_id.clone().into();
            if !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM conversation_input_assignments
                    WHERE agent_id=?1 AND message_id=?2 AND turn_id=?3)
                 AND NOT EXISTS(SELECT 1 FROM turn_activation_attachments
                    WHERE agent_id=?1 AND activation_id=?4 AND turn_id<>?3)",
                params![agent, message, turn_id, attempt.attempt_id],
                |row| row.get::<_, bool>(0),
            )? {
                break 'candidate "assignment_mismatch";
            }
            if turn.agent_id != agent
                || turn.turn_id != *turn_id
                || turn.trigger.as_ref().and_then(|t| t.message_id.as_deref()) != Some(message)
            {
                break 'candidate "turn_source_mismatch";
            }
            if !turn.input_message_ids.iter().any(|id| id == message) {
                break 'candidate "turn_input_mismatch";
            }
            // Plain queue admissions can predate Run allocation. A recorded
            // Run, when present, must still agree with the canonical Turn.
            if attempt
                .run_id
                .as_ref()
                .is_some_and(|run| turn.run_id.as_ref() != Some(run))
            {
                break 'candidate "turn_run_mismatch";
            }
            if turn.effective_owner() != attempt.turn_owner() {
                break 'candidate "turn_owner_mismatch";
            }
            if !turn.terminal.is_some_and(|t| {
                t.kind == TurnTerminalKind::Aborted && t.reason.as_deref() == Some("runtime_error")
            }) {
                break 'candidate "terminal_mismatch";
            }
            if let Some(scope) = scope {
                let keys = [
                    Key::new(Family::Attempt, &attempt.attempt_id),
                    Key::new(Family::WorkExecution, &owner),
                    Key::new(Family::Turn, &turn.turn_id),
                    Key::new(Family::Message, message),
                ];
                for key in &keys {
                    if !db::input_evidence_snapshot::existing_input_evidence_member_tx(
                        tx, scope, key,
                    )? {
                        break 'candidate "incarnation_mismatch";
                    }
                }
                members.entry(agent.clone()).or_default().extend(keys);
            }
            let command = ep::ExecutionProtocolCommand::FinalizeInterrupted(
                ep::FinalizeInterruptedExecution {
                    command_id: format!("startup_retire_wait:{}", attempt.attempt_id),
                    attempt_id: attempt.attempt_id.clone(),
                    reason: "runtime_error".into(),
                    finalized_at: now.to_rfc3339(),
                    consumed_wait: Some(ep::WaitReference {
                        wait_id: wait.id.clone(),
                    }),
                },
            );
            match apply_startup_execution_command_tx(tx, &agent, &command, true, None)? {
                StartupExecutionCommandOutcome::Applied(facts) => {
                    writes
                        .input_facts
                        .entry(agent.clone())
                        .or_default()
                        .extend(facts);
                    writes
                        .input_commands
                        .entry(agent.clone())
                        .or_default()
                        .push(command);
                    if !report.recovered_execution_agent_ids.contains(&agent) {
                        report.recovered_execution_agent_ids.push(agent.clone());
                    }
                    "retired"
                }
                StartupExecutionCommandOutcome::NoWrites => "already_applied",
                StartupExecutionCommandOutcome::ValidationRejected(_) => "command_rejected",
            }
        };
        detail["reason"] = reason.into();
        report.resolved_wait_recovery.push(detail.clone());
        if reason == "retired" {
            append_audit_event_tx(
                tx,
                Some(&agent),
                &AuditEvent::legacy("resolved_wait_recovery", detail),
            )?;
        }
    }
    Ok(())
}
