use super::queue::validate_queue_mutation_tx;
use super::*;
use crate::runtime_db as db;

pub(super) fn admit_wait_task_result_tx(
    tx: &Transaction<'_>,
    writer: &mut db::scoped_input_writes::ScopedInputWriter<'_>,
    admission: Option<&WaitTaskResultAdmission>,
) -> Result<bool> {
    let Some(admission) = admission else {
        return Ok(false);
    };
    wait_task_result::validate_obligation_tx(tx, admission)?;
    let existing = tx
        .query_row(
            "SELECT payload_json FROM queue_entries WHERE message_id = ?1",
            [&admission.record.message_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<QueueEntryRecord>(&payload))
        .transpose()?;
    if existing != admission.expected {
        return Err(RuntimeStateTransitionConflict::concurrent_mutation(
            "task_result_admission",
            &admission.record.message_id,
        )
        .into());
    }
    validate_queue_mutation_tx(tx, &QueueMutation::Upsert(admission.record.clone()))?;
    if admission.obligation.canonical_recovery {
        writer.append_message(tx, &admission.message)?;
    }
    upsert_queue_entry_tx(tx, &admission.record)
}

impl RuntimeTransitionRepository<'_> {
    #[cfg(test)]
    pub fn commit_wait(&self, command: &WaitTransitionCommand) -> Result<TransitionCommit> {
        self.commit_wait_with_execution_protocol(command, &ExecutionProtocolTransition::default())
    }

    #[cfg(test)]
    pub fn commit_wait_with_execution_protocol(
        &self,
        command: &WaitTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
    ) -> Result<TransitionCommit> {
        self.commit_wait_with_execution_protocol_and_task_expectation(
            command,
            execution_protocol,
            None,
        )
    }

    #[cfg(test)]
    pub fn commit_wait_with_execution_protocol_and_task_expectation(
        &self,
        command: &WaitTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        task_expectation: Option<&TaskExpectation>,
    ) -> Result<TransitionCommit> {
        self.db.transaction(|tx| {
            self.commit_wait_tx(tx, command, execution_protocol, task_expectation)
        })
    }

    pub(in crate::runtime_db) fn commit_wait_tx(
        &self,
        tx: &Transaction<'_>,
        command: &WaitTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        task_expectation: Option<&TaskExpectation>,
    ) -> Result<TransitionCommit> {
        self.validate_input_scope_tx(tx, &command.agent_id)?;
        if let Some(admission) = command
            .task_result_admission
            .as_ref()
            .filter(|admission| admission.obligation.canonical_recovery)
        {
            self.validate_cleanup_input_key_tx(
                tx,
                crate::runtime::resident_input_evidence::InputEvidenceFamily::Message,
                &admission.message.id,
            )?;
        }
        for work_item in &command.work_items {
            validate_work_item_mutation_tx(tx, work_item)?;
        }
        for condition in &command.wait_conditions {
            validate_wait_condition_tx(tx, condition)?;
        }
        for expected in &command.expected_wait_conditions {
            validate_wait_condition_expectation_tx(tx, expected)?;
        }
        if let Some(task_expectation) = task_expectation {
            validate_task_expectation_tx(tx, task_expectation)?;
        }
        if let Some(timer_wake) = command.timer_wake.as_ref() {
            let valid = tx.query_row(
                "SELECT EXISTS(
                       SELECT 1 FROM timer_wakes w JOIN timers t ON t.timer_id = w.timer_id
                       WHERE w.timer_id = ?1 AND w.message_id = ?2 AND w.fire_count = ?3
                         AND w.status = 'pending' AND t.status IN ('active', 'paused', 'completed'))",
                params![
                    timer_wake.timer_id,
                    timer_wake.message_id,
                    timer_wake.fire_count as i64
                ],
                |row| row.get::<_, bool>(0),
            )?;
            if !valid {
                return Err(RuntimeStateTransitionConflict::concurrent_mutation(
                    "timer_wait",
                    &timer_wake.timer_id,
                )
                .into());
            }
        }
        validate_agent_state_mutation_tx(tx, command.agent_state.as_ref())?;
        let execution_protocol = execution_protocol_repository::synchronize_work_item_revisions_tx(
            tx,
            &command.agent_id,
            execution_protocol,
            &command.work_items,
        )?;
        let execution_protocol = execution_protocol_repository::validate_execution_commands_tx(
            tx,
            &command.agent_id,
            execution_protocol.bootstrap.as_ref(),
            &execution_protocol.commands,
            &command.work_items,
            &command.wait_conditions,
            &[],
        )?;
        inject_fault(command.fault, TransitionFaultPoint::AfterValidation)?;

        let mut writer = self.scoped_input_writer(tx);
        let mut applied =
            admit_wait_task_result_tx(tx, &mut writer, command.task_result_admission.as_ref())?;
        let mut work_items = Vec::new();
        for work_item in &command.work_items {
            let work_item_applied = apply_work_item_mutation_tx(tx, work_item)?;
            applied |= work_item_applied;
            if work_item_applied {
                work_items.push(work_item.record().clone());
            }
        }
        let mut wait_condition_writes = WaitConditionWrites::default();
        for condition in &command.wait_conditions {
            let writes = upsert_wait_condition_with_writes_tx(tx, condition)?;
            applied |= !writes.wait_ids.is_empty();
            wait_condition_writes.extend(writes)?;
        }
        let agent_state_applied = apply_agent_state_mutation_tx(tx, command.agent_state.as_ref())?;
        applied |= agent_state_applied;
        applied |= execution_protocol
            .as_ref()
            .is_some_and(|prepared| prepared.has_writes());
        if !applied {
            return Ok(TransitionCommit::default());
        }
        let (execution_protocol, input_evidence_delta) =
            execution_protocol_repository::persist_execution_commands_with_cleanup_input_facts_tx(
                tx,
                execution_protocol,
                self.input_scope.as_ref(),
                self.cleanup_input,
            )?;
        inject_fault(command.fault, TransitionFaultPoint::AfterCanonicalWrites)?;

        finish_transition_with_writer_tx(
            tx,
            &mut writer,
            applied,
            &command.agent_id,
            &command.audit_events,
            &command.index_changes,
            command.fault,
            PostCommitEffects {
                agent_state: command.agent_state.clone(),
                work_items,
                wait_condition_writes,
                execution_protocol,
                input_evidence_delta,
                queued_messages: command
                    .task_result_admission
                    .iter()
                    .map(|admission| admission.message.clone())
                    .collect(),
                notify_scheduler: command.notify_scheduler,
                ..PostCommitEffects::default()
            },
        )
    }
}

pub(in crate::runtime_db) const WAIT_TRIGGERED_AUDIT_PREFIX: &str = "audit:wait-triggered:";
pub(in crate::runtime_db) const WAIT_STALE_AUDIT_PREFIX: &str = "audit:wait-trigger-stale:";

pub(in crate::runtime_db) fn wait_trigger_audit_id(
    message_id: &str,
    wait_id: Option<&str>,
    stale: bool,
) -> String {
    if stale {
        format!("{WAIT_STALE_AUDIT_PREFIX}{message_id}")
    } else if let Some(wait_id) = wait_id {
        format!("{WAIT_TRIGGERED_AUDIT_PREFIX}{message_id}:{wait_id}")
    } else {
        format!("{WAIT_TRIGGERED_AUDIT_PREFIX}{message_id}")
    }
}

pub(in crate::runtime_db) fn trigger_wait_and_enqueue_tx(
    tx: &Transaction<'_>,
    message: &MessageEnvelope,
    queue_entry: &QueueEntryRecord,
) -> Result<TriggerWaitAndEnqueueResult> {
    let mut writer = db::scoped_input_writes::ScopedInputWriter::new(tx, None, None);
    trigger_wait_and_enqueue_with_audit_time_tx(tx, &mut writer, message, queue_entry, None)
}

pub(in crate::runtime_db) fn trigger_wait_and_enqueue_at_tx(
    tx: &Transaction<'_>,
    message: &MessageEnvelope,
    queue_entry: &QueueEntryRecord,
    audit_created_at: chrono::DateTime<Utc>,
) -> Result<TriggerWaitAndEnqueueResult> {
    let mut writer = db::scoped_input_writes::ScopedInputWriter::new(tx, None, None);
    trigger_wait_and_enqueue_with_audit_time_tx(
        tx,
        &mut writer,
        message,
        queue_entry,
        Some(audit_created_at),
    )
}

pub(in crate::runtime_db) fn trigger_wait_and_enqueue_scoped_tx(
    tx: &Transaction<'_>,
    writer: &mut db::scoped_input_writes::ScopedInputWriter<'_>,
    message: &MessageEnvelope,
    queue_entry: &QueueEntryRecord,
) -> Result<TriggerWaitAndEnqueueResult> {
    trigger_wait_and_enqueue_with_audit_time_tx(tx, writer, message, queue_entry, None)
}

pub(in crate::runtime_db) fn trigger_wait_and_enqueue_scoped_at_tx(
    tx: &Transaction<'_>,
    writer: &mut db::scoped_input_writes::ScopedInputWriter<'_>,
    message: &MessageEnvelope,
    queue_entry: &QueueEntryRecord,
    audit_created_at: chrono::DateTime<Utc>,
) -> Result<TriggerWaitAndEnqueueResult> {
    trigger_wait_and_enqueue_with_audit_time_tx(
        tx,
        writer,
        message,
        queue_entry,
        Some(audit_created_at),
    )
}

pub(super) fn trigger_wait_conditions_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    limit: Option<usize>,
) -> Result<Vec<WaitConditionRecord>> {
    let mut statement = tx.prepare(
        "SELECT payload_json FROM wait_conditions
         WHERE agent_id = ?1 AND status IN ('active', 'triggered')
         ORDER BY updated_at DESC, created_at DESC, wait_condition_id DESC LIMIT ?2",
    )?;
    let limit = limit.map(i64::try_from).transpose()?.unwrap_or(-1);
    let mut rows = statement.query(params![agent_id, limit])?;
    let mut conditions = Vec::new();
    while let Some(row) = rows.next()? {
        let payload = row.get_ref(0)?.as_str()?;
        conditions.push(
            serde_json::from_str(payload)
                .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?,
        );
    }
    Ok(conditions)
}

fn trigger_wait_and_enqueue_with_audit_time_tx(
    tx: &Transaction<'_>,
    writer: &mut db::scoped_input_writes::ScopedInputWriter<'_>,
    message: &MessageEnvelope,
    queue_entry: &QueueEntryRecord,
    audit_created_at: Option<chrono::DateTime<Utc>>,
) -> Result<TriggerWaitAndEnqueueResult> {
    if message.id != queue_entry.message_id
        || message.agent_id != queue_entry.agent_id
        || queue_entry.status != QueueEntryStatus::Queued
    {
        bail!("TriggerWaitAndEnqueue message and queue entry do not share one admission identity");
    }
    writer.validate_candidate_before_use(
        tx,
        crate::runtime::resident_input_evidence::InputEvidenceFamily::Message,
        &message.id,
    )?;
    validate_queue_mutation_tx(tx, &QueueMutation::Upsert(queue_entry.clone()))?;
    let existing_admission = tx.query_row(
        "SELECT
            EXISTS(SELECT 1 FROM messages WHERE message_id = ?1)
            OR EXISTS(SELECT 1 FROM queue_entries WHERE message_id = ?1)",
        [&message.id],
        |row| row.get::<_, bool>(0),
    )?;

    let conditions = trigger_wait_conditions_tx(tx, &message.agent_id, None)?;

    let selection = crate::wake_contract::select_wait_to_trigger(message, &conditions)?;
    let mut triggered_waits: Vec<(WaitConditionRecord, crate::wake_contract::WakeMatch<'_>)> =
        Vec::new();
    let outcome = match selection {
        crate::wake_contract::WaitTriggerSelection::Match { condition, wake } => {
            if !wait_generation_matches_tx(tx, message, condition)? {
                TriggerWaitAndEnqueueOutcome::Stale {
                    wait_id: condition.id.clone(),
                }
            } else if condition.status == WaitConditionStatus::Triggered {
                TriggerWaitAndEnqueueOutcome::Duplicate {
                    wait_id: condition.id.clone(),
                }
            } else if existing_admission {
                TriggerWaitAndEnqueueOutcome::DuplicateMessage
            } else {
                let trigger_id =
                    agent_message_reply_trigger_tx(tx, message)?.unwrap_or(&message.id);
                let already_claimed = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM wait_conditions WHERE agent_id = ?1 AND trigger_message_id = ?2 AND wait_condition_id != ?3)",
                    params![message.agent_id, trigger_id, condition.id], |row| row.get::<_, bool>(0))?;
                if already_claimed {
                    let (message, message_inserted) = writer.append_message(tx, message)?;
                    let queue_applied = upsert_queue_entry_tx(tx, queue_entry)?;
                    return Ok(TriggerWaitAndEnqueueResult {
                        message,
                        message_inserted,
                        queue_applied,
                        wait_applied: false,
                        wait_writes: WaitConditionWrites::default(),
                        audit_events: Vec::new(),
                        existing_audit_events: Vec::new(),
                        outcome: TriggerWaitAndEnqueueOutcome::DuplicateMessage,
                    });
                }
                let wait_id = stage_triggered_wait(
                    &mut triggered_waits,
                    condition,
                    wake,
                    trigger_id,
                    queue_entry.updated_at,
                )?;
                TriggerWaitAndEnqueueOutcome::Triggered { wait_id }
            }
        }
        crate::wake_contract::WaitTriggerSelection::StaleExact { wait_id } => {
            TriggerWaitAndEnqueueOutcome::Stale { wait_id }
        }
        crate::wake_contract::WaitTriggerSelection::NoMatch => {
            TriggerWaitAndEnqueueOutcome::NoMatch
        }
    };

    let (message, message_inserted) = writer.append_message(tx, message)?;
    let queue_applied = upsert_queue_entry_tx(tx, queue_entry)?;
    let mut wait_writes = WaitConditionWrites::default();
    let mut audit_events = Vec::new();
    let mut existing_audit_events = Vec::new();
    for (index, (triggered, wake)) in triggered_waits.iter().enumerate() {
        let writes = upsert_wait_condition_with_writes_tx(tx, triggered)?;
        let mut event = AuditEvent::legacy(
            "wait_condition_triggered",
            serde_json::json!({
                "agent_id": message.agent_id,
                "wait_condition_id": triggered.id,
                "trigger_message_id": triggered.trigger_message_id(),
                "work_item_id": triggered.work_item_id,
                "wake_source": wake.source,
                "subject_ref": wake.subject_ref,
            }),
        );
        // Keep the single-wait audit identity stable; extra task waiters
        // triggered by the same result get a per-wait suffix (#3124).
        event.id = wait_trigger_audit_id(
            &message.id,
            (index != 0).then_some(triggered.id.as_str()),
            false,
        );
        if let Some(created_at) = audit_created_at {
            event.created_at = created_at;
        }
        let (event, inserted) = append_audit_event_tx(tx, Some(&message.agent_id), &event)?;
        if inserted {
            audit_events.push(event);
        } else {
            existing_audit_events.push(event);
        }
        wait_writes.extend(writes)?;
    }
    if let TriggerWaitAndEnqueueOutcome::Stale { wait_id } = &outcome {
        let mut event = AuditEvent::legacy(
            "wait_trigger_correlation_stale",
            serde_json::json!({
                "agent_id": message.agent_id,
                "message_id": message.id,
                "wait_condition_id": wait_id,
                "work_item_id": message.work_item_id,
            }),
        );
        event.id = wait_trigger_audit_id(&message.id, None, true);
        if let Some(created_at) = audit_created_at {
            event.created_at = created_at;
        }
        let (event, inserted) = append_audit_event_tx(tx, Some(&message.agent_id), &event)?;
        if inserted {
            audit_events.push(event);
        } else {
            existing_audit_events.push(event);
        }
    }

    Ok(TriggerWaitAndEnqueueResult {
        message,
        message_inserted,
        queue_applied,
        wait_applied: !wait_writes.wait_ids.is_empty(),
        wait_writes,
        audit_events,
        existing_audit_events,
        outcome,
    })
}

fn stage_triggered_wait<'a>(
    staged: &mut Vec<(WaitConditionRecord, crate::wake_contract::WakeMatch<'a>)>,
    condition: &WaitConditionRecord,
    wake: crate::wake_contract::WakeMatch<'a>,
    trigger_id: &str,
    triggered_at: chrono::DateTime<Utc>,
) -> Result<String> {
    let mut triggered = condition.clone();
    triggered.mark_triggered(trigger_id, triggered_at);
    // The pool and this transition share one transaction, with no intervening writes.
    wait_condition_transition(condition, &triggered)?;
    let wait_id = triggered.id.clone();
    staged.push((triggered, wake));
    Ok(wait_id)
}

pub(super) fn agent_message_reply_trigger_tx<'a>(
    tx: &Transaction<'_>,
    message: &'a MessageEnvelope,
) -> Result<Option<&'a str>> {
    let Some(reference) = crate::wake_contract::agent_message_reply_reference(message) else {
        return Ok(None);
    };
    let Some(delivery) = delivery_by_message_id_tx(tx, reference)? else {
        bail!("agent reply reference has no durable delivery");
    };
    if delivery.target_agent_id != message.agent_id
        || delivery.outcome != crate::types::AgentMessageDeliveryOutcome::Accepted
    {
        bail!("agent reply reference is not an accepted same-agent delivery");
    }
    let task_id = message
        .task_id
        .as_deref()
        .expect("validated task reply identity");
    let task: TaskRecord = serde_json::from_str(&tx.query_row(
        "SELECT payload_json FROM tasks WHERE task_id = ?1",
        [task_id],
        |row| row.get::<_, String>(0),
    )?)?;
    let detail = message.metadata.as_ref().and_then(|m| m.get("task_detail"));
    let response_delivery_id = detail
        .and_then(|d| d.get("response_delivery_id"))
        .and_then(serde_json::Value::as_str);
    let Some(crate::types::TaskRecoverySpec::AgentMessageWait {
        target_agent_id,
        after_delivery_rowid: Some(boundary),
        ..
    }) = task.recovery.as_ref()
    else {
        bail!("agent reply reference has no durable request boundary");
    };
    let reply_rowid =
        holon_storage::agent_message_delivery::delivery_rowid_on(tx, &delivery.delivery_id)?;
    if task.agent_id != message.agent_id
        || task.kind != crate::types::TaskKind::AgentMessageWait
        || response_delivery_id != Some(delivery.delivery_id.as_str())
        || delivery.caller.caller_agent_id.as_deref() != Some(target_agent_id.as_str())
        || reply_rowid <= *boundary
    {
        bail!("agent reply reference does not match the durable observation");
    }
    Ok(Some(reference))
}

pub(super) fn wait_generation_matches_tx(
    tx: &Transaction<'_>,
    message: &MessageEnvelope,
    condition: &WaitConditionRecord,
) -> Result<bool> {
    let Some(raw_generation) = message.source_refs.get("wait_generation") else {
        return Ok(true);
    };
    let Ok(expected_generation) = raw_generation.parse::<u64>() else {
        return Ok(false);
    };
    let Some(work_item_id) = condition.work_item_id.as_deref() else {
        return Ok(false);
    };
    let state = execution_protocol_repository::load_state_tx(tx, &message.agent_id)?;
    Ok(state.work_items.get(work_item_id).is_some_and(|record| {
        matches!(
            &record.state,
            crate::domain::execution_protocol::WorkItemExecutionState::Waiting {
                generation,
                wait,
            } if *generation == expected_generation && wait.wait_id == condition.id
        )
    }))
}

pub(in crate::runtime_db) fn validate_wait_condition_expectation_tx(
    tx: &Transaction<'_>,
    expected: &WaitConditionExpectation,
) -> Result<()> {
    let actual = tx
        .query_row(
            "SELECT agent_id, status, updated_at
             FROM wait_conditions
             WHERE wait_condition_id = ?1",
            [&expected.id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    let expected_status = crate::runtime_db::repositories::enum_string(&expected.status)?;
    let expected_updated_at = crate::runtime_db::repositories::timestamp(expected.updated_at);
    if actual
        .as_ref()
        .is_none_or(|(agent_id, status, updated_at)| {
            agent_id != &expected.agent_id
                || status != &expected_status
                || updated_at != &expected_updated_at
        })
    {
        return Err(RuntimeStateTransitionConflict::concurrent_mutation(
            "wait_condition_trigger",
            &expected.id,
        )
        .into());
    }
    Ok(())
}

pub(super) fn validate_task_expectation_tx(
    tx: &Transaction<'_>,
    expected: &TaskExpectation,
) -> Result<()> {
    let actual = tx
        .query_row(
            "SELECT payload_json FROM tasks WHERE task_id = ?1",
            [&expected.id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<TaskRecord>(&payload))
        .transpose()?;
    if actual.as_ref().is_none_or(|task| {
        task.agent_id != expected.agent_id
            || task.work_item_id != expected.work_item_id
            || task.status != expected.status
            || task.updated_at != expected.updated_at
            || task.parent_message_id != expected.result_message_id
    }) {
        return Err(
            RuntimeStateTransitionConflict::concurrent_mutation("task_wait", &expected.id).into(),
        );
    }
    Ok(())
}

pub(in crate::runtime_db) fn validate_wait_condition_tx(
    tx: &Transaction<'_>,
    incoming: &WaitConditionRecord,
) -> Result<()> {
    let existing = tx
        .query_row(
            "SELECT payload_json FROM wait_conditions WHERE wait_condition_id = ?1",
            [&incoming.id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<WaitConditionRecord>(&payload))
        .transpose()?;
    if let Some(existing) = existing.as_ref() {
        wait_condition_transition(existing, incoming)?;
    }
    if incoming.kind == crate::types::WaitConditionKind::Timer
        && matches!(
            incoming.status,
            WaitConditionStatus::Active | WaitConditionStatus::Triggered
        )
    {
        let valid = tx.query_row(
            "SELECT EXISTS(
               SELECT 1 FROM timers t
               WHERE t.timer_id = ?1 AND t.agent_id = ?2
                 AND (t.status = 'paused'
                   OR (t.status = 'active' AND t.next_fire_at IS NOT NULL)
                   OR (t.status = 'completed' AND EXISTS(
                     SELECT 1 FROM timer_wakes w
                     WHERE w.timer_id = t.timer_id AND w.status = 'pending'))))",
            params![incoming.subject_ref, incoming.agent_id],
            |row| row.get::<_, bool>(0),
        )?;
        if !valid {
            return Err(RuntimeStateTransitionConflict::concurrent_mutation(
                "timer_wait",
                incoming.subject_ref.as_deref().unwrap_or(&incoming.id),
            )
            .into());
        }
    }
    Ok(())
}
