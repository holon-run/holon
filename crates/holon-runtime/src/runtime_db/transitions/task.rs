use super::queue::validate_queue_mutation_tx;
use super::*;
use crate::runtime_db as db;

impl RuntimeTransitionRepository<'_> {
    #[cfg(test)]
    pub fn commit_task(&self, command: &TaskTransitionCommand) -> Result<TransitionCommit> {
        self.commit_task_internal(command, &ExecutionProtocolTransition::default(), false)
    }

    #[cfg(test)]
    pub fn commit_task_with_execution_protocol(
        &self,
        command: &TaskTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
    ) -> Result<TransitionCommit> {
        self.commit_task_internal(command, execution_protocol, true)
    }

    #[cfg(test)]
    fn commit_task_internal(
        &self,
        command: &TaskTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
    ) -> Result<TransitionCommit> {
        self.db.transaction(|tx| {
            self.commit_task_tx(
                tx,
                command,
                execution_protocol,
                synchronize_execution_protocol,
            )
        })
    }

    #[cfg(test)]
    pub(in crate::runtime_db) fn commit_task_tx(
        &self,
        tx: &Transaction<'_>,
        command: &TaskTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
    ) -> Result<TransitionCommit> {
        self.commit_task_metadata_tx(
            tx,
            command,
            execution_protocol,
            synchronize_execution_protocol,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .map(|(value, _)| value)
    }

    pub(in crate::runtime_db) fn commit_task_at_with_task_results_tx(
        &self,
        tx: &Transaction<'_>,
        command: &TaskTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
        prepared_at: chrono::DateTime<Utc>,
        deletion_id: Option<&str>,
        prepared_task_results: Option<
            db::task_result_settlement::PreparedTaskResultMutation<'_, '_>,
        >,
        original_task_cleanup: Option<
            &db::task_snapshot::OriginalTaskResultCleanupProof<'_, '_, '_>,
        >,
        original_stop: Option<&db::task_stop::TaskStopWriteProof<'_, '_>>,
        original_child: Option<OriginalChildTaskWriteProof<'_, '_, '_, '_>>,
    ) -> Result<(
        TransitionCommit,
        Option<db::input_mutation_receipts::InputTaskDeletionResult>,
    )> {
        anyhow::ensure!(
            command.agent_deletion.is_some() == deletion_id.is_some(),
            "prepared Task deletion metadata is incomplete"
        );
        self.commit_task_metadata_tx(
            tx,
            command,
            execution_protocol,
            synchronize_execution_protocol,
            Some(prepared_at),
            deletion_id,
            prepared_task_results,
            original_task_cleanup,
            original_stop,
            original_child,
        )
    }

    fn commit_task_metadata_tx(
        &self,
        tx: &Transaction<'_>,
        command: &TaskTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        synchronize_execution_protocol: bool,
        prepared_at: Option<chrono::DateTime<Utc>>,
        deletion_id: Option<&str>,
        prepared_task_results: Option<
            db::task_result_settlement::PreparedTaskResultMutation<'_, '_>,
        >,
        original_task_cleanup: Option<
            &db::task_snapshot::OriginalTaskResultCleanupProof<'_, '_, '_>,
        >,
        original_stop: Option<&db::task_stop::TaskStopWriteProof<'_, '_>>,
        original_child: Option<OriginalChildTaskWriteProof<'_, '_, '_, '_>>,
    ) -> Result<(
        TransitionCommit,
        Option<db::input_mutation_receipts::InputTaskDeletionResult>,
    )> {
        anyhow::ensure!(
            command.task.agent_id == command.agent_id,
            "task owner does not match transition partition"
        );
        let owner = tx
            .query_row(
                "SELECT payload_json FROM agent_identities WHERE agent_id = ?1",
                [&command.agent_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
            .map(|payload| db::repositories::decode_agent_identity_payload(&payload))
            .transpose()?;
        // Runtime monitors can outlive unload and deletion. Fence every
        // task write, including replay, before any result/queue side effect.
        if let Some(proof) = &original_child {
            proof.validate_transaction(tx)?;
        }
        if let Some(proof) = original_task_cleanup {
            proof.validate_task_transition_tx(tx, command)?;
        }
        let original_terminal_cleanup = self.cleanup_input.is_some()
            && self.input_scope.as_ref().is_some_and(|scope| {
                scope.agent_id == command.agent_id
                    && scope.identity_incarnation == command.expected_owner_incarnation
            })
            && command.queue_entry.is_none()
            && command.task_result_settlement.is_none()
            && db::repositories::is_terminal_task_status(&command.task.status)
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM tasks WHERE task_id=?1 AND owner_agent_id=?2)",
                params![command.task.id, command.agent_id],
                |row| row.get::<_, bool>(0),
            )?;
        anyhow::ensure!(
            owner.is_some_and(|owner| {
                owner.incarnation == command.expected_owner_incarnation
                    && (owner.status == crate::types::AgentRegistryStatus::Active
                        || (owner.status == crate::types::AgentRegistryStatus::Deleting
                            && (original_task_cleanup.is_some()
                                || original_terminal_cleanup
                                || (self.cleanup_input.is_some() && original_child.is_some()))))
            }),
            "task owner incarnation fence rejected for agent {} (expected {})",
            command.agent_id,
            command.expected_owner_incarnation
        );
        self.validate_input_scope_tx(tx, &command.agent_id)?;
        for record in &command.message_evidence {
            self.validate_cleanup_input_key_tx(
                tx,
                crate::runtime::resident_input_evidence::InputEvidenceFamily::Message,
                &record.id,
            )?;
        }

        let interrupted_stop = original_stop
            .map(|proof| proof.interrupted_child_cancellation(tx, &command.task))
            .transpose()?
            .unwrap_or(false);
        if !interrupted_stop {
            validate_task_tx(tx, &command.task)?;
        }
        // Linearize success/failure publication with the target's deletion
        // fence. The caller recomputes cancellation if deletion won.
        if command.queue_entry.is_some() {
            db::agent_message_delivery::validate_message_wait_terminal_tx(tx, &command.task)?;
        }
        if command.queue_entry.is_some()
            && command.task.status != crate::types::TaskStatus::Cancelled
        {
            if let Some(target) = command.task.target() {
                if db::repositories::task_target_is_deleted(tx, &target)? {
                    let terminal: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM tasks WHERE task_id = ?1
                             AND status IN ('completed','failed','cancelled','interrupted'))",
                        [&command.task.id],
                        |row| row.get(0),
                    )?;
                    if !terminal {
                        return Err(db::repositories::TaskTargetDeleted.into());
                    }
                }
            }
        }
        if let Some(queue_entry) = command.queue_entry.as_ref() {
            validate_queue_mutation_tx(tx, &QueueMutation::Upsert(queue_entry.clone()))?;
        }
        for work_item in &command.work_items {
            validate_work_item_mutation_tx(tx, work_item)?;
        }
        for expected in &command.expected_wait_conditions {
            validate_wait_condition_expectation_tx(tx, expected)?;
        }
        for condition in &command.wait_conditions {
            validate_wait_condition_tx(tx, condition)?;
        }
        validate_agent_state_mutation_tx(tx, command.agent_state.as_ref())?;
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
        let mut trigger_wait_and_enqueue = if let Some(queue_entry) = command.queue_entry.as_ref() {
            let [message] = command.message_evidence.as_slice() else {
                bail!(
                            "TaskResult TriggerWaitAndEnqueue requires exactly one message for queue entry {}",
                            queue_entry.message_id
                        );
            };
            Some(match prepared_at {
                Some(at) => trigger_wait_and_enqueue_scoped_at_tx(
                    tx,
                    &mut writer,
                    message,
                    queue_entry,
                    at,
                )?,
                None => trigger_wait_and_enqueue_scoped_tx(tx, &mut writer, message, queue_entry)?,
            })
        } else {
            None
        };
        let task_existed: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE task_id=?1)",
            [&command.task.id],
            |row| row.get(0),
        )?;
        let task_applied = if interrupted_stop {
            db::repositories::upsert_interrupted_child_task_stop_tx(
                tx,
                original_stop.expect("validated original Stop"),
                &command.task,
            )?
        } else if let Some(OriginalChildTaskWriteProof::Binding(proof)) = &original_child {
            db::repositories::update_original_child_monitor_binding_tx(tx, proof, &command.task)?
        } else if let Some(OriginalChildTaskWriteProof::Running(proof)) = &original_child {
            db::repositories::update_original_child_running_tx(tx, proof, &command.task)?
        } else {
            upsert_task_tx(tx, &command.task)?
        };
        // A terminal delivery must roll back if its task-row write lost the LWW fence.
        if command.task_result_settlement.is_some() {
            let durable_task = tx
                .query_row(
                    "SELECT payload_json FROM tasks WHERE task_id = ?1",
                    [&command.task.id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
                .map(|payload| crate::runtime_db::repositories::decode_task_payload(&payload))
                .transpose()?;
            if !durable_task
                .as_ref()
                .is_some_and(|task| crate::runtime::is_terminal_task_status(&task.status))
            {
                bail!(
                    "terminal task result for task {} rejected: the durable task row stays non-terminal ({:?}); the terminal write was fenced off by the updated_at revision",
                    command.task.id,
                    durable_task.as_ref().map(|task| task.status.clone())
                );
            }
        }
        let mut task_write_keys = BTreeSet::new();
        let task_key = crate::runtime::resident_task::TaskKey::new(
            crate::runtime::resident_task::TaskFamily::Task,
            &command.task.id,
        );
        if task_applied {
            task_write_keys.insert(task_key.clone());
        }
        let task_observation_keys: BTreeSet<_> =
            task_existed.then_some(task_key).into_iter().collect();
        let mut applied = task_applied;
        let mut agent_identities = Vec::new();
        let mut deletion_result = None;
        let mut task_result_wake = None;
        if let Some(request) = command.agent_deletion.as_ref() {
            let (identity, job, created) = match (prepared_at, deletion_id) {
                (Some(at), Some(id)) => {
                    crate::runtime_db::repositories::ensure_agent_deletion_at_tx(
                        tx, request, id, at,
                    )?
                }
                _ => ensure_agent_deletion_tx(tx, request)?,
            };
            agent_identities.push(identity.clone());
            deletion_result = Some(db::input_mutation_receipts::InputTaskDeletionResult {
                identity,
                job,
                created,
            });
            applied |= created;
        }
        if let Some(prepared) = prepared_task_results {
            anyhow::ensure!(
                command.task_result_settlement.is_some(),
                "Task omitted frozen Result intent"
            );
            let ack = match original_task_cleanup {
                Some(proof) => prepared.execute_original_task_cleanup(proof)?,
                None => prepared.execute()?,
            };
            use db::task_result_settlement::TaskResultWriteOutcome;
            let TaskResultWriteOutcome::Changed(changed) = ack.outcome else {
                bail!("Task pending Result returned a different operation")
            };
            applied |= changed;
            if changed {
                if let Some(result_identity) = ack.actual_result_ids.iter().next() {
                    task_result_wake = tx
                        .query_row(
                            "SELECT payload_json FROM task_result_settlements WHERE result_identity=?1",
                            [result_identity],
                            |row| row.get::<_, String>(0),
                        )
                        .ok()
                        .and_then(|pending| serde_json::from_str(&pending).ok());
                }
            }
            task_write_keys.extend(ack.actual_result_ids.into_iter().map(|id| {
                crate::runtime::resident_task::TaskKey::new(
                    crate::runtime::resident_task::TaskFamily::ResultSettlement,
                    id,
                )
            }));
        } else if let Some(settlement) = command.task_result_settlement.as_ref() {
            applied |=
                crate::runtime_db::task_result_settlement::upsert_pending_tx(tx, settlement)?;
        }
        if let Some(settlement) = command.task_result_settlement.as_ref() {
            task_result_wake = Some(settlement.clone());
        }
        if let Some(result) = trigger_wait_and_enqueue.as_ref() {
            applied |= result.applied();
        }
        let mut work_items = Vec::new();
        for work_item in &command.work_items {
            let work_item_applied = apply_work_item_mutation_tx(tx, work_item)?;
            applied |= work_item_applied;
            if work_item_applied {
                work_items.push(work_item.record().clone());
            }
        }
        let mut wait_condition_writes = trigger_wait_and_enqueue
            .as_mut()
            .map(TriggerWaitAndEnqueueResult::take_wait_writes)
            .unwrap_or_default();
        for condition in &command.wait_conditions {
            let writes = upsert_wait_condition_with_writes_tx(tx, condition)?;
            applied |= !writes.wait_ids.is_empty();
            wait_condition_writes.extend(writes)?;
        }
        let agent_state_applied = apply_agent_state_mutation_tx(tx, command.agent_state.as_ref())?;
        applied |= agent_state_applied;
        let mut message_index_changes = Vec::new();
        if let Some(result) = trigger_wait_and_enqueue.as_ref() {
            if result.message_inserted {
                message_index_changes.push(RuntimeIndexChange::for_message(&result.message));
            }
            let _ = &result.outcome;
        } else {
            for message in &command.message_evidence {
                let (message, inserted) = writer.append_message(tx, message)?;
                if inserted {
                    applied = true;
                    message_index_changes.push(RuntimeIndexChange::for_message(&message));
                }
            }
        }
        applied |= command.commit_on_idempotent;
        applied |= execution_protocol
            .as_ref()
            .is_some_and(|prepared| prepared.has_writes());
        if !applied {
            return Ok((
                TransitionCommit {
                    effects: Box::new(PostCommitEffects {
                        task_write_keys,
                        task_observation_keys,
                        audit_events: trigger_wait_and_enqueue
                            .as_ref()
                            .map(|result| {
                                result
                                    .audit_events
                                    .iter()
                                    .cloned()
                                    .map(AuditEventAck::new)
                                    .collect::<Result<Vec<_>>>()
                            })
                            .transpose()?
                            .unwrap_or_default(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                deletion_result,
            ));
        }
        if let Some(record) = task_result_wake.as_ref().filter(|record| {
            record.state
                == crate::runtime_db::task_result_settlement::TaskResultSettlementState::PersistedPending
        }) {
            task_result_wake = Some(record.clone());
        } else {
            task_result_wake = None;
        }
        let (execution_protocol, input_evidence_delta) =
            execution_protocol_repository::persist_execution_commands_with_cleanup_input_facts_tx(
                tx,
                execution_protocol,
                self.input_scope.as_ref(),
                self.cleanup_input,
            )?;
        inject_fault(command.fault, TransitionFaultPoint::AfterCanonicalWrites)?;

        let mut index_changes = command.index_changes.clone();
        index_changes.extend(message_index_changes);
        let mut value = finish_transition_with_writer_tx(
            tx,
            &mut writer,
            applied,
            &command.agent_id,
            &command.audit_events,
            &index_changes,
            command.fault,
            PostCommitEffects {
                task_write_keys,
                task_observation_keys,
                agent_state: command.agent_state.clone(),
                agent_identities,
                work_items,
                wait_condition_writes,
                task_result_wake,
                messages: command.message_evidence.clone(),
                execution_protocol,
                input_evidence_delta,
                current_queue_write_ids: command
                    .message_evidence
                    .iter()
                    .map(|message| message.id.clone())
                    .chain(
                        command
                            .queue_entry
                            .iter()
                            .map(|entry| entry.message_id.clone()),
                    )
                    .collect(),
                queued_messages: command
                    .queue_entry
                    .as_ref()
                    .filter(|entry| entry.status == QueueEntryStatus::Queued)
                    .into_iter()
                    .flat_map(|entry| {
                        command
                            .message_evidence
                            .iter()
                            .filter(move |message| message.id == entry.message_id)
                            .cloned()
                    })
                    .collect(),
                tasks: task_applied
                    .then_some(command.task.clone())
                    .into_iter()
                    .collect(),
                notify_scheduler: command.notify_scheduler,
                ..PostCommitEffects::default()
            },
        )?;
        if let Some(result) = trigger_wait_and_enqueue {
            let mut events = AuditEventAck::from_events(result.audit_events)?;
            events.append(&mut value.effects.audit_events);
            value.effects.audit_events = events;
        }
        Ok((value, deletion_result))
    }
}

fn validate_task_tx(tx: &Transaction<'_>, incoming: &TaskRecord) -> Result<()> {
    let existing = tx
        .query_row(
            "SELECT payload_json FROM tasks WHERE task_id = ?1",
            [&incoming.id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<TaskRecord>(&payload))
        .transpose()?;
    if let Some(existing) = existing.as_ref() {
        task_transition(existing, incoming)?;
    }
    Ok(())
}
