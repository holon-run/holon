use super::*;
use crate::runtime_db as db;

impl RuntimeTransitionRepository<'_> {
    pub fn commit_agent_posture(
        &self,
        command: &AgentPostureTransitionCommand,
    ) -> Result<TransitionCommit> {
        self.commit_agent_posture_with_started_turn(command, None)
    }

    pub(crate) fn commit_agent_posture_with_started_turn(
        &self,
        command: &AgentPostureTransitionCommand,
        started_turn: Option<&TurnRecord>,
    ) -> Result<TransitionCommit> {
        if let Some(turn) = started_turn {
            anyhow::ensure!(
                turn.agent_id == command.agent_id
                    && Some(&turn.turn_id) == command.agent_state.record.current_turn_id.as_ref()
                    && turn.turn_index == command.agent_state.record.turn_index
                    && turn.terminal.is_none(),
                "started Turn and posture differ"
            );
        }
        anyhow::ensure!(
            command.agent_id == command.agent_state.record.id,
            "agent posture transition identity mismatch"
        );
        self.db
            .transaction(|tx| self.commit_agent_posture_tx(tx, command, started_turn))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn commit_agent_posture_tx(
        &self,
        tx: &Transaction<'_>,
        command: &AgentPostureTransitionCommand,
        started_turn: Option<&TurnRecord>,
    ) -> Result<TransitionCommit> {
        self.validate_input_scope_tx(tx, &command.agent_id)?;
        if let Some(expected) = command.expected_incarnation {
            let check: Option<(bool, bool)> = tx
                .query_row(
                    "SELECT
                        json_type(payload_json) = 'object',
                        COALESCE(json_extract(payload_json, '$.status'), '') != 'deleted'
                          AND status != 'deleted'
                          AND (CASE
                                 WHEN json_type(payload_json, '$.incarnation') IS NULL THEN 1
                                 WHEN json_type(payload_json, '$.incarnation') = 'integer'
                                   AND json_extract(payload_json, '$.incarnation') > 0
                                 THEN json_extract(payload_json, '$.incarnation')
                               END) = ?2
                     FROM agent_identities
                     WHERE agent_id = ?1",
                    rusqlite::params![&command.agent_id, i64::try_from(expected)?],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((is_object, current)) = check {
                anyhow::ensure!(is_object, "invalid agent identity payload");
                anyhow::ensure!(
                    current,
                    "agent mutation identity incarnation is no longer current"
                );
            }
        }
        validate_agent_state_mutation_tx(tx, Some(&command.agent_state))?;
        if let Some(turn) = started_turn {
            let incarnation = self
                .input_scope
                .as_ref()
                .map(|scope| scope.identity_incarnation)
                .or(command.expected_incarnation)
                .context("started Turn requires an identity incarnation")?;
            db::turn_start::validate_start_admission_tx(
                tx,
                &command.agent_state.record,
                turn,
                incarnation,
            )?;
            db::turn_start::validate_prepared_turn_index_tx(tx, turn)?;
            self.validate_terminal_input_keys_tx(tx, turn)?;
        }
        inject_fault(command.fault, TransitionFaultPoint::AfterValidation)?;

        let agent_state_applied = apply_agent_state_mutation_tx(tx, Some(&command.agent_state))?;
        if !agent_state_applied && started_turn.is_none() {
            return Ok(TransitionCommit::default());
        }
        if let Some(turn) = started_turn {
            upsert_turn_record_tx(tx, turn)?;
        }
        inject_fault(command.fault, TransitionFaultPoint::AfterCanonicalWrites)?;

        finish_transition_with_cleanup_tx(
            tx,
            self.input_scope.as_ref(),
            self.cleanup_input,
            true,
            &command.agent_id,
            &command.audit_events,
            &[],
            command.fault,
            PostCommitEffects {
                agent_state: Some(command.agent_state.clone()),
                turns: started_turn.into_iter().cloned().collect(),
                ..PostCommitEffects::default()
            },
        )
    }

    #[cfg(test)]
    pub fn commit_queue_head_no_progress(
        &self,
        command: &QueueHeadNoProgressCommand,
    ) -> Result<Option<QueueHeadNoProgressCommit>> {
        let now = Utc::now();
        let audit_event_id = crate::ids::audit_event_id();
        self.db.transaction(|tx| {
            self.commit_queue_head_no_progress_tx(tx, command, now, &audit_event_id)
        })
    }

    pub(super) fn commit_queue_head_no_progress_tx(
        &self,
        tx: &Transaction<'_>,
        command: &QueueHeadNoProgressCommand,
        now: chrono::DateTime<Utc>,
        audit_event_id: &str,
    ) -> Result<Option<QueueHeadNoProgressCommit>> {
        if command.max_attempts == 0 {
            bail!("queue-head no-progress budget must be non-zero");
        }
        if command.expected.message_id != command.quarantined.message_id
            || command.expected.agent_id != command.quarantined.agent_id
            || command.expected.agent_id != command.agent_id
        {
            bail!("queue-head no-progress identity must remain unchanged");
        }
        if !matches!(
            command.expected.status,
            QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
        ) || command.quarantined.status != QueueEntryStatus::Quarantined
        {
            bail!("queue-head no-progress requires an active head and quarantined terminal record");
        }

        self.validate_input_scope_tx(tx, &command.agent_id)?;
        let current = tx
            .query_row(
                "SELECT payload_json FROM queue_entries WHERE message_id = ?1",
                [&command.expected.message_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|payload| serde_json::from_str::<QueueEntryRecord>(&payload))
            .transpose()?;
        if current.as_ref() != Some(&command.expected) {
            return Ok(None);
        }

        let previous = tx
            .query_row(
                "SELECT attempts, max_attempts, status, first_reason, first_deferred_at
                 FROM queue_head_no_progress
                 WHERE message_id = ?1",
                [&command.expected.message_id],
                |row| {
                    Ok((
                        row.get::<_, u32>(0)?,
                        row.get::<_, u32>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()?;
        if previous
            .as_ref()
            .is_some_and(|(_, _, status, _, _)| status == "quarantined")
        {
            return Ok(None);
        }
        inject_fault(command.fault, TransitionFaultPoint::AfterValidation)?;
        let attempt = previous
            .as_ref()
            .map_or(1, |(attempts, _, _, _, _)| attempts.saturating_add(1));
        let max_attempts = previous
            .as_ref()
            .map_or(command.max_attempts, |(_, max, _, _, _)| *max);
        let first_reason = previous
            .as_ref()
            .map_or(command.reason.as_str(), |(_, _, _, reason, _)| {
                reason.as_str()
            });
        let first_deferred_at = previous
            .as_ref()
            .map_or_else(|| now.to_rfc3339(), |(_, _, _, _, value)| value.clone());
        let quarantined = attempt >= max_attempts;
        let status = if quarantined {
            "quarantined"
        } else {
            "bounded_defer"
        };

        validate_agent_state_mutation_tx(tx, quarantined.then_some(&command.agent_state))?;
        let mut timer_retirement_audits = Vec::new();
        if quarantined
            && !db::repositories::compare_and_set_queue_entry_with_audits_tx(
                tx,
                &command.expected,
                &command.quarantined,
                &mut timer_retirement_audits,
            )?
        {
            return Ok(None);
        }
        tx.execute(
            "INSERT INTO queue_head_no_progress (
                message_id, agent_id, attempts, max_attempts, status,
                first_reason, last_reason, first_deferred_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(message_id) DO UPDATE SET
                attempts = excluded.attempts,
                max_attempts = excluded.max_attempts,
                status = excluded.status,
                last_reason = excluded.last_reason,
                updated_at = excluded.updated_at",
            rusqlite::params![
                command.expected.message_id,
                command.agent_id,
                attempt,
                max_attempts,
                status,
                first_reason,
                command.reason,
                first_deferred_at,
                now.to_rfc3339(),
            ],
        )?;
        if quarantined {
            apply_agent_state_mutation_tx(tx, Some(&command.agent_state))?;
        }
        inject_fault(command.fault, TransitionFaultPoint::AfterCanonicalWrites)?;
        let event_kind = if quarantined {
            "scheduler_queue_head_quarantined"
        } else {
            "scheduler_queue_head_deferred"
        };
        let mut event = AuditEvent::legacy(
            event_kind,
            serde_json::json!({
                "message_id": command.expected.message_id,
                "agent_id": command.agent_id,
                "reason": command.reason,
                "scenario_class": command.scenario_class,
                "attempt": attempt,
                "max_attempts": max_attempts,
                "queue_disposition": status,
            }),
        );
        event.id = audit_event_id.to_owned();
        event.created_at = now;
        let mut commit = finish_transition_tx(
            tx,
            self.input_scope.as_ref(),
            true,
            &command.agent_id,
            &[event],
            &[],
            command.fault,
            PostCommitEffects {
                scheduling_write_keys: timer_retirement_audits
                    .iter()
                    .map(|event| {
                        Ok(crate::runtime::resident_scheduling::SchedulingKey::wake(
                            event.data["timer_id"]
                                .as_str()
                                .context("Timer retirement omitted Timer ID")?,
                            event.data["message_id"]
                                .as_str()
                                .context("Timer retirement omitted Message ID")?,
                        ))
                    })
                    .collect::<Result<_>>()?,
                agent_state: quarantined.then(|| command.agent_state.clone()),
                removed_queue_message_ids: quarantined
                    .then(|| command.expected.message_id.clone())
                    .into_iter()
                    .collect(),
                notify_scheduler: quarantined,
                ..PostCommitEffects::default()
            },
        )?;
        let mut retirement_events = AuditEventAck::from_events(timer_retirement_audits)?;
        retirement_events.append(&mut commit.effects.audit_events);
        commit.effects.audit_events = retirement_events;
        let outcome = if quarantined {
            QueueHeadNoProgressOutcome::Quarantined {
                attempt,
                max_attempts,
            }
        } else {
            QueueHeadNoProgressOutcome::BoundedDefer {
                attempt,
                max_attempts,
            }
        };
        Ok(Some(QueueHeadNoProgressCommit { outcome, commit }))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn commit_turn_terminal_tx(
        &self,
        tx: &Transaction<'_>,
        command: &TurnTerminalTransitionCommand,
    ) -> Result<TransitionCommit> {
        self.validate_input_scope_tx(tx, &command.agent_id)?;
        self.validate_terminal_input_keys_tx(tx, &command.turn_record)?;
        for record in &command.terminal_tool_executions {
            self.validate_input_key_tx(
                tx,
                crate::runtime::resident_input_evidence::InputEvidenceFamily::ToolExecution,
                &record.id,
            )?;
        }

        validate_agent_state_mutation_tx(tx, Some(&command.agent_state))?;
        validate_terminal_tool_execution_mutations_tx(
            tx,
            &command.agent_id,
            &command.terminal_tool_executions,
        )?;
        db::current_run_abort::validate_terminal_tx(tx, &command.turn_record)?;
        inject_fault(command.fault, TransitionFaultPoint::AfterValidation)?;

        let agent_state_applied = apply_agent_state_mutation_tx(tx, Some(&command.agent_state))?;
        inject_fault(
            command.fault,
            TransitionFaultPoint::AfterTerminalAgentStateWrite,
        )?;
        let turn_record_applied = tx
            .query_row(
                "SELECT payload_json FROM turn_records WHERE turn_id = ?1",
                [&command.turn_record.turn_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|payload| serde_json::from_str::<TurnRecord>(&payload))
            .transpose()?
            .as_ref()
            != Some(&command.turn_record);
        let interrupted_tools = persist_terminal_turn_and_interrupt_open_tools_tx(
            tx,
            &command.agent_id,
            &command.turn_record,
            &command.terminal_tool_executions,
        )?;
        let terminal_tool_execution_applied =
            !command.terminal_tool_executions.is_empty() || !interrupted_tools.is_empty();
        inject_fault(
            command.fault,
            TransitionFaultPoint::AfterTerminalTurnRecordWrite,
        )?;
        let applied = agent_state_applied || turn_record_applied || terminal_tool_execution_applied;
        if !applied {
            return Ok(TransitionCommit::default());
        }
        inject_fault(command.fault, TransitionFaultPoint::AfterCanonicalWrites)?;

        finish_transition_with_cleanup_tx(
            tx,
            self.input_scope.as_ref(),
            self.cleanup_input,
            applied,
            &command.agent_id,
            &command.audit_events,
            &[],
            command.fault,
            PostCommitEffects {
                agent_state: Some(command.agent_state.clone()),
                turns: vec![command.turn_record.clone()],
                tool_executions: command
                    .terminal_tool_executions
                    .iter()
                    .cloned()
                    .chain(interrupted_tools)
                    .collect(),
                ..PostCommitEffects::default()
            },
        )
    }
}

pub(super) fn validate_terminal_tool_execution_mutations_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    incoming: &[ToolExecutionRecord],
) -> Result<()> {
    for terminal in incoming {
        let wait_success = terminal.tool_name == crate::tool::names::WAIT_FOR
            && terminal.status == crate::types::ToolExecutionStatus::Success;
        anyhow::ensure!(
            terminal.agent_id == agent_id
                && (terminal.status == crate::types::ToolExecutionStatus::Interrupted
                    || wait_success)
                && terminal.completed_at.is_some(),
            "terminal tool execution mutation must be a completed interruption or WaitFor success for the same agent"
        );
        let existing = tx
            .query_row(
                "SELECT payload_json FROM tool_executions WHERE evidence_id = ?1",
                [&terminal.id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|payload| serde_json::from_str::<ToolExecutionRecord>(&payload))
            .transpose()?;
        if existing.is_none() {
            anyhow::ensure!(
                wait_success,
                "deferred tool execution {} is missing",
                terminal.id
            );
            continue;
        }
        let existing = existing.expect("existing tool execution was checked");
        anyhow::ensure!(
            existing.status == crate::types::ToolExecutionStatus::Deferred
                && existing.agent_id == terminal.agent_id
                && existing.work_item_id == terminal.work_item_id
                && existing.turn_index == terminal.turn_index
                && existing.turn_id == terminal.turn_id
                && existing.tool_name == terminal.tool_name
                && existing.created_at == terminal.created_at
                && existing.authority_class == terminal.authority_class
                && existing.input == terminal.input
                && existing.invocation_surface == terminal.invocation_surface,
            "conflicting terminal tool execution mutation for {}",
            terminal.id
        );
    }
    Ok(())
}

/// Shared terminal-turn persistence entrypoint for both online turn
/// finalization and startup crash recovery: persists the terminal `TurnRecord`,
/// writes any explicit terminal tool executions, and interrupts every
/// remaining open (`Pending` or `Deferred`) tool execution on that turn.
pub(super) fn persist_terminal_turn_and_interrupt_open_tools_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    turn_record: &TurnRecord,
    terminal_tool_executions: &[ToolExecutionRecord],
) -> Result<Vec<ToolExecutionRecord>> {
    upsert_turn_record_tx(tx, turn_record)?;
    for tool_execution in terminal_tool_executions {
        insert_tool_evidence_tx(tx, tool_execution)?;
    }
    interrupt_open_tool_executions_for_terminal_turn_tx(tx, agent_id, turn_record)
}

pub(super) fn interrupt_open_tool_executions_for_terminal_turn_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    turn_record: &TurnRecord,
) -> Result<Vec<ToolExecutionRecord>> {
    let Some(terminal) = turn_record.terminal.as_ref() else {
        return Ok(Vec::new());
    };
    let mut statement = tx.prepare(
        "SELECT payload_json
         FROM tool_executions
         WHERE agent_id = ?1 AND turn_id = ?2
           AND json_extract(payload_json,'$.status') IN ('deferred','pending')
         ORDER BY created_at, evidence_id",
    )?;
    let open = statement
        .query_map(rusqlite::params![agent_id, turn_record.turn_id], |row| {
            row.get::<_, String>(0)
        })?
        .map(|row| Ok(serde_json::from_str::<ToolExecutionRecord>(&row?)?))
        .collect::<Result<Vec<_>>>()?;
    drop(statement);

    let reason = terminal
        .reason
        .as_deref()
        .filter(|reason| !reason.trim().is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("turn_terminal_{:?}", terminal.kind).to_lowercase());
    let mut interrupted = Vec::new();
    for mut record in open {
        if record.status == crate::types::ToolExecutionStatus::Pending {
            db::external_command_attempts::interrupt(&mut record, terminal.completed_at);
            insert_tool_evidence_tx(tx, &record)?;
            interrupted.push(record);
            continue;
        }
        let completion_request_id = record
            .output
            .pointer("/envelope/result/completion_request_id")
            .cloned();
        record.status = crate::types::ToolExecutionStatus::Interrupted;
        record.completed_at = Some(terminal.completed_at);
        record.duration_ms = terminal
            .completed_at
            .signed_duration_since(record.created_at)
            .num_milliseconds()
            .max(0) as u64;
        record.summary = format!("Interrupted: {reason}");
        record.output = serde_json::json!({
            "disposition": "interrupted",
            "reason": reason,
            "turn_terminal_kind": terminal.kind,
            "completion_request_id": completion_request_id,
        });
        insert_tool_evidence_tx(tx, &record)?;
        interrupted.push(record);
    }
    Ok(interrupted)
}

pub(super) fn upsert_completion_tool_execution_tx(
    tx: &Transaction<'_>,
    tool_execution: &ToolExecutionRecord,
) -> Result<bool> {
    let existing = tx
        .query_row(
            "SELECT payload_json FROM tool_executions WHERE evidence_id = ?1",
            [&tool_execution.id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<ToolExecutionRecord>(&payload))
        .transpose()?;
    if let Some(existing) = existing {
        if existing == *tool_execution {
            return Ok(false);
        }
        anyhow::ensure!(
            existing.status == crate::types::ToolExecutionStatus::Deferred
                && tool_execution.status == crate::types::ToolExecutionStatus::Success
                && existing.agent_id == tool_execution.agent_id
                && existing.work_item_id == tool_execution.work_item_id
                && existing.turn_index == tool_execution.turn_index
                && existing.turn_id == tool_execution.turn_id
                && existing.tool_name == tool_execution.tool_name
                && existing.created_at == tool_execution.created_at
                && existing.authority_class == tool_execution.authority_class
                && existing.input == tool_execution.input
                && existing.invocation_surface == tool_execution.invocation_surface,
            "conflicting CompleteWorkItem tool execution evidence for {}",
            tool_execution.id
        );
    }
    insert_tool_evidence_tx(tx, tool_execution)?;
    Ok(true)
}
