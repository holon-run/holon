//! Task qualification joins the original business transaction, never a later callback.
use super::*;
use crate::runtime::{
    input_evidence_budget::InputEvidenceBudgetLedger,
    resident_task::{TaskFamily, TaskKey},
};
use crate::runtime_db::{task_result_settlement as result, task_snapshot as tasks};
use std::sync::Arc;

pub(super) struct TaskTransaction<'tx, 'connection, 'command> {
    proof: tasks::TaskWriteProof,
    baseline: Option<tasks::TaskCurrentSnapshot>,
    prepared_base: Option<Arc<crate::runtime::resident_task::ResidentTaskDomain>>,
    cleanup: Option<tasks::OriginalTaskResultCleanupProof<'tx, 'connection, 'command>>,
    allowed: BTreeSet<TaskKey>,
    observations: BTreeSet<TaskKey>,
    result: Option<result::PreparedTaskResultMutation<'tx, 'connection>>,
    predicate: Option<tasks::OriginalResultPredicateProof<'tx, 'connection>>,
    request: tasks::TaskDomainLoadRequest,
    child_phase: bool,
    defer: Option<tasks::PreparedTaskDefer>,
}
impl<'tx, 'connection, 'command> TaskTransaction<'tx, 'connection, 'command> {
    pub(super) fn task_write_proof(&self) -> &tasks::TaskWriteProof {
        &self.proof
    }

    pub(super) fn allowed_keys(&self) -> &BTreeSet<TaskKey> {
        &self.allowed
    }

    pub(super) fn validate_original_terminal_tx(
        &self,
        tx: &Transaction<'_>,
        command: &TaskTransitionCommand,
    ) -> Result<()> {
        if let Some(deletion) = &command.agent_deletion {
            anyhow::ensure!(
                self.child_phase,
                "original producer deletion requires its authentic child facade"
            );
            // The original kernel decodes this pool, then looks each delivery
            // up again by its payload Message ID. Prove that second lookup
            // remains the same canonical row before any business SQL.
            let drift: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_message_deliveries WHERE target_agent_id=?1 AND state IN ('queued','dispatched') AND (json_extract(payload_json,'$.delivery_id') IS NOT delivery_id OR json_extract(payload_json,'$.target_agent_id') IS NOT target_agent_id OR json_extract(payload_json,'$.message_id') IS NOT message_id OR json_extract(payload_json,'$.state') IS NOT state OR json_extract(payload_json,'$.state_version') IS NOT state_version OR json_extract(payload_json,'$.outcome') IS NOT outcome))",
                [&deletion.agent_id],
                |row| row.get(0),
            )?;
            anyhow::ensure!(
                !drift,
                "original child deletion delivery normalized projection differs"
            );
        }
        Ok(())
    }

    pub(super) fn apply_original_child_source_tx(
        &mut self,
        tx: &Transaction<'_>,
        prepared: &PreparedInputTransition,
    ) -> Result<super::child_terminal::ChildSourcePhase> {
        anyhow::ensure!(
            self.child_phase,
            "child Source requires its enclosing original Task proof"
        );
        super::child_terminal::apply_source_phase_tx(tx, prepared)
    }

    pub(super) fn finish_original_child(
        self,
        tx: &Transaction<'_>,
        value: &mut TransitionCommit,
        ledger: &InputEvidenceBudgetLedger,
    ) -> Result<()> {
        anyhow::ensure!(
            self.child_phase,
            "child finalizer requires original Task facet"
        );
        self.finish_inner(tx, value, ledger, None)
    }

    pub(super) fn cleanup(
        &self,
    ) -> Option<&tasks::OriginalTaskResultCleanupProof<'tx, 'connection, 'command>> {
        self.cleanup.as_ref()
    }
    pub(super) fn take_result(
        &mut self,
    ) -> Option<result::PreparedTaskResultMutation<'tx, 'connection>> {
        self.result.take()
    }
    pub(super) fn execute_result(&mut self) -> Result<result::TaskResultWriteAck> {
        let operation = self
            .result
            .take()
            .context("TaskResult omitted its closed operation")?;
        if let Some(predicate) = self.predicate.take() {
            let (ack, _retained) = operation.execute_with_original_predicate(predicate)?;
            Ok(ack)
        } else {
            operation.execute()
        }
    }
    pub(super) fn finish(
        self,
        tx: &Transaction<'_>,
        value: &mut TransitionCommit,
        ledger: &InputEvidenceBudgetLedger,
    ) -> Result<()> {
        self.finish_inner(tx, value, ledger, None)
    }
    pub(super) fn finish_with_stop_observation(
        self,
        tx: &Transaction<'_>,
        value: &mut TransitionCommit,
        ledger: &InputEvidenceBudgetLedger,
        inserted: &crate::runtime_db::task_stop::TaskStopInsertedObservation<'_, '_>,
    ) -> Result<()> {
        self.finish_inner(tx, value, ledger, Some(inserted))
    }
    fn finish_inner(
        mut self,
        tx: &Transaction<'_>,
        value: &mut TransitionCommit,
        ledger: &InputEvidenceBudgetLedger,
        inserted: Option<&crate::runtime_db::task_stop::TaskStopInsertedObservation<'_, '_>>,
    ) -> Result<()> {
        anyhow::ensure!(
            self.result.is_none() && self.predicate.is_none(),
            "original TaskResult operation or predicate was not consumed"
        );
        let actual: BTreeSet<_> = value
            .effects
            .task_write_keys
            .intersection(&self.allowed)
            .cloned()
            .collect();
        // Raw cleanup targets are observed by the business ACK but never adopted.
        value
            .effects
            .task_observation_keys
            .append(&mut self.observations);
        if let Some(cleanup) = self.cleanup.take() {
            let actual_result_ids = value
                .effects
                .task_write_keys
                .iter()
                .filter(|key| key.family == TaskFamily::ResultSettlement)
                .map(|key| key.id.clone())
                .collect();
            self.proof = cleanup.into_task_write_proof(tx, &actual_result_ids)?;
        }
        if let Some(defer) = self.defer.take() {
            anyhow::ensure!(
                inserted.is_none() && actual == value.effects.task_write_keys,
                "Defer finalization has unrelated effects"
            );
            let delta = defer.finish(tx, &self.proof, &actual)?.or_else(|| {
                self.prepared_base.as_ref().map(|base| {
                    crate::runtime::resident_task::CommittedTaskDelta {
                        scope: self.proof.scope().clone(),
                        base_revision: base.coverage().revision,
                        prepared_base: None,
                        revision: base.coverage().revision,
                        records: Vec::new(),
                        stop_records: Vec::new(),
                        removals: BTreeMap::new(),
                        coverage: base.coverage().clone(),
                    }
                })
            });
            if let Some(delta) = delta {
                self.attach_delta(value, delta);
            }
            return Ok(());
        }
        let final_state = crate::runtime_db::context_inputs::ContextDurableRead::new(
            tx,
            &self.proof.scope().agent_id,
        )
        .scope_facts()?
        .state
        .context("Task finalizer requires actual final State")?;
        if self.child_phase {
            anyhow::ensure!(
                inserted.is_none(),
                "child terminal cannot combine Stop insertion"
            );
        }
        let facts = self.proof.register_incremental_tx(
            tx,
            self.baseline
                .take()
                .context("Task writer lost its pre-SQL snapshot")?,
            &actual,
            &final_state,
            &self.request,
            ledger,
            inserted,
        )?;
        self.attach_delta(value, facts.delta);
        Ok(())
    }

    fn attach_delta(
        &mut self,
        value: &mut TransitionCommit,
        mut delta: crate::runtime::resident_task::CommittedTaskDelta,
    ) {
        delta.prepared_base = self.prepared_base.take();
        value.effects.task_delta = Some(delta);
        value.effects.task_delta_requires_prepared_domain = true;
    }
}

pub(super) fn prepare_supervised_parent_transaction_tx<'tx, 'connection, 'command: 'tx>(
    tx: &'tx Transaction<'connection>,
    prepared: &'command PreparedInputTransition,
    request: &tasks::TaskDomainLoadRequest,
    task_bases: Option<&PreparedTaskBaselines>,
) -> Result<Option<TaskTransaction<'tx, 'connection, 'command>>> {
    let InputTransitionCommand::Queue(queue) = prepared.command.as_ref() else {
        return Ok(None);
    };
    let Some(admission) = &queue.supervised_invocation else {
        return Ok(None);
    };
    let scope = &admission.parent_scope;
    crate::runtime_db::input_evidence_writes::validate_input_evidence_scope_tx(
        tx,
        scope,
        &admission.parent_task.agent_id,
    )?;
    let allowed = BTreeSet::from([TaskKey::new(TaskFamily::Task, &admission.parent_task.id)]);
    let mut capture = crate::runtime::resident_task::TaskCaptureRequest::current();
    capture.required_keys = allowed.clone();
    let request = tasks::TaskDomainLoadRequest {
        recovery_at: None,
        query: Default::default(),
        capture,
        byte_limit: request.byte_limit,
        record_limit: request.record_limit,
    };
    let proof = tasks::prepare_task_write_tx(tx, scope, &allowed)?;
    let resident = task_bases
        .and_then(|bases| bases.task_base(scope))
        .or_else(|| prepared.task_base(scope));
    let adopted = resident
        .map(|resident| {
            let _adopt = crate::diagnostics::attribution::TASK_WRITE_BASELINE_ADOPT.start();
            tasks::adopt_task_write_baseline_tx(
                tx,
                &proof,
                &request,
                &resident.resident,
                &resident.coverage_json,
            )
        })
        .transpose()?
        .flatten();
    let Some(baseline) = adopted else {
        return Err(tasks::TaskWriteBaselineStale::new(scope, &request).into());
    };
    Ok(Some(TaskTransaction {
        proof,
        baseline: Some(baseline),
        prepared_base: resident
            .filter(|base| base.unpublished)
            .map(|base| Arc::clone(&base.resident)),
        cleanup: None,
        allowed,
        observations: BTreeSet::new(),
        result: None,
        predicate: None,
        request,
        child_phase: false,
        defer: None,
    }))
}

pub(super) fn finish_supervised_parent_tx(
    tx: &Transaction<'_>,
    tasks: TaskTransaction<'_, '_, '_>,
    value: &mut TransitionCommit,
    ledger: &InputEvidenceBudgetLedger,
) -> Result<()> {
    // Keep the related writer's actual keys out of the child namespace.
    let mut parent = TransitionCommit {
        applied: true,
        effects: Box::new(PostCommitEffects {
            task_write_keys: tasks.allowed.clone(),
            ..Default::default()
        }),
        ..Default::default()
    };
    tasks.finish(tx, &mut parent, ledger)?;
    value.effects.related_task_deltas.push(
        parent
            .effects
            .task_delta
            .take()
            .context("supervised parent omitted Task delta")?,
    );
    Ok(())
}

pub(super) fn prepare_task_transaction_tx<'tx, 'connection, 'command: 'tx>(
    tx: &'tx Transaction<'connection>,
    prepared: &'command PreparedInputTransition,
    scope: &InputEvidenceScope,
    deleting: bool,
    request: &tasks::TaskDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
    task_bases: Option<&PreparedTaskBaselines>,
) -> Result<Option<TaskTransaction<'tx, 'connection, 'command>>> {
    let protocol = match prepared.command.as_ref() {
        InputTransitionCommand::Task(task) => Some(&task.execution_protocol),
        InputTransitionCommand::Queue(queue) => Some(&queue.execution_protocol),
        InputTransitionCommand::Work {
            execution_protocol, ..
        }
        | InputTransitionCommand::Focus {
            execution_protocol, ..
        }
        | InputTransitionCommand::Wait {
            execution_protocol, ..
        } => Some(execution_protocol),
        _ => None,
    };
    let has_attempt = protocol.is_some_and(|p| {
        p.bootstrap.as_ref().is_some_and(|p| !p.attempts.is_empty())
            || p.commands.iter().any(|c| attempt_id(c).is_some())
    });
    let provider_consumers = match prepared.command.as_ref() {
        InputTransitionCommand::Queue(queue) => {
            result::provider_release::consumers_tx(tx, &queue.command)?
        }
        _ => Default::default(),
    };
    let has_result = !provider_consumers.is_empty()
        || matches!(
            prepared.command.as_ref(),
            InputTransitionCommand::TaskResult(_)
                | InputTransitionCommand::LiveInputAttachment(_)
                | InputTransitionCommand::LiveInputRecovery(_)
                | InputTransitionCommand::ProviderResultHandoff(_)
        )
        || matches!(prepared.command.as_ref(), InputTransitionCommand::Queue(q)
        if q.task_result_settlement.is_some() || q.command.turn_record.as_ref().and_then(result::suppressed_trigger).is_some());
    if !matches!(prepared.command.as_ref(), InputTransitionCommand::Task(_))
        && !has_attempt
        && !has_result
    {
        return Ok(None);
    }
    let child_phase = prepared.original_child_terminal().is_some();
    let limits = result::TaskResultWriteLimits {
        record_limit: request.record_limit,
        byte_limit: request.byte_limit,
    };
    let operation = match prepared.command.as_ref() {
        InputTransitionCommand::TaskResult(command) => {
            use super::super::prepared_task_result::TaskResultOperation as C;
            let operation = match &command.operation {
                C::EnsurePending {
                    task_id,
                    message,
                    at,
                } => result::prepare_ensure_pending_tx(tx, task_id, message, *at, limits)?,
                _ => command.selection_tx(tx, limits)?.materialize(limits)?,
            };
            Some(operation)
        }
        InputTransitionCommand::Task(task) => match &task.command.task_result_settlement {
            Some(record) => Some(result::prepare_upsert_pending_tx(
                tx,
                &task.command.task,
                record,
                limits,
            )?),
            None => None,
        },
        InputTransitionCommand::Queue(queue) => match &queue.task_result_settlement {
            Some(settlement) => {
                let selection = result::select_settle_activation_tx(
                    tx,
                    &scope.agent_id,
                    &settlement.activation_id,
                    settlement.disposition,
                    settlement.settled_at,
                    limits,
                )?;
                Some(selection.materialize(limits)?)
            }
            None if queue
                .command
                .turn_record
                .as_ref()
                .and_then(result::suppressed_trigger)
                .is_some() =>
            {
                let turn = queue
                    .command
                    .turn_record
                    .as_ref()
                    .context("missing suppressed turn")?;
                Some(result::select_suppressed_tx(tx, turn, limits)?.materialize(limits)?)
            }
            None => None,
        },
        _ => None,
    };
    let needs_predicate = match prepared.command.as_ref() {
        InputTransitionCommand::TaskResult(command) => match command.operation {
            super::super::prepared_task_result::TaskResultOperation::AdmitSnapshot { .. }
            | super::super::prepared_task_result::TaskResultOperation::AdmitMessage { .. }
            | super::super::prepared_task_result::TaskResultOperation::SettleInvalidOnly {
                ..
            } => true,
            #[cfg(test)]
            super::super::prepared_task_result::TaskResultOperation::AdmitUnsettled { .. }
            | super::super::prepared_task_result::TaskResultOperation::AdmitReply { .. } => true,
            _ => false,
        },
        _ => false,
    };
    let predicate = if needs_predicate {
        let proof = tasks::prepare_original_result_predicate_tx(
            tx,
            scope,
            operation
                .as_ref()
                .context("original admit omitted closed Result selection")?,
            request,
            ledger,
            None,
        )?;
        Some(proof)
    } else {
        None
    };
    let mut candidates = BTreeSet::new();
    candidates.extend(super::live_input::result_keys_tx(tx, prepared)?);
    if let Some(operation) = &operation {
        candidates.extend(
            operation
                .candidate_result_ids()
                .iter()
                .map(|id| TaskKey::new(TaskFamily::ResultSettlement, id)),
        );
    }
    if matches!(
        prepared.command.as_ref(),
        InputTransitionCommand::TaskResult(_)
    ) {
        if let Some(operation) = &operation {
            for id in operation.candidate_result_ids() {
                let agent: Option<String> = tx
                    .query_row(
                        "SELECT agent_id FROM task_result_settlements WHERE result_identity=?1",
                        [id],
                        |r| r.get(0),
                    )
                    .optional()?;
                anyhow::ensure!(
                    agent.as_deref().is_none_or(|agent| agent == scope.agent_id),
                    "original TaskResult target belongs to another namespace"
                );
            }
            candidates.extend(
                operation
                    .dependency_task_ids()
                    .iter()
                    .map(|id| TaskKey::new(TaskFamily::Task, id)),
            );
        }
    }
    if let InputTransitionCommand::Task(task) = prepared.command.as_ref() {
        candidates.insert(TaskKey::new(TaskFamily::Task, &task.command.task.id));
    }
    // Include untransferred predecessors even if a successor is discarded
    // without an execution attempt of its own.
    let mut activations: BTreeSet<_> = provider_consumers.keys().map(String::as_str).collect();
    if let Some(protocol) = protocol {
        for command in &protocol.commands {
            if let Some(id) = attempt_id(command) {
                activations.insert(id);
            }
        }
        if let Some(state) = &protocol.bootstrap {
            activations.extend(state.attempts.keys().map(String::as_str));
        }
    }
    for id in activations {
        let mut query = tx.prepare("SELECT result_identity FROM task_result_settlements WHERE agent_id=?1 AND activation_id=?2 ORDER BY result_identity")?;
        for id in query.query_map(params![scope.agent_id, id], |r| r.get::<_, String>(0))? {
            candidates.insert(TaskKey::new(TaskFamily::ResultSettlement, id?));
        }
    }
    let mut allowed = tasks::qualified_task_recovery_selectors_tx(tx, scope, &candidates)?;
    if matches!(
        prepared.command.as_ref(),
        InputTransitionCommand::LiveInputAttachment(_)
            | InputTransitionCommand::LiveInputRecovery(_)
            | InputTransitionCommand::ProviderResultHandoff(_)
    ) {
        anyhow::ensure!(
            candidates
                .iter()
                .filter(|key| key.family == TaskFamily::ResultSettlement)
                .all(|key| allowed.contains(key)),
            "live Result source requires original Task preparation"
        );
    }
    let mut observations = BTreeSet::new();
    for key in &candidates {
        let exists = tasks::checkpoint_material_size_on(tx, key)?.is_some();
        if exists {
            if matches!(
                prepared.command.as_ref(),
                InputTransitionCommand::TaskResult(_)
            ) && key.family == TaskFamily::Task
            {
                if allowed.contains(key) {
                    observations.insert(key.clone());
                }
            } else {
                observations.insert(key.clone());
            }
        } else if let InputTransitionCommand::TaskResult(command) = prepared.command.as_ref() {
            if key.family == TaskFamily::ResultSettlement {
                anyhow::ensure!(
                    !deleting,
                    "Deleting first Result requires original Task/Control cleanup capability"
                );
                let super::super::prepared_task_result::TaskResultOperation::EnsurePending {
                    task_id,
                    message,
                    ..
                } = &command.operation
                else {
                    anyhow::bail!("TaskResult operation cannot create a new key")
                };
                anyhow::ensure!(
                    allowed.contains(&TaskKey::new(TaskFamily::Task, task_id)),
                    tasks::TaskSnapshotError::NeedsPreparation(TaskKey::new(
                        TaskFamily::Task,
                        task_id
                    ))
                );
                let input = crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                    crate::runtime::resident_input_evidence::InputEvidenceFamily::Message,
                    &message.id,
                );
                crate::runtime_db::input_evidence_snapshot::require_existing_owned_input_evidence_tx(
                    tx, scope, &input,
                )?;
                let actual =
                    crate::runtime_db::context_inputs::ContextDurableRead::new(tx, &scope.agent_id)
                        .message_by_id(&message.id)?
                        .context("TaskResult original source is missing")?;
                anyhow::ensure!(
                    actual == **message,
                    "TaskResult frozen source differs from actual qualified Message"
                );
                allowed.insert(key.clone());
            }
        } else if !deleting {
            // Only the typed Task/pending Result intent may initially create a key.
            if let InputTransitionCommand::Task(task) = prepared.command.as_ref() {
                if (key.family == TaskFamily::Task && key.id == task.command.task.id)
                    || task
                        .command
                        .task_result_settlement
                        .as_ref()
                        .is_some_and(|r| {
                            key.family == TaskFamily::ResultSettlement
                                && key.id == r.result_identity
                        })
                {
                    allowed.insert(key.clone());
                }
            }
        }
    }
    let cleanup = if deleting
        && matches!(prepared.command.as_ref(), InputTransitionCommand::Task(task)
        if task.command.task_result_settlement.is_some())
    {
        let pending = operation
            .as_ref()
            .context("original cleanup omitted closed pending")?;
        let existing = tasks::prepare_existing_task_maintenance_tx(tx, scope, &candidates)?;
        let cap = tasks::prepare_original_task_result_cleanup_tx(
            tx,
            existing,
            tasks::OriginalTaskResultCleanupSource::Task(prepared.original_task_cleanup()?),
            pending,
        )?;
        Some(cap)
    } else {
        None
    };
    let proof = if deleting {
        tasks::prepare_original_task_cleanup_tx(tx, scope, &allowed)?
    } else {
        tasks::prepare_task_write_tx(tx, scope, &allowed)?
    };
    if let Some(cap) = &cleanup {
        allowed.insert(cap.result_key());
    }
    let final_request = request.clone();
    let resident = task_bases
        .and_then(|bases| bases.task_base(scope))
        .or_else(|| prepared.task_base(scope));
    let defer = if let Some(base) = resident.filter(|_| prepared.is_task_result_defer()) {
        tasks::PreparedTaskDefer::prepare(tx, &proof, &allowed, &base.resident, &final_request)?
    } else {
        None
    };
    let _defer_branch = prepared.is_task_result_defer().then(|| {
        use crate::diagnostics::attribution;
        if defer.is_some() {
            attribution::TASK_RESULT_DEFER_NARROW.start()
        } else {
            attribution::TASK_RESULT_DEFER_FALLBACK.start()
        }
    });
    let adopted = if defer.is_none() {
        resident
            .map(|resident| {
                let _adopt = crate::diagnostics::attribution::TASK_WRITE_BASELINE_ADOPT.start();
                tasks::adopt_task_write_baseline_tx(
                    tx,
                    &proof,
                    &final_request,
                    &resident.resident,
                    &resident.coverage_json,
                )
            })
            .transpose()?
            .flatten()
    } else {
        None
    };
    if defer.is_none() && adopted.is_none() {
        return Err(tasks::TaskWriteBaselineStale::new(scope, &final_request).into());
    }
    Ok(Some(TaskTransaction {
        proof,
        baseline: adopted,
        prepared_base: resident
            .filter(|base| base.unpublished)
            .map(|base| Arc::clone(&base.resident)),
        cleanup,
        allowed,
        observations,
        result: operation,
        predicate,
        request: final_request,
        child_phase,
        defer,
    }))
}
fn attempt_id(
    command: &crate::domain::execution_protocol::ExecutionProtocolCommand,
) -> Option<&str> {
    use crate::domain::execution_protocol::ExecutionProtocolCommand as C;
    match command {
        C::Admit(c) => Some(&c.attempt.attempt_id),
        C::Settle(c) => Some(&c.outcome.attempt_id),
        C::Interrupt(c) => Some(&c.attempt_id),
        C::RecoverInterruptedTaskResultClaim(c) => Some(&c.attempt_id),
        C::RecoverUnadvancedTaskResultClaim(c) => Some(&c.attempt_id),
        _ => None,
    }
}
