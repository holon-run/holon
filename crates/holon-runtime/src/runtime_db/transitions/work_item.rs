use super::*;
use crate::runtime_db as db;

impl RuntimeTransitionRepository<'_> {
    #[cfg(test)]
    pub fn commit_work_item_focus(
        &self,
        command: &WorkItemFocusTransitionCommand,
    ) -> Result<TransitionCommit> {
        self.commit_work_item_focus_internal(
            command,
            &ExecutionProtocolTransition::default(),
            false,
            None,
            false,
        )
    }

    pub(crate) fn commit_agent_deletion_work_item(
        &self,
        command: &WorkItemFocusTransitionCommand,
    ) -> Result<TransitionCommit> {
        self.commit_work_item_focus_internal(
            command,
            &ExecutionProtocolTransition::default(),
            false,
            None,
            true,
        )
    }

    fn commit_work_item_focus_internal(
        &self,
        command: &WorkItemFocusTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
        completion_tool_execution: Option<&ToolExecutionRecord>,
        agent_deletion: bool,
    ) -> Result<TransitionCommit> {
        self.db.transaction(|tx| {
            self.commit_work_item_focus_with_retirement_tx(
                tx,
                command,
                execution_protocol,
                synchronize_execution_protocol,
                completion_tool_execution,
                agent_deletion,
            )
        })
    }

    pub(in crate::runtime_db) fn commit_work_item_focus_tx(
        &self,
        tx: &Transaction<'_>,
        command: &WorkItemFocusTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
        completion_tool_execution: Option<&ToolExecutionRecord>,
    ) -> Result<TransitionCommit> {
        self.commit_work_item_focus_with_retirement_tx(
            tx,
            command,
            execution_protocol,
            synchronize_execution_protocol,
            completion_tool_execution,
            false,
        )
    }

    pub(in crate::runtime_db) fn commit_work_item_focus_with_retirement_tx(
        &self,
        tx: &Transaction<'_>,
        command: &WorkItemFocusTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
        completion_tool_execution: Option<&ToolExecutionRecord>,
        agent_deletion: bool,
    ) -> Result<TransitionCommit> {
        if agent_deletion {
            execution_protocol_repository::validate_agent_deletion_retirement_tx(
                tx,
                &command.agent_id,
            )?;
            anyhow::ensure!(
                command.agent_state.record.id == command.agent_id
                    && command.agent_state.record.current_work_item_id.is_none()
                    && command
                        .agent_state
                        .record
                        .current_turn_work_item_id
                        .is_none()
                    && command
                        .agent_state
                        .record
                        .current_execution_binding
                        .is_none()
                    && command.work_items.iter().all(|mutation| {
                        matches!(mutation, WorkItemMutation::Update { .. })
                            && mutation.record().agent_id == command.agent_id
                            && mutation.record().state != WorkItemState::Open
                    })
                    && command.wait_conditions.is_empty()
                    && command.continuations.iter().all(|frame| {
                        frame.agent_id == command.agent_id
                            && frame.state == WorkItemContinuationState::Cancelled
                    }),
                "agent deletion must release focus and execution ownership without admitting work"
            );
        }
        self.validate_input_scope_tx(tx, &command.agent_id)?;
        for record in &command.brief_evidence {
            self.validate_cleanup_input_key_tx(
                tx,
                crate::runtime::resident_input_evidence::InputEvidenceFamily::Brief,
                &record.id,
            )?;
        }
        if let Some(record) = completion_tool_execution {
            self.validate_cleanup_input_key_tx(
                tx,
                crate::runtime::resident_input_evidence::InputEvidenceFamily::ToolExecution,
                &record.id,
            )?;
        }

        for work_item in &command.work_items {
            validate_work_item_mutation_tx(tx, work_item)?;
        }
        for condition in &command.wait_conditions {
            validate_wait_condition_tx(tx, condition)?;
        }
        validate_active_work_item_continuations_tx(
            tx,
            &command.agent_id,
            command.active_continuation_expectations.as_deref(),
            &command.continuations,
        )?;
        for continuation in &command.continuations {
            validate_work_item_continuation_tx(
                tx,
                continuation,
                &command.continuation_expectations,
            )?;
        }
        validate_agent_state_mutation_tx(tx, Some(&command.agent_state))?;
        if agent_deletion && command.agent_state.expected.is_none() {
            let actual = agent_state_tx(tx, &command.agent_id)?;
            if actual.is_some() && actual.as_ref() != Some(command.agent_state.record.as_ref()) {
                return Err(RuntimeStateTransitionConflict::concurrent_mutation(
                    "agent_state",
                    &command.agent_id,
                )
                .into());
            }
        }
        validate_focus_target_tx(tx, &command.agent_state.record)?;
        let execution_protocol = if synchronize_execution_protocol {
            execution_protocol_repository::synchronize_work_item_revisions_tx(
                tx,
                &command.agent_id,
                execution_protocol,
                &command.work_items,
            )?
        } else {
            execution_protocol.clone()
        };
        if let Some(tool_execution) = completion_tool_execution {
            let completion = CompletionTransition {
                requires_execution_continuation: false,
                work_items: command.work_items.clone(),
                wait_conditions: command.wait_conditions.clone(),
                continuation_expectations: command.continuation_expectations.clone(),
                continuations: command.continuations.clone(),
                tool_execution: tool_execution.clone(),
                index_changes: command.index_changes.clone(),
            };
            validate_completion_transition_tx(tx, &command.agent_id, &completion)?;
            validate_completion_execution_commands(&completion, &execution_protocol.commands)?;
        }
        let execution_protocol = execution_protocol_repository::validate_execution_commands_tx(
            tx,
            &command.agent_id,
            execution_protocol.bootstrap.as_ref(),
            &execution_protocol.commands,
            &command.work_items,
            &command.wait_conditions,
            &command.continuations,
        )?;
        inject_fault(command.fault, TransitionFaultPoint::AfterValidation)?;

        let skip_absent_deleted_state = agent_deletion
            && command.agent_state.expected.is_none()
            && agent_state_tx(tx, &command.agent_id)?.is_none();
        let agent_state_applied = if skip_absent_deleted_state {
            false
        } else {
            apply_agent_state_mutation_tx(tx, Some(&command.agent_state))?
        };
        let mut applied = agent_state_applied;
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
        for continuation in &command.continuations {
            applied |= upsert_work_item_continuation_tx(tx, continuation)?;
        }
        let mut writer = self.scoped_input_writer(tx);
        if let Some(tool_execution) = completion_tool_execution {
            applied |= writer.upsert_completion_tool_execution(tx, tool_execution)?;
        }
        let mut agent_deletion_retired = false;
        if agent_deletion {
            agent_deletion_retired =
                execution_protocol_repository::retire_agent_execution_tx(tx, &command.agent_id)?;
            applied |= agent_deletion_retired;
        }
        applied |= execution_protocol
            .as_ref()
            .is_some_and(|prepared| prepared.has_writes());
        if !applied {
            return Ok(TransitionCommit::default());
        }
        let (mut execution_protocol, input_evidence_delta) =
            execution_protocol_repository::persist_execution_commands_with_cleanup_input_facts_tx(
                tx,
                execution_protocol,
                self.input_scope.as_ref(),
                self.cleanup_input,
            )?;
        if execution_protocol.is_none() && agent_deletion_retired {
            execution_protocol = Some(execution_protocol_repository::load_state_tx(
                tx,
                &command.agent_id,
            )?);
        }
        for brief in &command.brief_evidence {
            writer.insert_brief_evidence(tx, brief)?;
        }
        inject_fault(command.fault, TransitionFaultPoint::AfterCanonicalWrites)?;

        let commit = finish_transition_with_writer_tx(
            tx,
            &mut writer,
            applied,
            &command.agent_id,
            &command.audit_events,
            &command.index_changes,
            command.fault,
            PostCommitEffects {
                agent_state: (!skip_absent_deleted_state).then(|| command.agent_state.clone()),
                work_items,
                wait_condition_writes,
                briefs: command.brief_evidence.clone(),
                tool_executions: completion_tool_execution.into_iter().cloned().collect(),
                execution_protocol,
                input_evidence_delta,
                notify_scheduler: command.notify_scheduler,
                ..PostCommitEffects::default()
            },
        )?;
        Ok(commit)
    }

    #[cfg(test)]
    pub fn commit_work_item(
        &self,
        command: &WorkItemTransitionCommand,
    ) -> Result<TransitionCommit> {
        self.commit_work_item_internal(command, &ExecutionProtocolTransition::default(), false)
    }

    #[cfg(test)]
    fn commit_work_item_internal(
        &self,
        command: &WorkItemTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
    ) -> Result<TransitionCommit> {
        self.db.transaction(|tx| {
            self.commit_work_item_tx(
                tx,
                command,
                execution_protocol,
                synchronize_execution_protocol,
            )
        })
    }

    pub(in crate::runtime_db) fn commit_work_item_tx(
        &self,
        tx: &Transaction<'_>,
        command: &WorkItemTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
    ) -> Result<TransitionCommit> {
        let record = command.mutation.record().clone();
        self.validate_input_scope_tx(tx, &command.agent_id)?;
        for record in &command.brief_evidence {
            self.validate_cleanup_input_key_tx(
                tx,
                crate::runtime::resident_input_evidence::InputEvidenceFamily::Brief,
                &record.id,
            )?;
        }

        validate_work_item_mutation_tx(tx, &command.mutation)?;
        validate_agent_state_mutation_tx(tx, command.agent_state.as_ref())?;
        let work_items = std::slice::from_ref(&command.mutation);
        let execution_protocol = if synchronize_execution_protocol {
            execution_protocol_repository::synchronize_work_item_revisions_tx(
                tx,
                &command.agent_id,
                execution_protocol,
                work_items,
            )?
        } else {
            execution_protocol.clone()
        };
        let execution_protocol = execution_protocol_repository::validate_execution_commands_tx(
            tx,
            &command.agent_id,
            execution_protocol.bootstrap.as_ref(),
            &execution_protocol.commands,
            work_items,
            &[],
            &[],
        )?;
        inject_fault(command.fault, TransitionFaultPoint::AfterValidation)?;
        let mut applied = apply_work_item_mutation_tx(tx, &command.mutation)?;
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
        let mut writer = self.scoped_input_writer(tx);
        for brief in &command.brief_evidence {
            writer.insert_brief_evidence(tx, brief)?;
        }
        inject_fault(command.fault, TransitionFaultPoint::AfterCanonicalWrites)?;
        let commit = finish_transition_with_writer_tx(
            tx,
            &mut writer,
            applied,
            &command.agent_id,
            &command.audit_events,
            &command.index_changes,
            command.fault,
            PostCommitEffects {
                agent_state: command.agent_state.clone(),
                work_items: applied.then_some(record.clone()).into_iter().collect(),
                briefs: command.brief_evidence.clone(),
                execution_protocol,
                input_evidence_delta,
                notify_scheduler: command.notify_scheduler,
                ..PostCommitEffects::default()
            },
        )?;
        Ok(commit)
    }
}

pub(super) fn validate_agent_state_mutation_tx(
    tx: &Transaction<'_>,
    mutation: Option<&AgentStateMutation>,
) -> Result<()> {
    let Some(mutation) = mutation else {
        return Ok(());
    };
    if let Some(expected) = mutation.expected.as_ref() {
        let actual = agent_state_tx(tx, &mutation.record.id)?;
        if actual.as_ref() != Some(expected.as_ref())
            && actual.as_ref() != Some(mutation.record.as_ref())
        {
            return Err(RuntimeStateTransitionConflict::concurrent_mutation(
                "agent_state",
                &mutation.record.id,
            )
            .into());
        }
    }
    Ok(())
}

fn validate_focus_target_tx(tx: &Transaction<'_>, state: &AgentState) -> Result<()> {
    let Some(work_item_id) = state.current_work_item_id.as_deref() else {
        return Ok(());
    };
    let target = tx
        .query_row(
            "SELECT agent_id, payload_json FROM work_items WHERE work_item_id = ?1",
            [work_item_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    let Some((owner_agent_id, payload_json)) = target else {
        return Err(RuntimeError::not_found(
            "work_item_not_found",
            format!(
                "cannot focus missing work item {work_item_id} for agent {}",
                state.id
            ),
        )
        .with_safe_context("work_item_id", work_item_id)
        .with_safe_context("agent_id", &state.id)
        .into());
    };
    let record: WorkItemRecord = serde_json::from_str(&payload_json)?;
    if owner_agent_id != state.id || record.agent_id != state.id {
        return Err(RuntimeError::policy(
            "work_item_access_denied",
            format!("cannot focus work item {work_item_id} owned by another agent"),
        )
        .with_safe_context("work_item_id", work_item_id)
        .with_safe_context("agent_id", &state.id)
        .into());
    }
    if record.state != WorkItemState::Open {
        return Err(RuntimeError::validation(
            "work_item_completed",
            format!("cannot focus completed work item {work_item_id}"),
        )
        .with_safe_context("work_item_id", work_item_id)
        .into());
    }
    Ok(())
}

pub(super) fn validate_work_item_continuation_tx(
    tx: &Transaction<'_>,
    incoming: &WorkItemContinuationFrame,
    expectations: &[WorkItemContinuationFrame],
) -> Result<()> {
    let existing = tx
        .query_row(
            "SELECT payload_json FROM work_item_continuations WHERE continuation_id = ?1",
            [&incoming.id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<WorkItemContinuationFrame>(&payload))
        .transpose()?;
    if existing.as_ref() == Some(incoming) {
        return Ok(());
    }
    let expected = expectations
        .iter()
        .find(|expected| expected.id == incoming.id);
    if existing.as_ref() != expected {
        return Err(RuntimeStateTransitionConflict::concurrent_mutation(
            "work_item_continuation",
            &incoming.id,
        )
        .into());
    }
    if let Some(existing) = existing {
        if existing.agent_id != incoming.agent_id
            || existing.suspended_work_item_id != incoming.suspended_work_item_id
            || existing.active_work_item_id != incoming.active_work_item_id
            || existing.return_policy != incoming.return_policy
            || incoming.updated_at < existing.updated_at
        {
            return Err(anyhow!(
                "work item continuation {} changed before runtime transition commit",
                incoming.id
            ));
        }
    }
    Ok(())
}

fn validate_active_work_item_continuations_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    expected: Option<&[WorkItemContinuationFrame]>,
    incoming: &[WorkItemContinuationFrame],
) -> Result<()> {
    let Some(expected) = expected else {
        return Ok(());
    };
    let mut statement = tx.prepare(
        "SELECT payload_json
         FROM work_item_continuations
         WHERE agent_id = ?1 AND state = 'active'
         ORDER BY continuation_id ASC",
    )?;
    let rows = statement.query_map([agent_id], |row| row.get::<_, String>(0))?;
    let actual = rows
        .map(|row| {
            serde_json::from_str::<WorkItemContinuationFrame>(&row?).map_err(anyhow::Error::from)
        })
        .collect::<Result<Vec<_>>>()?;
    let actual = actual
        .into_iter()
        .map(|frame| (frame.id.clone(), frame))
        .collect::<BTreeMap<_, _>>();
    let expected = expected
        .iter()
        .cloned()
        .map(|frame| (frame.id.clone(), frame))
        .collect::<BTreeMap<_, _>>();
    let mut committed = expected.clone();
    for frame in incoming {
        if frame.state == WorkItemContinuationState::Active {
            committed.insert(frame.id.clone(), frame.clone());
        } else {
            committed.remove(&frame.id);
        }
    }
    if actual != expected && actual != committed {
        return Err(RuntimeStateTransitionConflict::concurrent_mutation(
            "work_item_continuation_topology",
            agent_id,
        )
        .into());
    }
    Ok(())
}

pub(super) fn validate_completion_transition_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    completion: &CompletionTransition,
) -> Result<()> {
    anyhow::ensure!(
        completion.tool_execution.agent_id == agent_id
            && completion.tool_execution.tool_name == crate::tool::names::COMPLETE_WORK_ITEM
            && completion.tool_execution.status == crate::types::ToolExecutionStatus::Success,
        "completion transition requires the committed CompleteWorkItem tool execution"
    );
    anyhow::ensure!(
        completion
            .work_items
            .iter()
            .any(|mutation| mutation.record().state == WorkItemState::Completed),
        "completion transition requires an atomic completed WorkItem mutation"
    );
    for continuation in &completion.continuations {
        let existing = tx
            .query_row(
                "SELECT payload_json FROM work_item_continuations WHERE continuation_id = ?1",
                [&continuation.id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|payload| serde_json::from_str::<WorkItemContinuationFrame>(&payload))
            .transpose()?
            .ok_or_else(|| anyhow!("completion continuation frame is missing"))?;
        let matching_identity = existing.agent_id == agent_id
            && existing.suspended_work_item_id == continuation.suspended_work_item_id
            && existing.active_work_item_id == continuation.active_work_item_id;
        let valid_transition = existing.state == crate::types::WorkItemContinuationState::Active
            && matches!(
                continuation.state,
                crate::types::WorkItemContinuationState::Resumed
                    | crate::types::WorkItemContinuationState::Cancelled
            );
        anyhow::ensure!(
            matching_identity && (valid_transition || existing == *continuation),
            "completion continuation transition is stale or mismatched"
        );
    }
    Ok(())
}

pub(super) fn validate_completion_execution_commands(
    completion: &CompletionTransition,
    commands: &[crate::domain::execution_protocol::ExecutionProtocolCommand],
) -> Result<()> {
    for continuation in &completion.continuations {
        if continuation.state != crate::types::WorkItemContinuationState::Resumed {
            continue;
        }
        anyhow::ensure!(
            commands.iter().any(|command| matches!(
                command,
                crate::domain::execution_protocol::ExecutionProtocolCommand::ResumeWorkItemContinuation(resume)
                    if resume.continuation_id == continuation.id
                        && resume.work_item_id == continuation.suspended_work_item_id
                        && resume.active_work_item_id == continuation.active_work_item_id
            )),
            "completion continuation requires a matching canonical resume command"
        );
    }
    Ok(())
}

pub(super) fn apply_agent_state_mutation_tx(
    tx: &Transaction<'_>,
    mutation: Option<&AgentStateMutation>,
) -> Result<bool> {
    let Some(mutation) = mutation else {
        return Ok(false);
    };
    let durable = db::context_inputs::ContextDurableRead::new(tx, &mutation.record.id);
    if let Some(mut stored) = durable.owned_control_state()? {
        // Queue membership is committed by the Queue command.
        stored.pending = mutation.record.pending;
        if stored == *mutation.record {
            return Ok(false);
        }
    }
    upsert_agent_state_tx(tx, mutation.record.as_ref())?;
    Ok(true)
}

/// Compose a repository-owned WorkItem update without creating new execution authority.
pub(in crate::runtime_db) fn validate_work_item_mutation_tx(
    tx: &Transaction<'_>,
    mutation: &WorkItemMutation,
) -> Result<()> {
    validate_work_item_completion_contract(mutation.record())?;
    match mutation {
        WorkItemMutation::Insert { record }
        | WorkItemMutation::InsertForOperator { record, .. } => {
            if record.revision != 1 {
                return Err(anyhow!(
                    "work item {} insert requires revision 1",
                    record.id
                ));
            }
            let existing = tx
                .query_row(
                    "SELECT payload_json FROM work_items WHERE work_item_id = ?1",
                    [&record.id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            if let Some(payload) = existing {
                if payload != serde_json::to_string(record)? {
                    insert_new_work_item_tx(tx, record)?;
                }
            }
        }
        WorkItemMutation::Update {
            record,
            expected_revision,
        } => {
            let existing = tx
                .query_row(
                    "SELECT revision, payload_json FROM work_items WHERE work_item_id = ?1",
                    [&record.id],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
                )
                .optional()?;
            let Some((actual_revision, payload)) = existing else {
                update_expected_work_item_tx(tx, record, *expected_revision)?;
                return Ok(());
            };
            let existing_record: WorkItemRecord = serde_json::from_str(&payload)?;
            validate_work_item_state_transition(&existing_record, record)?;
            let actual_revision = u64::try_from(actual_revision)?;
            if actual_revision != *expected_revision
                && !(actual_revision == record.revision
                    && payload == serde_json::to_string(record)?)
            {
                update_expected_work_item_tx(tx, record, *expected_revision)?;
            }
        }
    }
    Ok(())
}

fn validate_work_item_completion_contract(record: &WorkItemRecord) -> Result<()> {
    match record.state {
        WorkItemState::Open => {
            anyhow::ensure!(
                record.completion_intent.is_none() && record.result_brief_id.is_none(),
                "open work item {} cannot carry completion binding",
                record.id
            );
        }
        WorkItemState::Completing => {
            let intent = record.completion_intent.as_ref().ok_or_else(|| {
                anyhow!(
                    "completing work item {} requires completion intent",
                    record.id
                )
            })?;
            anyhow::ensure!(
                intent.work_item_id == record.id
                    && matches!(
                        intent.report_state,
                        crate::types::CompletionReportState::Pending
                            | crate::types::CompletionReportState::Missing
                    )
                    && intent.result_brief_id.is_none()
                    && record.result_brief_id.is_none(),
                "completing work item {} has invalid completion intent",
                record.id
            );
        }
        WorkItemState::Completed => {
            let intent = record.completion_intent.as_ref().ok_or_else(|| {
                anyhow!(
                    "completed work item {} requires completion intent",
                    record.id
                )
            })?;
            let result_brief_id = record
                .result_brief_id
                .as_deref()
                .filter(|brief_id| !brief_id.trim().is_empty())
                .ok_or_else(|| {
                    anyhow!("completed work item {} requires result brief", record.id)
                })?;
            anyhow::ensure!(
                intent.work_item_id == record.id
                    && intent.report_state == crate::types::CompletionReportState::Bound
                    && intent.result_brief_id.as_deref() == Some(result_brief_id),
                "completed work item {} has inconsistent completion binding",
                record.id
            );
        }
    }
    Ok(())
}

fn validate_work_item_state_transition(
    existing: &WorkItemRecord,
    incoming: &WorkItemRecord,
) -> Result<()> {
    let allowed = matches!(
        (&existing.state, &incoming.state),
        (
            WorkItemState::Open,
            WorkItemState::Open | WorkItemState::Completing | WorkItemState::Completed
        ) | (
            WorkItemState::Completing,
            WorkItemState::Completing | WorkItemState::Completed
        ) | (WorkItemState::Completed, WorkItemState::Completed)
    );
    anyhow::ensure!(
        allowed,
        "invalid work item lifecycle transition {:?} -> {:?} for {}",
        existing.state,
        incoming.state,
        incoming.id
    );
    Ok(())
}

pub(in crate::runtime_db) fn apply_work_item_mutation_tx(
    tx: &Transaction<'_>,
    mutation: &WorkItemMutation,
) -> Result<bool> {
    match mutation {
        WorkItemMutation::Insert { record }
        | WorkItemMutation::InsertForOperator { record, .. } => {
            let existing = tx
                .query_row(
                    "SELECT payload_json FROM work_items WHERE work_item_id = ?1",
                    [&record.id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            if existing.as_deref() == Some(serde_json::to_string(record)?.as_str()) {
                Ok(false)
            } else {
                let inserted = insert_new_work_item_tx(tx, record)?;
                if inserted {
                    if let WorkItemMutation::InsertForOperator { principal_id, .. } = mutation {
                        db::notifications::record_work_owner(tx, &record.id, principal_id)?;
                    }
                }
                Ok(inserted)
            }
        }
        WorkItemMutation::Update {
            record,
            expected_revision,
        } => update_expected_work_item_tx(tx, record, *expected_revision),
    }
}
