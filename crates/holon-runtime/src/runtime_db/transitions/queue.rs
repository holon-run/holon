use super::provider_recovery_budget::charge_provider_recovery_successor_tx;
use super::turn_lifecycle::{
    interrupt_open_tool_executions_for_terminal_turn_scoped_tx,
    validate_terminal_tool_execution_mutations_tx,
};
use super::wait::{admit_wait_task_result_tx, validate_task_expectation_tx};
use super::work_item::validate_completion_execution_commands;
use super::*;
use crate::runtime_db as db;

impl RuntimeTransitionRepository<'_> {
    #[cfg(test)]
    pub fn commit_queue(&self, command: &QueueTransitionCommand) -> Result<TransitionCommit> {
        self.commit_queue_transaction(
            command,
            &ExecutionProtocolTransition::default(),
            None,
            None,
            None,
            &[],
            &[],
            None,
            None,
        )
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn commit_queue_tx(
        &self,
        tx: &Transaction<'_>,
        command: &QueueTransitionCommand,
    ) -> Result<TransitionCommit> {
        self.commit_queue_transaction_full_with_task_results_tx(
            tx,
            command,
            &ExecutionProtocolTransition::default(),
            None,
            None,
            None,
            None,
            &[],
            &[],
            None,
            DeliverySynchronization::Required,
            None,
            None,
            None,
            None,
            None,
            None,
        )
    }

    #[cfg(test)]
    pub fn commit_queue_with_execution_protocol(
        &self,
        command: &QueueTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
    ) -> Result<TransitionCommit> {
        self.commit_queue_transaction(
            command,
            execution_protocol,
            None,
            None,
            None,
            &[],
            &[],
            None,
            None,
        )
    }

    #[cfg(test)]
    pub(crate) fn commit_scheduler_recovery(
        &self,
        command: &QueueTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
    ) -> Result<TransitionCommit> {
        self.commit_scheduler_recovery_with_maintenance(command, execution_protocol, None)
    }

    pub(crate) fn commit_scheduler_recovery_with_maintenance(
        &self,
        command: &QueueTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        maintenance: Option<&crate::runtime_db::OfflineInputMaintenance<'_>>,
    ) -> Result<TransitionCommit> {
        anyhow::ensure!(
            self.input_scope.is_none(),
            "offline recovery cannot borrow a resident scoped facade"
        );
        self.db.transaction(|tx| {
            // Derive the original reducer footprint before any canonical writes.
            let prepared = execution_protocol_repository::validate_execution_commands_tx(
                tx,
                &command.agent_id,
                execution_protocol.bootstrap.as_ref(),
                &execution_protocol.commands,
                &[],
                &[],
                &[],
            )?;
            use crate::runtime::resident_input_evidence::{
                InputEvidenceFamily as Family, InputEvidenceKey as Key,
            };
            let mut keys = prepared
                .as_ref()
                .map(|x| x.input_keys())
                .unwrap_or_default();
            let message_id = match &command.mutation {
                QueueMutation::Consume(record)
                | QueueMutation::Upsert(record)
                | QueueMutation::SettleWithProviderRecovery { record, .. }
                | QueueMutation::CompareAndSet { record, .. }
                | QueueMutation::ParkProviderDispatch { record, .. }
                | QueueMutation::ConsumeSettledTaskResultRecovery { record, .. } => {
                    &record.message_id
                }
            };
            keys.push(Key::new(Family::Message, message_id));
            let input = db::input_evidence_snapshot::maintenance::prepare_offline_input_repair_tx(
                tx,
                self.db,
                &command.agent_id,
                &keys,
                &execution_protocol.commands,
                maintenance,
            )?;
            let commit = self.commit_queue_transaction_full_tx(
                tx,
                command,
                execution_protocol,
                None,
                None,
                None,
                None,
                &[],
                &[],
                None,
                DeliverySynchronization::IfAvailable {
                    timer_wakes_available: db::current_schema_version(tx)? >= 62,
                },
                None,
                None,
            )?;
            input.finish_tx(tx)?;
            Ok(commit)
        })
    }

    #[cfg(test)]
    pub fn commit_queue_terminal(
        &self,
        command: &QueueTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        completion: Option<&CompletionTransition>,
        terminal_tool_executions: &[ToolExecutionRecord],
        task_result_settlement: Option<
            &crate::runtime_db::task_result_settlement::TaskResultActivationSettlement,
        >,
    ) -> Result<TransitionCommit> {
        self.commit_queue_transaction(
            command,
            execution_protocol,
            None,
            None,
            completion,
            terminal_tool_executions,
            &[],
            None,
            task_result_settlement,
        )
    }

    #[cfg(test)]
    pub fn commit_queue_terminal_with_wait(
        &self,
        command: &QueueTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        wait_registration: &WaitTransitionCommand,
        task_expectation: Option<&TaskExpectation>,
        terminal_tool_executions: &[ToolExecutionRecord],
        task_result_settlement: Option<
            &crate::runtime_db::task_result_settlement::TaskResultActivationSettlement,
        >,
    ) -> Result<TransitionCommit> {
        self.commit_queue_transaction_full(
            command,
            execution_protocol,
            None,
            task_expectation,
            None,
            Some(wait_registration),
            terminal_tool_executions,
            &[],
            None,
            DeliverySynchronization::Required,
            wait_registration.timer_wake.as_ref(),
            task_result_settlement,
        )
    }

    #[cfg(test)]
    pub fn commit_supervised_invocation_admission(
        &self,
        command: &QueueTransitionCommand,
        parent_task: &TaskRecord,
        child_incarnation: u64,
    ) -> Result<TransitionCommit> {
        self.db.transaction(|tx| {
            let Some(task) = supervised_invocation::prepare_admission_tx(
                tx,
                command,
                parent_task,
                child_incarnation,
            )?
            else {
                return Ok(TransitionCommit::default());
            };
            upsert_task_tx(tx, &task)?;
            self.commit_queue_transaction_full_tx(
                tx,
                command,
                &ExecutionProtocolTransition::default(),
                None,
                None,
                None,
                None,
                &[],
                &[],
                None,
                DeliverySynchronization::Required,
                None,
                None,
            )
        })
    }

    #[cfg(test)]
    pub fn commit_queue_with_completion(
        &self,
        command: &QueueTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        completion: &CompletionTransition,
    ) -> Result<TransitionCommit> {
        self.commit_queue_transaction(
            command,
            execution_protocol,
            None,
            None,
            Some(completion),
            &[],
            &[],
            None,
            None,
        )
    }

    #[cfg(test)]
    pub fn commit_delivery_admission(
        &self,
        command: &QueueTransitionCommand,
        delivery: &AgentMessageDeliveryRecord,
    ) -> Result<TransitionCommit> {
        let ledger = crate::runtime::input_evidence_budget::InputEvidenceBudgetLedger::new(
            crate::config::StateMemoryLimits::default(),
        )?;
        let request = db::task_snapshot::TaskDomainLoadRequest {
            recovery_at: None,
            query: Default::default(),
            capture: crate::runtime::resident_task::TaskCaptureRequest::current(),
            byte_limit: 64 * 1024 * 1024,
            record_limit: 65_536,
        };
        let owner_scope = delivery
            .caller
            .caller_agent_id
            .as_deref()
            .map(|owner| self.db.agent_identities().latest(owner))
            .transpose()?
            .flatten()
            .map(|identity| InputEvidenceScope {
                agent_id: identity.agent_id,
                identity_incarnation: identity.incarnation,
            });
        self.db.transaction(|tx| {
            self.commit_queue_transaction_full_with_task_results_tx(
                tx,
                command,
                &ExecutionProtocolTransition::default(),
                None,
                None,
                None,
                None,
                &[],
                &[],
                Some(delivery),
                DeliverySynchronization::Required,
                None,
                None,
                None,
                Some(db::agent_message_delivery::MessageWaitTaskWriteBudget {
                    owner_scope: owner_scope.clone(),
                    request: &request,
                    ledger: &ledger,
                    memory: None,
                }),
                None,
                None,
            )
        })
    }

    #[cfg(test)]
    fn commit_queue_transaction(
        &self,
        command: &QueueTransitionCommand,
        execution_protocol: &ExecutionProtocolTransition,
        wait_transition: Option<&QueueWaitTransition>,
        task_expectation: Option<&TaskExpectation>,
        completion: Option<&CompletionTransition>,
        terminal_tool_executions: &[ToolExecutionRecord],
        extra_wait_conditions: &[crate::types::WaitConditionRecord],
        timer_wake_claim: Option<&TimerWakeClaim>,
        task_result_settlement: Option<
            &crate::runtime_db::task_result_settlement::TaskResultActivationSettlement,
        >,
    ) -> Result<TransitionCommit> {
        self.commit_queue_transaction_with_delivery(
            command,
            execution_protocol,
            wait_transition,
            task_expectation,
            completion,
            terminal_tool_executions,
            extra_wait_conditions,
            None,
            DeliverySynchronization::Required,
            timer_wake_claim,
            task_result_settlement,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn commit_queue_transaction_with_delivery(
        &self,
        command: &QueueTransitionCommand,
        execution_protocol_transition: &ExecutionProtocolTransition,
        wait_transition: Option<&QueueWaitTransition>,
        task_expectation: Option<&TaskExpectation>,
        completion: Option<&CompletionTransition>,
        terminal_tool_executions: &[ToolExecutionRecord],
        extra_wait_conditions: &[crate::types::WaitConditionRecord],
        delivery: Option<&AgentMessageDeliveryRecord>,
        delivery_synchronization: DeliverySynchronization,
        timer_wake_claim: Option<&TimerWakeClaim>,
        task_result_settlement: Option<
            &crate::runtime_db::task_result_settlement::TaskResultActivationSettlement,
        >,
    ) -> Result<TransitionCommit> {
        self.commit_queue_transaction_full(
            command,
            execution_protocol_transition,
            wait_transition,
            task_expectation,
            completion,
            None,
            terminal_tool_executions,
            extra_wait_conditions,
            delivery,
            delivery_synchronization,
            timer_wake_claim,
            task_result_settlement,
        )
    }

    #[cfg(test)]
    pub(super) fn commit_queue_transaction_full(
        &self,
        command: &QueueTransitionCommand,
        execution_protocol_transition: &ExecutionProtocolTransition,
        wait_transition: Option<&QueueWaitTransition>,
        task_expectation: Option<&TaskExpectation>,
        completion: Option<&CompletionTransition>,
        wait_registration: Option<&WaitTransitionCommand>,
        terminal_tool_executions: &[ToolExecutionRecord],
        extra_wait_conditions: &[crate::types::WaitConditionRecord],
        delivery: Option<&AgentMessageDeliveryRecord>,
        delivery_synchronization: DeliverySynchronization,
        timer_wake_claim: Option<&TimerWakeClaim>,
        task_result_settlement: Option<
            &crate::runtime_db::task_result_settlement::TaskResultActivationSettlement,
        >,
    ) -> Result<TransitionCommit> {
        self.db.transaction(|tx| {
            self.commit_queue_transaction_full_tx(
                tx,
                command,
                execution_protocol_transition,
                wait_transition,
                task_expectation,
                completion,
                wait_registration,
                terminal_tool_executions,
                extra_wait_conditions,
                delivery,
                delivery_synchronization,
                timer_wake_claim,
                task_result_settlement,
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_queue_transaction_full_tx(
        &self,
        tx: &Transaction<'_>,
        command: &QueueTransitionCommand,
        execution_protocol_transition: &ExecutionProtocolTransition,
        wait_transition: Option<&QueueWaitTransition>,
        task_expectation: Option<&TaskExpectation>,
        completion: Option<&CompletionTransition>,
        wait_registration: Option<&WaitTransitionCommand>,
        terminal_tool_executions: &[ToolExecutionRecord],
        extra_wait_conditions: &[crate::types::WaitConditionRecord],
        delivery: Option<&AgentMessageDeliveryRecord>,
        delivery_synchronization: DeliverySynchronization,
        timer_wake_claim: Option<&TimerWakeClaim>,
        task_result_settlement: Option<
            &crate::runtime_db::task_result_settlement::TaskResultActivationSettlement,
        >,
    ) -> Result<TransitionCommit> {
        self.commit_queue_transaction_full_with_task_results_tx(
            tx,
            command,
            execution_protocol_transition,
            wait_transition,
            task_expectation,
            completion,
            wait_registration,
            terminal_tool_executions,
            extra_wait_conditions,
            delivery,
            delivery_synchronization,
            timer_wake_claim,
            task_result_settlement,
            None,
            None,
            None,
            None,
        )
    }

    pub(super) fn commit_queue_transaction_full_with_task_results_tx(
        &self,
        tx: &Transaction<'_>,
        command: &QueueTransitionCommand,
        execution_protocol_transition: &ExecutionProtocolTransition,
        wait_transition: Option<&QueueWaitTransition>,
        task_expectation: Option<&TaskExpectation>,
        completion: Option<&CompletionTransition>,
        wait_registration: Option<&WaitTransitionCommand>,
        terminal_tool_executions: &[ToolExecutionRecord],
        extra_wait_conditions: &[crate::types::WaitConditionRecord],
        delivery: Option<&AgentMessageDeliveryRecord>,
        delivery_synchronization: DeliverySynchronization,
        timer_wake_claim: Option<&TimerWakeClaim>,
        task_result_settlement: Option<
            &crate::runtime_db::task_result_settlement::TaskResultActivationSettlement,
        >,
        prepared_task_results: Option<
            db::task_result_settlement::PreparedTaskResultMutation<'_, '_>,
        >,
        mut message_wait_budget: Option<db::agent_message_delivery::MessageWaitTaskWriteBudget<'_>>,
        claim_source: Option<&db::queue_source::PreparedQueueClaimSource>,
        phases: Option<&WriteCallbackPhases>,
    ) -> Result<TransitionCommit> {
        // Validate against the same snapshot used for writes. In a DEFERRED
        // attempt a stale read snapshot cannot upgrade to the write lock.
        let mut read_prefix = WriteCallbackPhase::QueuePreflight.start(phases);
        let mut begin_writes = || {
            drop(read_prefix.take());
            if let Some(phases) = phases {
                phases.mark_write_upgrade();
            }
            WriteCallbackPhase::QueueBusiness.start(phases)
        };
        let _evidence_validation_stage =
            crate::diagnostics::attribution::QUEUE_BUSINESS_EVIDENCE_VALIDATION.start();
        self.validate_input_scope_tx(tx, &command.agent_id)?;
        let validated_turn_trigger = if let Some(turn) = &command.turn_record {
            Some(db::current_run_abort::validate_terminal_with_trigger_fence_tx(tx, turn)?)
        } else {
            None
        };
        if command.operation == QueueOperation::Settle {
            let record = queue_mutation_record(&command.mutation);
            // If `validate_terminal_with_trigger_fence_tx` already proved `fenced == false`
            // for this exact trigger message on the same transaction, `input_aborted_tx`
            // was already evaluated as `false`; skip repeating the lookup.
            let aborted = match validated_turn_trigger {
                Some((Some(trigger_msg_id), false)) if trigger_msg_id == record.message_id => false,
                _ => db::current_run_abort::input_aborted_tx(
                    tx,
                    &command.agent_id,
                    &record.message_id,
                )?,
            };
            if aborted {
                anyhow::ensure!(
                    matches!(
                        &command.mutation,
                        QueueMutation::Upsert(_) | QueueMutation::CompareAndSet { .. }
                    ) && record.status == QueueEntryStatus::Aborted
                        && completion.is_none()
                        && wait_registration.is_none()
                        && wait_transition.is_none()
                        && command.message_evidence.is_empty()
                        && command.brief_evidence.is_empty()
                        && command.transcript_entries.is_empty(),
                    "operator-aborted input cannot commit producer completion or recovery"
                );
            }
        }
        if self.cleanup_input.is_some() {
            for record in &command.message_evidence {
                self.validate_cleanup_input_key_tx(
                    tx,
                    crate::runtime::resident_input_evidence::InputEvidenceFamily::Message,
                    &record.id,
                )?;
            }
            for record in &command.transcript_entries {
                self.validate_cleanup_input_key_tx(
                    tx,
                    crate::runtime::resident_input_evidence::InputEvidenceFamily::Transcript,
                    &record.id,
                )?;
            }
            for record in &command.brief_evidence {
                self.validate_cleanup_input_key_tx(
                    tx,
                    crate::runtime::resident_input_evidence::InputEvidenceFamily::Brief,
                    &record.id,
                )?;
            }
            if let Some(record) = command.turn_record.as_ref() {
                self.validate_cleanup_terminal_input_keys_tx(tx, record)?;
            }
            for record in terminal_tool_executions {
                self.validate_cleanup_input_key_tx(
                    tx,
                    crate::runtime::resident_input_evidence::InputEvidenceFamily::ToolExecution,
                    &record.id,
                )?;
            }
            if let Some(completion) = completion {
                self.validate_cleanup_input_key_tx(
                    tx,
                    crate::runtime::resident_input_evidence::InputEvidenceFamily::ToolExecution,
                    &completion.tool_execution.id,
                )?;
            }
        }
        drop(_evidence_validation_stage);

        let _delivery_sync_stage =
            crate::diagnostics::attribution::QUEUE_BUSINESS_DELIVERY_SYNC.start();
        let synchronize_delivery = match delivery_synchronization {
            DeliverySynchronization::Required => true,
            DeliverySynchronization::IfAvailable { .. } => tx.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM sqlite_master
                    WHERE type = 'table' AND name = 'agent_message_deliveries'
                )",
                [],
                |row| row.get::<_, bool>(0),
            )?,
        };
        let synchronize_timer_wakes = match delivery_synchronization {
            DeliverySynchronization::Required => true,
            DeliverySynchronization::IfAvailable {
                timer_wakes_available,
            } => timer_wakes_available,
        };
        anyhow::ensure!(
            synchronize_timer_wakes || timer_wake_claim.is_none(),
            "timer wake claims require runtime db schema 62 or later"
        );
        let delivery = delivery
            .map(|delivery| prepare_delivery_admission_tx(tx, delivery))
            .transpose()?;
        if let Some(decision @ AgentMessageDeliveryAdmissionDecision::Complete { .. }) =
            delivery.as_ref()
        {
            self.validate_early_exit_queue_candidates_tx(
                tx,
                command,
                terminal_tool_executions,
                completion,
            )?;
            let _business = begin_writes();
            persist_completed_admission_tx(tx, decision)?;
            return Ok(TransitionCommit {
                applied: true,
                effects: Box::new(PostCommitEffects::default()),
                delivery_receipt: Some(decision.receipt()),
            });
        }
        if let Some(AgentMessageDeliveryAdmissionDecision::Queue { record, .. }) = delivery.as_ref()
        {
            validate_delivery_queue_admission(command, record)?;
        }
        let message_wait_write = db::agent_message_delivery::prepare_message_wait_task_write_tx(
            tx,
            delivery.as_ref(),
            message_wait_budget.as_mut(),
        )?;
        validate_queue_operation(command)?;
        validate_queue_mutation_tx(tx, &command.mutation)?;
        if let QueueMutation::ConsumeSettledTaskResultRecovery { source, .. } = &command.mutation {
            // Planning is not authority: owner results, waits and the durable
            // Task generation must still agree in this queue CAS transaction.
            if !db::task_result_settlement::settled_recovery_source_tx(tx, source)? {
                self.validate_early_exit_queue_candidates_tx(
                    tx,
                    command,
                    terminal_tool_executions,
                    completion,
                )?;
                return Ok(TransitionCommit::default());
            }
        }
        let mut scheduling_write_keys = BTreeSet::new();
        // Pausing fences future fires, not incorporation of a committed wake.
        if let Some(timer_wake_claim) = timer_wake_claim {
            let valid = tx.query_row(
                "SELECT EXISTS(
                   SELECT 1 FROM timer_wakes w JOIN timers t ON t.timer_id = w.timer_id
                   WHERE w.timer_id = ?1 AND w.message_id = ?2 AND w.fire_count = ?3
                     AND w.status = 'pending' AND t.status IN ('active', 'paused', 'completed'))",
                params![
                    timer_wake_claim.timer_id,
                    timer_wake_claim.message_id,
                    timer_wake_claim.fire_count as i64
                ],
                |row| row.get::<_, bool>(0),
            )?;
            if !valid {
                self.validate_early_exit_queue_candidates_tx(
                    tx,
                    command,
                    terminal_tool_executions,
                    completion,
                )?;
                return Ok(TransitionCommit::default());
            }
        }
        if let Some(wait_transition) = wait_transition {
            validate_wait_condition_expectation_tx(tx, &wait_transition.expected)?;
            validate_wait_condition_tx(tx, &wait_transition.record)?;
            if let Some(work_item) = wait_transition.work_item.as_ref() {
                validate_work_item_mutation_tx(tx, work_item)?;
            }
        }
        for condition in extra_wait_conditions {
            validate_wait_condition_tx(tx, condition)?;
        }
        if let Some(task_expectation) = task_expectation {
            validate_task_expectation_tx(tx, task_expectation)?;
        }
        if let Some(wait_registration) = wait_registration {
            for work_item in &wait_registration.work_items {
                validate_work_item_mutation_tx(tx, work_item)?;
            }
            for condition in &wait_registration.wait_conditions {
                validate_wait_condition_tx(tx, condition)?;
            }
            for expected in &wait_registration.expected_wait_conditions {
                validate_wait_condition_expectation_tx(tx, expected)?;
            }
        }
        if let Some(completion) = completion {
            validate_completion_transition_tx(tx, &command.agent_id, completion)?;
            if completion.requires_execution_continuation {
                validate_completion_execution_commands(
                    completion,
                    &execution_protocol_transition.commands,
                )?;
            }
            for work_item in &completion.work_items {
                validate_work_item_mutation_tx(tx, work_item)?;
            }
            for condition in &completion.wait_conditions {
                validate_wait_condition_tx(tx, condition)?;
            }
            for continuation in &completion.continuations {
                validate_work_item_continuation_tx(
                    tx,
                    continuation,
                    &completion.continuation_expectations,
                )?;
            }
        }
        validate_terminal_tool_execution_mutations_tx(
            tx,
            &command.agent_id,
            terminal_tool_executions,
        )?;
        let queue_record = queue_mutation_record(&command.mutation);
        let pending_timer_wake: Option<String> = if synchronize_timer_wakes {
            tx.query_row(
                "SELECT w.timer_id FROM timer_wakes w
                 JOIN timers t ON t.timer_id = w.timer_id
                 WHERE w.message_id = ?1 AND t.agent_id = ?2 AND w.status = 'pending'",
                params![queue_record.message_id, command.agent_id],
                |row| row.get(0),
            )
            .optional()?
        } else {
            None
        };
        if synchronize_delivery
            && delivery_by_message_id_tx(tx, &queue_record.message_id)?.is_some_and(|delivery| {
                !matches!(
                    delivery.state,
                    AgentMessageDeliveryState::Queued | AgentMessageDeliveryState::Dispatched
                )
            })
        {
            self.validate_early_exit_queue_candidates_tx(
                tx,
                command,
                terminal_tool_executions,
                completion,
            )?;
            return Ok(TransitionCommit::default());
        }
        if let QueueMutation::Consume(record) = &command.mutation {
            anyhow::ensure!(
                !db::current_run_abort::input_aborted_tx(tx, &record.agent_id, &record.message_id,)?,
                "operator-aborted input cannot be claimed"
            );
            let include_interrupted = match command.operation {
                QueueOperation::Claim => true,
                QueueOperation::Interject => false,
                QueueOperation::Admit
                | QueueOperation::Discard
                | QueueOperation::Requeue
                | QueueOperation::Settle
                | QueueOperation::RepairDrop => {
                    unreachable!("queue operation validation rejects this combination")
                }
            };
            if !crate::runtime_db::repositories::queue_entry_is_claimable_tx(
                tx,
                record,
                include_interrupted,
            )? {
                self.validate_early_exit_queue_candidates_tx(
                    tx,
                    command,
                    terminal_tool_executions,
                    completion,
                )?;
                return Ok(TransitionCommit::default());
            }
        }
        drop(_delivery_sync_stage);
        let _claimable_stage = crate::diagnostics::attribution::QUEUE_BUSINESS_CLAIMABLE.start();
        validate_agent_state_mutation_tx(tx, command.agent_state.as_ref())?;
        validate_scheduler_claim_work_item_tx(
            tx,
            &command.agent_id,
            command.operation,
            command.scheduler_claim_work_item.as_ref(),
        )?;
        drop(_claimable_stage);
        let execution_work_items = if let Some(wait_registration) = wait_registration {
            wait_registration.work_items.as_slice()
        } else if let Some(work_item) =
            wait_transition.and_then(|transition| transition.work_item.as_ref())
        {
            std::slice::from_ref(work_item)
        } else {
            completion
                .map(|completion| completion.work_items.as_slice())
                .unwrap_or_default()
        };
        let execution_wait_conditions = if let Some(wait_registration) = wait_registration {
            wait_registration.wait_conditions.as_slice()
        } else if let Some(wait_transition) = wait_transition {
            std::slice::from_ref(&wait_transition.record)
        } else {
            completion
                .map(|completion| completion.wait_conditions.as_slice())
                .unwrap_or_default()
        };
        let mut merged_wait_conditions: Vec<crate::types::WaitConditionRecord>;
        let execution_wait_conditions: &[crate::types::WaitConditionRecord] =
            if extra_wait_conditions.is_empty() {
                execution_wait_conditions
            } else {
                merged_wait_conditions = Vec::with_capacity(
                    execution_wait_conditions.len() + extra_wait_conditions.len(),
                );
                merged_wait_conditions.extend_from_slice(execution_wait_conditions);
                merged_wait_conditions.extend_from_slice(extra_wait_conditions);
                &merged_wait_conditions
            };
        let execution_continuations = completion
            .map(|completion| completion.continuations.as_slice())
            .unwrap_or_default();
        // Every WorkItem mutation must advance its execution registration in this
        // transaction; only wait registration may derive a missing partition.
        let mut advance_only_mutations: Vec<WorkItemMutation> = Vec::new();
        if let Some(work_item) =
            wait_transition.and_then(|transition| transition.work_item.as_ref())
        {
            advance_only_mutations.push(work_item.clone());
        }
        if let Some(completion) = completion {
            advance_only_mutations.extend(completion.work_items.iter().cloned());
        }
        let _protocol_sync_stage =
            crate::diagnostics::attribution::QUEUE_BUSINESS_PROTOCOL_SYNC.start();
        let advance_synchronized = if advance_only_mutations.is_empty() {
            execution_protocol_transition.clone()
        } else {
            execution_protocol_repository::synchronize_work_item_revisions_opt(
                tx,
                &command.agent_id,
                execution_protocol_transition,
                &advance_only_mutations,
                false,
            )?
        };
        let synchronized_execution_protocol = if let Some(registration) = wait_registration {
            execution_protocol_repository::synchronize_work_item_revisions_tx(
                tx,
                &command.agent_id,
                &advance_synchronized,
                &registration.work_items,
            )?
        } else {
            advance_synchronized
        };
        let execution_protocol_transition = &synchronized_execution_protocol;
        drop(_protocol_sync_stage);
        let _validate_commands_stage =
            crate::diagnostics::attribution::QUEUE_BUSINESS_VALIDATE_COMMANDS.start();
        let execution_protocol = execution_protocol_repository::validate_execution_commands_tx(
            tx,
            &command.agent_id,
            execution_protocol_transition.bootstrap.as_ref(),
            &execution_protocol_transition.commands,
            execution_work_items,
            execution_wait_conditions,
            execution_continuations,
        )?;
        if command.operation == QueueOperation::Claim {
            execution_protocol_repository::validate_model_queue_claim_tx(
                tx,
                &command.agent_id,
                &queue_record.message_id,
                execution_protocol.as_ref(),
                execution_work_items,
            )?;
        }
        drop(_validate_commands_stage);
        inject_fault(command.fault, TransitionFaultPoint::AfterValidation)?;
        // Reject an exhausted chain before any target queue or wait writes.
        let mut message_chain = None;
        if let Some(AgentMessageDeliveryAdmissionDecision::Queue {
            record,
            replace_existing,
        }) = delivery.as_ref()
        {
            message_chain = record.message_chain_id.as_deref();
            let exhausted = message_chain
                .map(|chain_id| db::agent_message_delivery::exhausted_chain_limit_tx(tx, chain_id))
                .transpose()?
                .flatten();
            if let (Some(chain_id), Some(max_deliveries)) = (message_chain, exhausted) {
                self.validate_early_exit_queue_candidates_tx(
                    tx,
                    command,
                    terminal_tool_executions,
                    completion,
                )?;
                let _business = begin_writes();
                let receipt = db::agent_message_delivery::record_chain_budget_rejection_tx(
                    tx,
                    record,
                    *replace_existing,
                    chain_id,
                    max_deliveries,
                )?;
                let audit = AuditEvent::legacy(
                    "agent_message_chain_budget_exhausted",
                    serde_json::json!({
                        "agent_id": command.agent_id,
                        "delivery_id": receipt.delivery_id,
                        "chain_id": chain_id,
                        "max_deliveries": max_deliveries,
                        "reason": "message_chain_budget_exhausted",
                    }),
                );
                let (audit, inserted) = append_audit_event_tx(tx, Some(&command.agent_id), &audit)?;
                return Ok(TransitionCommit {
                    applied: true,
                    effects: Box::new(PostCommitEffects {
                        audit_events: if inserted {
                            vec![AuditEventAck::new(audit)?]
                        } else {
                            Vec::new()
                        },
                        ..Default::default()
                    }),
                    delivery_receipt: Some(receipt),
                });
            }
        }
        let _business = begin_writes();
        let mut writer = self.scoped_input_writer(tx);
        let mut trigger_wait_and_enqueue = if command.operation == QueueOperation::Admit
            && !command.message_evidence.is_empty()
        {
            let QueueMutation::Upsert(record) = &command.mutation else {
                unreachable!("queue operation validation requires Admit to use Upsert");
            };
            let [message] = command.message_evidence.as_slice() else {
                bail!(
                    "TriggerWaitAndEnqueue requires exactly one admitted message for queue entry {}",
                    record.message_id
                );
            };
            Some(trigger_wait_and_enqueue_scoped_tx(
                tx,
                &mut writer,
                message,
                record,
            )?)
        } else {
            None
        };
        let mut timer_retirement_audits = Vec::new();
        let mutation_applied = if let Some(result) = trigger_wait_and_enqueue.as_ref() {
            result.applied()
        } else {
            match &command.mutation {
                QueueMutation::Consume(record) => match command.operation {
                    QueueOperation::Claim => try_claim_queued_message_tx(tx, record)?,
                    QueueOperation::Interject => try_interject_queued_message_tx(tx, record)?,
                    QueueOperation::Admit
                    | QueueOperation::Discard
                    | QueueOperation::Requeue
                    | QueueOperation::Settle
                    | QueueOperation::RepairDrop => {
                        unreachable!("queue operation validation rejects this combination")
                    }
                },
                QueueMutation::Upsert(record)
                | QueueMutation::SettleWithProviderRecovery { record, .. } => {
                    db::repositories::upsert_queue_entry_with_audits_tx(
                        tx,
                        record,
                        &mut timer_retirement_audits,
                    )?
                }
                QueueMutation::CompareAndSet { expected, record }
                | QueueMutation::ParkProviderDispatch {
                    expected, record, ..
                }
                | QueueMutation::ConsumeSettledTaskResultRecovery {
                    expected, record, ..
                } => db::repositories::compare_and_set_queue_entry_with_audits_tx(
                    tx,
                    expected,
                    record,
                    &mut timer_retirement_audits,
                )?,
            }
        };
        let suppressed_recovery;
        let command = if let QueueMutation::SettleWithProviderRecovery { record, recovery } =
            &command.mutation
        {
            let turn = command
                .turn_record
                .as_ref()
                .context("provider recovery requires source Turn settlement")?;
            writer.validate_candidate_before_use(
                tx,
                crate::runtime::resident_input_evidence::InputEvidenceFamily::Turn,
                &turn.turn_id,
            )?;
            writer.validate_candidate_before_use(
                tx,
                crate::runtime::resident_input_evidence::InputEvidenceFamily::Message,
                &recovery.id,
            )?;
            if !mutation_applied
                && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM turn_records
                     WHERE turn_id = ?1 AND terminal_kind IS NOT NULL)",
                    [&turn.turn_id],
                    |row| row.get::<_, bool>(0),
                )?
            {
                // Queue status alone is not a settlement receipt: exact task
                // result continuations can start from an already processed row.
                // Only a committed terminal for this Turn fences the retry.
                Self::validate_unapplied_queue_candidates_tx(
                    tx,
                    &mut writer,
                    command,
                    terminal_tool_executions,
                    completion,
                )?;
                return Ok(TransitionCommit::default());
            }
            if let Some(exhausted) =
                charge_provider_recovery_successor_tx(tx, recovery, turn, &record.message_id)?
            {
                let mut settled = command.clone();
                settled.mutation = QueueMutation::Upsert(record.clone());
                settled
                    .message_evidence
                    .retain(|message| message.id != recovery.id);
                settled
                    .audit_events
                    .retain(|event| event.kind != "recovery_enqueued");
                settled.audit_events.push(exhausted);
                if let Some(state) = settled.agent_state.as_mut() {
                    state.record.pending = state.record.pending.saturating_sub(1);
                }
                suppressed_recovery = settled;
                &suppressed_recovery
            } else {
                command
            }
        } else {
            command
        };
        if !matches!(
            &command.mutation,
            QueueMutation::Upsert(_) | QueueMutation::SettleWithProviderRecovery { .. }
        ) && !mutation_applied
        {
            Self::validate_unapplied_queue_candidates_tx(
                tx,
                &mut writer,
                command,
                terminal_tool_executions,
                completion,
            )?;
            return Ok(TransitionCommit {
                effects: Box::new(PostCommitEffects {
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
            });
        }
        if let Some(chain_id) = message_chain {
            let queue_applied = trigger_wait_and_enqueue
                .as_ref()
                .map_or(mutation_applied, |result| result.queue_applied);
            anyhow::ensure!(
                queue_applied,
                "agent message delivery did not apply its queue write"
            );
            db::agent_message_delivery::charge_chain_budget_tx(tx, chain_id)?;
        }
        if let Some(timer_wake_claim) = timer_wake_claim {
            let changed = tx.execute(
                "UPDATE timer_wakes SET status = 'incorporated', updated_at = ?4,
                   incorporated_at = ?4
                 WHERE timer_id = ?1 AND message_id = ?2 AND fire_count = ?3
                   AND status = 'pending'",
                params![
                    timer_wake_claim.timer_id,
                    timer_wake_claim.message_id,
                    timer_wake_claim.fire_count as i64,
                    Utc::now().to_rfc3339(),
                ],
            )?;
            if changed != 1 {
                return Err(anyhow!("timer wake changed during queue claim"));
            }
            scheduling_write_keys.insert(crate::runtime::resident_scheduling::SchedulingKey::wake(
                &timer_wake_claim.timer_id,
                &timer_wake_claim.message_id,
            ));
        }
        if synchronize_delivery {
            advance_delivery_for_queue_transition_tx(tx, command, execution_protocol_transition)?;
        }
        let agent_state_applied = apply_agent_state_mutation_tx(tx, command.agent_state.as_ref())?;
        if command.operation == QueueOperation::Settle && command.turn_record.is_some() {
            inject_fault(
                command.fault,
                TransitionFaultPoint::AfterTerminalAgentStateWrite,
            )?;
        }
        let execution_protocol_applied = execution_protocol
            .as_ref()
            .is_some_and(|prepared| prepared.has_writes());
        let mut wait_condition_writes = trigger_wait_and_enqueue
            .as_mut()
            .map(TriggerWaitAndEnqueueResult::take_wait_writes)
            .unwrap_or_default();
        let wait_transition_applied = if let Some(wait_transition) = wait_transition {
            let writes = upsert_wait_condition_with_writes_tx(tx, &wait_transition.record)?;
            let applied = !writes.wait_ids.is_empty();
            wait_condition_writes.extend(writes)?;
            applied
        } else {
            false
        };
        let mut wait_registration_work_items = Vec::new();
        let wait_registration_applied = if let Some(wait_registration) = wait_registration {
            let mut applied = admit_wait_task_result_tx(
                tx,
                &mut writer,
                wait_registration.task_result_admission.as_ref(),
            )?;
            for work_item in &wait_registration.work_items {
                if apply_work_item_mutation_tx(tx, work_item)? {
                    wait_registration_work_items.push(work_item.record().clone());
                    applied = true;
                }
            }
            for condition in &wait_registration.wait_conditions {
                let writes = upsert_wait_condition_with_writes_tx(tx, condition)?;
                applied |= !writes.wait_ids.is_empty();
                wait_condition_writes.extend(writes)?;
            }
            applied
        } else {
            false
        };
        let mut extra_wait_conditions_applied = false;
        for condition in extra_wait_conditions {
            let writes = upsert_wait_condition_with_writes_tx(tx, condition)?;
            extra_wait_conditions_applied |= !writes.wait_ids.is_empty();
            wait_condition_writes.extend(writes)?;
        }
        let mut wait_work_items = Vec::new();
        let wait_work_item_applied = if let Some(work_item) =
            wait_transition.and_then(|wait_transition| wait_transition.work_item.as_ref())
        {
            let applied = apply_work_item_mutation_tx(tx, work_item)?;
            if applied {
                wait_work_items.push(work_item.record().clone());
            }
            applied
        } else {
            false
        };
        let mut completion_work_items = Vec::new();
        let completion_applied = if let Some(completion) = completion {
            let mut applied = false;
            for work_item in &completion.work_items {
                if apply_work_item_mutation_tx(tx, work_item)? {
                    completion_work_items.push(work_item.record().clone());
                    applied = true;
                }
            }
            for condition in &completion.wait_conditions {
                let writes = upsert_wait_condition_with_writes_tx(tx, condition)?;
                applied |= !writes.wait_ids.is_empty();
                wait_condition_writes.extend(writes)?;
            }
            for continuation in &completion.continuations {
                applied |= upsert_work_item_continuation_tx(tx, continuation)?;
            }
            applied |= writer.upsert_completion_tool_execution(tx, &completion.tool_execution)?;
            applied
        } else {
            false
        };
        let mut terminal_tool_execution_applied = false;
        for tool_execution in terminal_tool_executions {
            writer.insert_tool_evidence(tx, tool_execution)?;
            terminal_tool_execution_applied = true;
        }
        let interrupted_tools = if let Some(turn_record) = command.turn_record.as_ref() {
            interrupt_open_tool_executions_for_terminal_turn_scoped_tx(
                tx,
                &mut writer,
                &command.agent_id,
                turn_record,
            )?
        } else {
            Vec::new()
        };
        terminal_tool_execution_applied |= !interrupted_tools.is_empty();
        let mut applied = mutation_applied
            || agent_state_applied
            || execution_protocol_applied
            || wait_transition_applied
            || wait_registration_applied
            || extra_wait_conditions_applied
            || wait_work_item_applied
            || completion_applied
            || terminal_tool_execution_applied;
        let mut task_write_keys = BTreeSet::new();
        if let Some(prepared) = prepared_task_results {
            anyhow::ensure!(
                task_result_settlement.is_some(),
                "Queue omitted frozen Result settlement"
            );
            let ack = prepared.execute()?;
            use db::task_result_settlement::TaskResultWriteOutcome;
            let TaskResultWriteOutcome::Count(count) = ack.outcome else {
                bail!("Queue Result settlement returned a different operation")
            };
            applied |= count > 0;
            task_write_keys.extend(ack.actual_result_ids.into_iter().map(|id| {
                crate::runtime::resident_task::TaskKey::new(
                    crate::runtime::resident_task::TaskFamily::ResultSettlement,
                    id,
                )
            }));
        } else if let Some(settlement) = task_result_settlement {
            // Explicit legacy/test adapter. Online prepared callers pass the
            // original finite selection above and retain its actual footprint.
            applied |= crate::runtime_db::task_result_settlement::settle_activation_tx(
                tx,
                &command.agent_id,
                &settlement.activation_id,
                settlement.disposition,
                settlement.settled_at,
            )? > 0;
        }
        if let Some(decision) = delivery.as_ref() {
            persist_queued_admission_tx(tx, decision, message_wait_write.as_ref())?;
            applied = true;
        }
        let mut message_index_changes = Vec::new();
        if let Some(result) = trigger_wait_and_enqueue.as_ref() {
            if result.message_inserted {
                message_index_changes.push(RuntimeIndexChange::for_message(&result.message));
            }
            applied |= result.applied();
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
        if !applied {
            Self::validate_unapplied_queue_candidates_tx(
                tx,
                &mut writer,
                command,
                terminal_tool_executions,
                completion,
            )?;
            return Ok(TransitionCommit::default());
        }
        let final_brief_reply = command
            .turn_record
            .as_ref()
            .map(|turn| {
                db::agent_message_delivery::prepare_final_brief_reply_scoped_tx(
                    tx,
                    self.input_scope.as_ref(),
                    turn,
                    &command.brief_evidence,
                    &command.transcript_entries,
                )
            })
            .transpose()?
            .flatten();
        if let Some(turn_record) = command.turn_record.as_ref() {
            writer.upsert_turn_record(tx, turn_record)?;
            if command.operation == QueueOperation::Settle {
                // Turn settlement consumes injection requests that targeted
                // this turn without admitting them (#5859 RFC §4: one
                // consumption per request, never a later-turn hint).
                db::queue_messages::consume_injection_requests_for_turn_tx(
                    tx,
                    &command.agent_id,
                    &turn_record.turn_id,
                )?;
                inject_fault(
                    command.fault,
                    TransitionFaultPoint::AfterTerminalTurnRecordWrite,
                )?;
            }
        }
        if let QueueMutation::SettleWithProviderRecovery { recovery, .. } = &command.mutation {
            upsert_queue_entry_tx(
                tx,
                &QueueEntryRecord {
                    message_id: recovery.id.clone(),
                    agent_id: recovery.agent_id.clone(),
                    priority: recovery.priority.clone(),
                    status: QueueEntryStatus::Queued,
                    created_at: recovery.created_at,
                    updated_at: recovery.created_at,
                },
            )?;
        }
        if let QueueMutation::Consume(record) = &command.mutation {
            // Admission consumes the injection request (#5859 RFC §4): it was
            // honored or superseded by this claim and must not order any
            // later batch. Reaching here means the mutation applied.
            db::queue_messages::consume_injection_request_tx(
                tx,
                &record.agent_id,
                &record.message_id,
            )?;
        }
        // The Attempt's claim-only Turn proof reads the disposition in this
        // transaction. Do not write it for a queue mutation that did not apply.
        if let Some(source) = claim_source {
            if source.selection.plain_delivery_reason.is_some() {
                anyhow::ensure!(
                    wait_transition.is_none() && command.scheduler_claim_work_item.is_none(),
                    "plain queue delivery cannot inherit an execution obligation",
                );
                source.record_plain_delivery_tx(
                    tx,
                    self.input_scope
                        .as_ref()
                        .context("plain queue Claim requires input evidence scope")?,
                    queue_record,
                    &execution_protocol_transition.commands,
                )?;
            }
        }
        let (execution_protocol, input_evidence_delta) =
            execution_protocol_repository::persist_queue_execution_commands_tx(
                tx,
                execution_protocol,
                self.input_scope.as_ref(),
                self.cleanup_input,
            )?;
        if command.operation == QueueOperation::Settle {
            if let Some(turn_record) = command.turn_record.as_ref() {
                for execution_command in &execution_protocol_transition.commands {
                    if let crate::domain::execution_protocol::ExecutionProtocolCommand::Settle(
                        settlement,
                    ) = execution_command
                    {
                        let changed = crate::runtime_db::task_result_settlement::pause_local_dispatch_rejected_tx(
                            tx,
                            queue_record,
                            turn_record,
                            &settlement.outcome.attempt_id,
                            task_result_settlement,
                        )?;
                        task_write_keys.extend(changed.into_iter().map(|id| {
                            crate::runtime::resident_task::TaskKey::new(
                                crate::runtime::resident_task::TaskFamily::ResultSettlement,
                                id,
                            )
                        }));
                    }
                }
            }
        }
        for entry in &command.transcript_entries {
            writer.append_transcript_entry(tx, entry)?;
        }
        for brief in &command.brief_evidence {
            writer.insert_brief_evidence(tx, brief)?;
        }
        // Attempt/Turn settlements must be durable before retiring their wake.
        if synchronize_timer_wakes {
            db::repositories::retire_terminal_timer_wake_with_audits_tx(
                tx,
                queue_record,
                queue_record.updated_at,
                &mut timer_retirement_audits,
            )?;
        }
        if let Some(timer_id) = pending_timer_wake {
            let retired: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM timer_wakes
                 WHERE timer_id = ?1 AND message_id = ?2 AND status = 'cancelled')",
                params![timer_id, queue_record.message_id],
                |row| row.get(0),
            )?;
            if retired {
                scheduling_write_keys.insert(
                    crate::runtime::resident_scheduling::SchedulingKey::wake(
                        &timer_id,
                        &queue_record.message_id,
                    ),
                );
            }
        }
        inject_fault(command.fault, TransitionFaultPoint::AfterCanonicalWrites)?;
        let mut index_changes = wait_registration
            .map(|transition| transition.index_changes.clone())
            .or_else(|| wait_transition.map(|transition| transition.index_changes.clone()))
            .or_else(|| completion.map(|completion| completion.index_changes.clone()))
            .unwrap_or_default();
        index_changes.extend(db::agent_message_delivery::commit_final_brief_reply_tx(
            tx,
            final_brief_reply,
        )?);
        index_changes.extend(message_index_changes);
        let mut commit = finish_transition_with_writer_tx(
            tx,
            &mut writer,
            applied,
            &command.agent_id,
            &command.audit_events,
            &index_changes,
            command.fault,
            PostCommitEffects {
                scheduling_write_keys,
                task_write_keys,
                agent_state: command.agent_state.clone(),
                wait_condition_writes,
                messages: command.message_evidence.clone(),
                turns: command.turn_record.iter().cloned().collect(),
                tool_executions: terminal_tool_executions
                    .iter()
                    .cloned()
                    .chain(completion.map(|completion| completion.tool_execution.clone()))
                    .chain(interrupted_tools)
                    .collect(),
                briefs: command.brief_evidence.clone(),
                transcript_entries: command.transcript_entries.clone(),
                execution_protocol,
                input_evidence_delta,
                work_items: wait_registration_work_items
                    .into_iter()
                    .chain(wait_work_items)
                    .chain(completion_work_items)
                    .collect(),
                queued_messages: command
                    .message_evidence
                    .iter()
                    .filter(|message| {
                        message.id == queue_record.message_id
                            && queue_record.status == QueueEntryStatus::Queued
                    })
                    .cloned()
                    .chain(
                        wait_registration
                            .and_then(|wait| wait.task_result_admission.as_ref())
                            .map(|admission| admission.message.clone()),
                    )
                    .chain(match &command.mutation {
                        QueueMutation::ParkProviderDispatch { source, .. } => Some(*source.clone()),
                        QueueMutation::SettleWithProviderRecovery { recovery, .. } => {
                            Some(*recovery.clone())
                        }
                        _ => None,
                    })
                    .collect(),
                current_queue_write_ids: mutation_applied
                    .then(|| queue_record.message_id.clone())
                    .into_iter()
                    .chain(match &command.mutation {
                        QueueMutation::SettleWithProviderRecovery { recovery, .. } => {
                            Some(recovery.id.clone())
                        }
                        _ => None,
                    })
                    .collect(),
                removed_queue_message_ids: (!matches!(
                    queue_record.status,
                    QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
                ))
                .then(|| queue_record.message_id.clone())
                .into_iter()
                .collect(),
                notify_scheduler: command.notify_scheduler,
                ..PostCommitEffects::default()
            },
        )?;
        let mut retirement_events = AuditEventAck::from_events(timer_retirement_audits)?;
        retirement_events.append(&mut commit.effects.audit_events);
        commit.effects.audit_events = retirement_events;
        if let Some(result) = trigger_wait_and_enqueue {
            let mut events = AuditEventAck::from_events(result.audit_events)?;
            events.append(&mut commit.effects.audit_events);
            commit.effects.audit_events = events;
        }
        if let Some(write) = message_wait_write {
            let write_keys = write.task_write_keys().clone();
            let delta = write.finish(
                tx,
                message_wait_budget
                    .as_mut()
                    .context("message wait binding omitted original writer budget")?,
            )?;
            if delta.scope.agent_id == command.agent_id {
                anyhow::ensure!(
                    commit.effects.task_delta.is_none(),
                    "message wait binding overlaps another original Task writer"
                );
                commit.effects.task_write_keys.extend(write_keys);
                commit.effects.task_delta = Some(delta);
                commit.effects.task_delta_requires_prepared_domain = true;
            } else {
                commit.effects.related_task_deltas.push(delta);
            }
        }
        Ok(TransitionCommit {
            delivery_receipt: delivery.as_ref().map(|decision| decision.receipt()),
            ..commit
        })
    }
}

fn validate_scheduler_claim_work_item_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    operation: QueueOperation,
    expectation: Option<&SchedulerClaimWorkItemExpectation>,
) -> Result<()> {
    let Some(expectation) = expectation else {
        return Ok(());
    };
    if operation != QueueOperation::Claim {
        return Err(anyhow!(
            "scheduler WorkItem claim guard is only valid for queue claim"
        ));
    }
    let expected = match expectation {
        SchedulerClaimWorkItemExpectation::Snapshot(record)
        | SchedulerClaimWorkItemExpectation::Runnable(record) => record,
    };
    let actual = tx
        .query_row(
            "SELECT payload_json FROM work_items WHERE work_item_id = ?1",
            [&expected.id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<WorkItemRecord>(&payload))
        .transpose()?;
    if actual.as_ref() != Some(expected)
        || expected.agent_id != agent_id
        || expected.state != WorkItemState::Open
    {
        return Err(RuntimeStateTransitionConflict::concurrent_mutation(
            "scheduler_claim_work_item",
            &expected.id,
        )
        .into());
    }
    // Explicit input and exact waits retain their existing scheduling rules;
    // this expectation only fences the snapshot used by provider planning.
    if matches!(expectation, SchedulerClaimWorkItemExpectation::Snapshot(_)) {
        return Ok(());
    }
    let mut statement = tx.prepare(
        "SELECT payload_json
         FROM wait_conditions
         WHERE agent_id = ?1
           AND work_item_id = ?2
           AND status = 'active'
         ORDER BY created_at ASC, wait_condition_id ASC",
    )?;
    let active_wait_conditions = statement
        .query_map([agent_id, expected.id.as_str()], |row| {
            row.get::<_, String>(0)
        })?
        .map(|row| Ok(serde_json::from_str::<WaitConditionRecord>(&row?)?))
        .collect::<Result<Vec<_>>>()?;
    let is_yielded = tx.query_row(
        "SELECT EXISTS(
               SELECT 1
               FROM work_item_continuations
               WHERE agent_id = ?1
                 AND suspended_work_item_id = ?2
                 AND state = 'active'
             )",
        [agent_id, expected.id.as_str()],
        |row| row.get::<_, bool>(0),
    )?;
    let trigger_delivery_by_id = BTreeMap::new();
    let scheduling = crate::work_item_scheduling::derive_work_item_scheduling(
        crate::work_item_scheduling::WorkItemSchedulingFacts {
            work_item: expected,
            is_current: false,
            is_yielded,
            active_wait_conditions: &active_wait_conditions,
            trigger_delivery_by_id: &trigger_delivery_by_id,
        },
    );
    if scheduling.scheduling_state != WorkItemSchedulingState::Runnable {
        return Err(RuntimeStateTransitionConflict::concurrent_mutation(
            "scheduler_claim_work_item",
            &expected.id,
        )
        .into());
    }
    Ok(())
}

pub(super) fn validate_queue_mutation_tx(
    tx: &Transaction<'_>,
    mutation: &QueueMutation,
) -> Result<()> {
    let incoming = queue_mutation_record(mutation);
    let existing = tx
        .query_row(
            "SELECT payload_json FROM queue_entries WHERE message_id = ?1",
            [&incoming.message_id],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|payload| serde_json::from_str::<QueueEntryRecord>(&payload))
        .transpose()?;
    if let QueueMutation::ParkProviderDispatch {
        expected,
        pause,
        source,
        ..
    } = mutation
    {
        let parking = &pause.parking;
        anyhow::ensure!(
            existing.as_ref().is_some_and(
                |record| record == expected && record.status == QueueEntryStatus::Dequeued
            ) && crate::runtime_db::provider_admission::read_parking(
                tx,
                &parking.agent_id,
                &parking.message_id
            )?
            .as_ref()
                == Some(parking),
            "provider pause source or parking changed before settlement"
        );
        let state = execution_protocol_repository::load_state_tx(tx, &parking.agent_id)?;
        anyhow::ensure!(
            state
                .attempts
                .get(&pause.attempt_id)
                .is_some_and(|attempt| attempt.state
                    == crate::domain::execution_protocol::ExecutionAttemptState::Open
                    && attempt.source_message_id.as_deref() == Some(source.id.as_str())),
            "provider pause requires the original open execution attempt"
        );
        let stored: String = tx.query_row(
            "SELECT payload_json FROM messages WHERE agent_id = ?1 AND message_id = ?2",
            params![source.agent_id, source.id],
            |row| row.get(0),
        )?;
        anyhow::ensure!(
            serde_json::from_str::<MessageEnvelope>(&stored)? == **source,
            "provider pause cannot replace source evidence"
        );
    }
    match (mutation, existing.as_ref()) {
        (
            QueueMutation::Upsert(_)
            | QueueMutation::SettleWithProviderRecovery { .. }
            | QueueMutation::ParkProviderDispatch { .. },
            Some(existing),
        ) => {
            queue_entry_transition(existing, incoming)?;
        }
        (QueueMutation::CompareAndSet { expected, record }, _)
        | (
            QueueMutation::ConsumeSettledTaskResultRecovery {
                expected, record, ..
            },
            _,
        ) => {
            queue_entry_transition(expected, record)?;
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn queue_mutation_record(mutation: &QueueMutation) -> &QueueEntryRecord {
    match mutation {
        QueueMutation::Consume(record) | QueueMutation::Upsert(record) => record,
        QueueMutation::CompareAndSet { record, .. }
        | QueueMutation::SettleWithProviderRecovery { record, .. }
        | QueueMutation::ConsumeSettledTaskResultRecovery { record, .. }
        | QueueMutation::ParkProviderDispatch { record, .. } => record,
    }
}

pub(super) fn delivery_state_for_terminal_queue_status(
    status: &QueueEntryStatus,
) -> Option<AgentMessageDeliveryState> {
    match status {
        QueueEntryStatus::Processed => Some(AgentMessageDeliveryState::Consumed),
        QueueEntryStatus::Aborted | QueueEntryStatus::Dropped | QueueEntryStatus::Quarantined => {
            Some(AgentMessageDeliveryState::Failed)
        }
        _ => None,
    }
}

/// Shared queue-claim CAS + delivery progression entrypoint used by startup
/// recovery paths so terminal queue settlements always stay aligned with
/// online `QueueOperation::Settle` delivery state transitions.
pub(super) fn settle_queue_claim_with_delivery_tx(
    tx: &Transaction<'_>,
    expected: &QueueEntryRecord,
    recovered: &QueueEntryRecord,
    failure_reason: &str,
) -> Result<bool> {
    if !compare_and_set_queue_entry_tx(tx, expected, recovered)? {
        return Ok(false);
    }
    if let Some(next) = delivery_state_for_terminal_queue_status(&recovered.status) {
        advance_delivery_state_for_message_tx(
            tx,
            &recovered.message_id,
            next,
            (next == AgentMessageDeliveryState::Failed).then_some(failure_reason),
        )?;
    }
    Ok(true)
}

fn advance_delivery_for_queue_transition_tx(
    tx: &Transaction<'_>,
    command: &QueueTransitionCommand,
    execution_protocol: &ExecutionProtocolTransition,
) -> Result<bool> {
    let record = queue_mutation_record(&command.mutation);
    let mut changed = false;
    if command.operation == QueueOperation::Claim && record.status == QueueEntryStatus::Dequeued {
        let admitted_attempt = execution_protocol.commands.iter().find_map(|command| {
            let crate::domain::execution_protocol::ExecutionProtocolCommand::Admit(command) =
                command
            else {
                return None;
            };
            (command.attempt.source_message_id.as_deref() == Some(record.message_id.as_str()))
                .then_some(&command.attempt)
        });
        let bound_activation_id = delivery_by_message_id_tx(tx, &record.message_id)?
            .and_then(|delivery| delivery.activation_id);
        let stored_state = (admitted_attempt.is_none() && bound_activation_id.is_some())
            .then(|| execution_protocol_repository::load_state_tx(tx, &record.agent_id))
            .transpose()?;
        let attempt = admitted_attempt.or_else(|| {
            stored_state.as_ref().and_then(|state| {
                bound_activation_id
                    .as_deref()
                    .and_then(|attempt_id| state.attempts.get(attempt_id))
                    .or_else(|| {
                        state.attempts.values().find(|attempt| {
                            attempt.source_message_id.as_deref() == Some(record.message_id.as_str())
                            && attempt.state
                                == crate::domain::execution_protocol::ExecutionAttemptState::Open
                        })
                    })
            })
        });
        if let Some(attempt) = attempt {
            changed |= bind_delivery_execution_for_message_tx(tx, &record.message_id, attempt)?;
        }
    }
    let next = match (command.operation, &record.status) {
        (QueueOperation::Claim, QueueEntryStatus::Dequeued) => {
            Some(AgentMessageDeliveryState::Dispatched)
        }
        (QueueOperation::Interject, QueueEntryStatus::Interjected) => {
            Some(AgentMessageDeliveryState::Consumed)
        }
        (QueueOperation::Settle | QueueOperation::RepairDrop, status) => {
            delivery_state_for_terminal_queue_status(status)
        }
        _ => None,
    };
    let advanced = next
        .map(|next| {
            advance_delivery_state_for_message_tx(
                tx,
                &record.message_id,
                next,
                (next == AgentMessageDeliveryState::Failed)
                    .then_some("message queue processing terminated before consumption"),
            )
        })
        .transpose()
        .map(Option::unwrap_or_default)?;
    Ok(changed || advanced)
}

fn validate_delivery_queue_admission(
    command: &QueueTransitionCommand,
    delivery: &AgentMessageDeliveryRecord,
) -> Result<()> {
    let queue_record = queue_mutation_record(&command.mutation);
    let message_id = delivery
        .message_id
        .as_deref()
        .context("accepted delivery is missing message identity")?;
    anyhow::ensure!(
        message_id == queue_record.message_id,
        "delivery message identity does not match queue admission"
    );
    anyhow::ensure!(
        command.message_evidence.iter().any(|message| {
            message.id == message_id && message.agent_id == delivery.target_agent_id
        }),
        "delivery message identity does not match message evidence"
    );
    Ok(())
}

pub(super) fn validate_queue_operation(command: &QueueTransitionCommand) -> Result<()> {
    if let QueueMutation::SettleWithProviderRecovery { record, recovery } = &command.mutation {
        let turn = command
            .turn_record
            .as_ref()
            .context("provider recovery requires source Turn settlement")?;
        let (turn_id, source_id, kind) =
            crate::runtime::provider_recovery::continuity_sources(recovery)?
                .context("provider recovery requires continuity provenance")?;
        anyhow::ensure!(
            command.operation == QueueOperation::Settle
                && record.status == QueueEntryStatus::Processed
                && record.agent_id == command.agent_id
                && turn.agent_id == command.agent_id
                && recovery.agent_id == command.agent_id
                && recovery.id != record.message_id
                && command
                    .message_evidence
                    .iter()
                    .any(|message| message == recovery.as_ref())
                && command.message_evidence.iter().all(|message| {
                    message.id == record.message_id || message == recovery.as_ref()
                })
                && source_id == record.message_id
                && turn_id == turn.turn_id
                && turn
                    .terminal
                    .as_ref()
                    .is_some_and(|terminal| terminal.kind == kind),
            "invalid provider recovery settlement"
        );
        return Ok(());
    }
    if let QueueMutation::ParkProviderDispatch {
        record,
        pause,
        source,
        ..
    } = &command.mutation
    {
        anyhow::ensure!(
            command.operation == QueueOperation::Settle
                && record.status == QueueEntryStatus::Interrupted
                && record.agent_id == command.agent_id
                && source.agent_id == record.agent_id
                && source.id == record.message_id
                && pause.parking.agent_id == source.agent_id
                && pause.parking.message_id == source.id
                && pause.parking.reason == "chain_cooling"
                && command
                    .agent_state
                    .as_ref()
                    .is_some_and(|state| state.record.pending > 0)
                && command
                    .turn_record
                    .as_ref()
                    .is_some_and(|turn| turn.runtime_failure.is_none()
                        && turn
                            .terminal
                            .as_ref()
                            .is_some_and(|terminal| terminal.kind
                                == crate::types::TurnTerminalKind::Interrupted)),
            "invalid provider pause settlement"
        );
        return Ok(());
    }
    if let QueueMutation::ConsumeSettledTaskResultRecovery {
        expected,
        record,
        source,
    } = &command.mutation
    {
        if command.operation != QueueOperation::Settle
            || !matches!(
                expected.status,
                QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
            )
            || record.status != QueueEntryStatus::Processed
            || source.id != record.message_id
            || source.agent_id != record.agent_id
            || command.agent_id != source.agent_id
        {
            bail!("invalid settled task-result recovery queue consumption");
        }
        return Ok(());
    }
    if let QueueMutation::CompareAndSet { expected, record } = &command.mutation {
        if matches!(
            expected.status,
            QueueEntryStatus::Queued | QueueEntryStatus::Interrupted
        ) && record.status == QueueEntryStatus::Interrupted
        {
            anyhow::ensure!(
                command.operation == QueueOperation::Settle
                    && command.agent_state.is_none()
                    && command.turn_record.is_none()
                    && command.scheduler_claim_work_item.is_none()
                    && command.transcript_entries.is_empty()
                    && command.brief_evidence.is_empty()
                    && record.message_id == expected.message_id
                    && record.agent_id == expected.agent_id
                    && record.agent_id == command.agent_id
                    && record.priority == expected.priority
                    && record.created_at == expected.created_at,
                "unclaimed input interruption must preserve its source without a claim or Turn"
            );
            return Ok(());
        }
    }
    let valid = matches!(
        (&command.operation, &command.mutation),
        (
            QueueOperation::Admit,
            QueueMutation::Upsert(QueueEntryRecord {
                status: QueueEntryStatus::Queued,
                ..
            })
        ) | (
            QueueOperation::Discard,
            QueueMutation::Upsert(QueueEntryRecord {
                status: QueueEntryStatus::Aborted,
                ..
            })
        ) | (
            QueueOperation::Claim,
            QueueMutation::Consume(QueueEntryRecord {
                status: QueueEntryStatus::Dequeued,
                ..
            })
        ) | (
            QueueOperation::Interject,
            QueueMutation::Consume(QueueEntryRecord {
                status: QueueEntryStatus::Interjected,
                ..
            })
        ) | (
            QueueOperation::Requeue,
            QueueMutation::CompareAndSet {
                expected: QueueEntryRecord {
                    status: QueueEntryStatus::Dequeued | QueueEntryStatus::Interrupted,
                    ..
                },
                record: QueueEntryRecord {
                    status: QueueEntryStatus::Queued,
                    ..
                },
            }
        ) | (
            QueueOperation::Settle,
            QueueMutation::Upsert(QueueEntryRecord {
                status: QueueEntryStatus::Processed
                    | QueueEntryStatus::Interrupted
                    | QueueEntryStatus::Aborted
                    | QueueEntryStatus::Dropped
                    | QueueEntryStatus::Quarantined,
                ..
            })
        ) | (
            QueueOperation::Settle,
            QueueMutation::CompareAndSet {
                expected: QueueEntryRecord {
                    status: QueueEntryStatus::Dequeued,
                    ..
                },
                record: QueueEntryRecord {
                    status: QueueEntryStatus::Processed
                        | QueueEntryStatus::Interrupted
                        | QueueEntryStatus::Aborted
                        | QueueEntryStatus::Dropped
                        | QueueEntryStatus::Quarantined,
                    ..
                },
            }
        ) | (
            QueueOperation::Settle,
            QueueMutation::CompareAndSet {
                expected: QueueEntryRecord {
                    status: QueueEntryStatus::Queued | QueueEntryStatus::Interrupted,
                    ..
                },
                record: QueueEntryRecord {
                    status: QueueEntryStatus::Dropped | QueueEntryStatus::Quarantined,
                    ..
                },
            }
        ) | (
            QueueOperation::RepairDrop,
            QueueMutation::CompareAndSet {
                expected: QueueEntryRecord {
                    status: QueueEntryStatus::Queued | QueueEntryStatus::Interrupted,
                    ..
                },
                record: QueueEntryRecord {
                    status: QueueEntryStatus::Dropped,
                    ..
                },
            }
        )
    );
    if !valid {
        bail!(
            "queue operation {:?} does not match its mutation or target status",
            command.operation
        );
    }
    Ok(())
}

impl RuntimeTransitionRepository<'_> {
    fn validate_unapplied_queue_candidates_tx(
        tx: &Transaction<'_>,
        writer: &mut db::scoped_input_writes::ScopedInputWriter<'_, '_, '_>,
        command: &QueueTransitionCommand,
        terminal_tool_executions: &[ToolExecutionRecord],
        completion: Option<&CompletionTransition>,
    ) -> Result<()> {
        use crate::runtime::resident_input_evidence::InputEvidenceFamily as Family;
        if writer.scope().is_none() && writer.cleanup().is_none() {
            return Ok(());
        }
        for record in &command.message_evidence {
            writer.validate_candidate_before_use(tx, Family::Message, &record.id)?;
        }
        for record in &command.transcript_entries {
            writer.validate_candidate_before_use(tx, Family::Transcript, &record.id)?;
        }
        for record in &command.brief_evidence {
            writer.validate_candidate_before_use(tx, Family::Brief, &record.id)?;
        }
        if let Some(turn) = command.turn_record.as_ref() {
            writer.validate_candidate_before_use(tx, Family::Turn, &turn.turn_id)?;
            if turn.terminal.is_some() {
                let mut statement = tx.prepare(
                    "SELECT evidence_id FROM tool_executions
                     WHERE agent_id = ?1 AND turn_id = ?2
                       AND json_extract(payload_json, '$.status') IN ('deferred', 'pending')
                     ORDER BY evidence_id",
                )?;
                let ids = statement
                    .query_map(rusqlite::params![turn.agent_id, turn.turn_id], |row| {
                        row.get::<_, String>(0)
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for id in ids {
                    writer.validate_candidate_before_use(tx, Family::ToolExecution, &id)?;
                }
            }
        }
        for record in terminal_tool_executions {
            writer.validate_candidate_before_use(tx, Family::ToolExecution, &record.id)?;
        }
        if let Some(completion) = completion {
            writer.validate_candidate_before_use(
                tx,
                Family::ToolExecution,
                &completion.tool_execution.id,
            )?;
        }
        Ok(())
    }

    fn validate_early_exit_queue_candidates_tx(
        &self,
        tx: &Transaction<'_>,
        command: &QueueTransitionCommand,
        terminal_tool_executions: &[ToolExecutionRecord],
        completion: Option<&CompletionTransition>,
    ) -> Result<()> {
        if self.input_scope.is_none() && self.cleanup_input.is_none() {
            return Ok(());
        }
        let mut writer = self.scoped_input_writer(tx);
        Self::validate_unapplied_queue_candidates_tx(
            tx,
            &mut writer,
            command,
            terminal_tool_executions,
            completion,
        )
    }
}
