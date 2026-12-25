//! The original Stop's frozen Result continuation, never a synthetic Task no-op.
use super::*;
use crate::runtime::{
    input_evidence_budget::InputEvidenceBudgetLedger,
    resident_task::{TaskFamily, TaskKey},
    resident_work::{WorkFamily, WorkKey},
};
use crate::runtime_db::{
    task_result_settlement as result, task_snapshot as tasks, task_stop as stops,
};

#[derive(Debug, serde::Serialize)]
pub(super) struct PreparedTaskStopResultCommand {
    address: stops::TaskStopResultAddress,
    plan: stops::TaskStopResultPlan,
    #[serde(skip)]
    ready_runtime_only: bool,
    #[serde(skip)]
    fault: Option<TransitionFaultPoint>,
}
impl PreparedTaskStopResultCommand {
    pub(super) fn scope(&self) -> &InputEvidenceScope {
        self.address.scope()
    }
    pub(super) fn message(&self) -> &MessageEnvelope {
        &self.plan.message
    }
    pub(super) fn restrict_runtime(&mut self) {
        self.ready_runtime_only = true;
    }
}
impl PreparedInputTransition {
    /// Local fault injection is excluded from the frozen command identity.
    #[cfg(test)]
    pub(crate) fn with_task_stop_result_fault(
        mut self,
        fault: Option<TransitionFaultPoint>,
    ) -> Result<Self> {
        anyhow::ensure!(
            fault.is_none()
                || matches!(
                    fault,
                    Some(
                        TransitionFaultPoint::BeforeCommit
                            | TransitionFaultPoint::BeforeCacheUpdate
                    )
                ),
            "unsupported TaskStop Result local fault point"
        );
        let InputTransitionCommand::TaskStopContinuation(command) = self.command.as_mut() else {
            anyhow::bail!("Result fault requires its original Stop continuation");
        };
        command.fault = fault;
        Ok(self)
    }
    pub(crate) fn task_stop_result(expected: &stops::TaskStopRecord) -> Result<Self> {
        let plan = expected
            .intent
            .result
            .as_ref()
            .context("Stop has no original Result template")?;
        let command = PreparedTaskStopResultCommand {
            address: stops::TaskStopResultAddress::from_record(expected)?,
            plan: plan.clone(),
            ready_runtime_only: false,
            fault: None,
        };
        Self::prepare(
            expected.intent.task.scope.clone(),
            plan.phase_nonce.clone(),
            plan.message.created_at,
            InputTransitionCommand::TaskStopContinuation(command),
        )
    }
}

pub(super) fn commit_result_tx(
    tx: &Transaction<'_>,
    prepared: &PreparedInputTransition,
    command: &PreparedTaskStopResultCommand,
    work_request: &crate::runtime_db::work_snapshot::WorkDomainLoadRequest,
    request: &tasks::TaskDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
    input_query_source: Option<&crate::runtime::resident_input_evidence::OriginalInputQuerySource>,
    current_query_source: Option<
        &std::sync::Arc<crate::runtime_db::current_query::CurrentQuerySource>,
    >,
) -> Result<InputMutationExecution<TransitionCommit>> {
    let scope = command.scope();
    anyhow::ensure!(
        prepared.primary_scope == *scope
            && prepared.descriptor.scopes() == std::slice::from_ref(scope)
            && prepared.ended_memory.is_none()
            && prepared.original_dispatch_claim.is_none(),
        "Stop Result can only write its original parent group"
    );
    anyhow::ensure!(
        prepared.memory.as_ref().is_none_or(|memory| matches!(
            memory,
            crate::runtime_db::dispatch_memory::DispatchMemoryIntent::Deferred { .. }
        )),
        "Stop Result cannot start/finish a dispatch"
    );
    if let Some(receipt) = lookup_input_mutation_receipt_tx(tx, &prepared.descriptor)? {
        let InputMutationResult::TaskStopPhase { ack } = &receipt.outcome.result else {
            anyhow::bail!("Stop Result receipt has another family")
        };
        anyhow::ensure!(
            ack.result.is_some(),
            "Stop Result receipt has another phase"
        );
        if command.ready_runtime_only {
            anyhow::ensure!(
                ack.install_mode == stops::TaskStopPhaseInstallMode::Current
                    && stops::observe_task_stop_phase_mode_tx(tx, scope)?
                        == stops::TaskStopPhaseInstallMode::Current,
                stops::TaskStopPhaseError::RequiresMetadataActor
            );
        }
        return Ok(InputMutationExecution::Replayed { receipt });
    }
    let mode = stops::observe_task_stop_phase_mode_tx(tx, scope)?;
    anyhow::ensure!(
        !command.ready_runtime_only || mode == stops::TaskStopPhaseInstallMode::Current,
        stops::TaskStopPhaseError::RequiresMetadataActor
    );
    let selected = stops::prepare_task_stop_result_tx(tx, &command.address, &command.plan)?;
    let unavailable = match mode {
        stops::TaskStopPhaseInstallMode::NoState => {
            Some(stops::TaskStopResultUnavailable::OwnerNoState)
        }
        stops::TaskStopPhaseInstallMode::Retired => {
            Some(stops::TaskStopResultUnavailable::ScopeRetired)
        }
        _ if !stops::original_task_generation_matches_tx(tx, selected.record())? => {
            Some(stops::TaskStopResultUnavailable::TaskGenerationChanged)
        }
        _ => None,
    };
    // Retired never reads State; sparse delivery still requires real State and
    // preserves TaskNone instead of hydrating an unrelated complete domain.
    let (mut value, actual, sparse_invalidation) = if let Some(reason) = unavailable {
        let proof = if mode == stops::TaskStopPhaseInstallMode::Current {
            let proof = tasks::prepare_original_task_cleanup_tx(tx, scope, &BTreeSet::new())?;
            tasks::preflight_task_write_snapshot_with_budget_tx(tx, &proof, request, ledger)?
                .require_current()?;
            Some(proof)
        } else {
            None
        };
        let actual = stops::acknowledge_task_stop_result_tx(
            selected,
            stops::TaskStopResultOutcome::Unavailable { reason },
        )?;
        let mut value = TransitionCommit::default();
        if let Some(proof) = proof {
            let state = agent_state_tx(tx, &scope.agent_id)?
                .context("Stop unavailable current State missing")?;
            let facts = tasks::register_task_writes_with_stop_result_observation_tx(
                tx,
                &proof,
                &BTreeSet::new(),
                &state,
                request,
                ledger,
                &actual,
            )?;
            value.effects.task_delta = Some(facts.delta);
            value.effects.task_delta_requires_prepared_domain = true;
        }
        (value, actual, None)
    } else {
        let frozen_task = &selected.record().ack_task;
        let mut native_input =
            crate::runtime_db::input_evidence_snapshot::native_birth::NativeInputWriteProof::prepare_tx(
                tx,
                scope,
                |visit| {
                    visit(
                        crate::runtime::resident_input_evidence::InputEvidenceFamily::Message,
                        &command.plan.message.id,
                    )
                },
            )?;
        if let Some(native) = &mut native_input {
            native.bind_query_source(input_query_source, ledger)?;
        }
        let original_current = if native_input.is_some() {
            let mut current =
                crate::runtime_db::current_read_writes::OriginalCurrentWrites::prepare(
                    tx,
                    scope,
                    ledger,
                    |visit| {
                        visit(
                            crate::runtime_db::current_read_writes::CurrentFamily::Queue,
                            &command.plan.message.id,
                        )
                    },
                )?;
            if let Some(current) = &mut current {
                current.bind_query_source(current_query_source)?;
                current.prepare_trigger_events(&command.plan.message.id, std::iter::empty())?;
            }
            current
        } else {
            None
        };
        let pending = result::TaskResultSettlementRecord::pending(
            frozen_task,
            &command.plan.message,
            command.plan.message.created_at,
        )?;
        let original_task_proof = tasks::prepare_original_task_cleanup_tx(
            tx,
            scope,
            &BTreeSet::from([TaskKey::new(TaskFamily::Task, &frozen_task.id)]),
        )?;
        let pending_command = if let Some(pending) = &pending {
            Some(result::prepare_upsert_pending_tx(
                tx,
                frozen_task,
                pending,
                result::TaskResultWriteLimits {
                    record_limit: request.record_limit,
                    byte_limit: request.byte_limit,
                },
            )?)
        } else {
            None
        };
        let cleanup = if let (Some(pending), Some(command)) = (&pending, &pending_command) {
            let keys = BTreeSet::from([
                TaskKey::new(TaskFamily::Task, &frozen_task.id),
                TaskKey::new(TaskFamily::ResultSettlement, &pending.result_identity),
            ]);
            let maintenance = tasks::prepare_existing_task_maintenance_tx(tx, scope, &keys)?;
            Some(tasks::prepare_original_task_result_cleanup_tx(
                tx,
                maintenance,
                tasks::OriginalTaskResultCleanupSource::Stop(
                    selected.original_cleanup_view(&prepared.descriptor)?,
                ),
                command,
            )?)
        } else {
            None
        };
        let input =
            crate::runtime_db::input_evidence_snapshot::ExistingAdmissionInputProof::prepare_tx(
                tx,
                scope,
                BTreeSet::new(),
                BTreeSet::new(),
            )?;
        let input = if let Some(cleanup) = &cleanup {
            crate::runtime_db::input_evidence_snapshot::ExistingAdmissionInputProof::prepare_from_task_result_cleanup_tx(tx,input,cleanup)?
        } else {
            crate::runtime_db::input_evidence_snapshot::ExistingAdmissionInputProof::prepare_from_task_stop_message_tx(
                tx,input,&selected.original_cleanup_view(&prepared.descriptor)?,&original_task_proof)?
        };
        let queue = QueueEntryRecord {
            message_id: command.plan.message.id.clone(),
            agent_id: scope.agent_id.clone(),
            priority: command.plan.message.priority.clone(),
            status: QueueEntryStatus::Queued,
            created_at: command.plan.message.created_at,
            updated_at: command.plan.message.created_at,
        };
        let previous: Option<(String, String)> = tx
            .query_row(
                "SELECT agent_id,status FROM queue_entries WHERE message_id=?1",
                [&queue.message_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        anyhow::ensure!(
            previous
                .as_ref()
                .is_none_or(|(owner, status)| owner == &scope.agent_id
                    && matches!(status.as_str(), "queued" | "interrupted")),
            "Stop Result cannot requeue a foreign, claimed or terminal input"
        );
        let predicted = predicted_trigger_wait_tx(tx, scope, &command.plan.message, &queue)?;
        let waits: Vec<_> = predicted.into_iter().collect();
        let mut work_keys = crate::runtime_db::work_snapshot::work_wait_write_keys_tx(tx, &waits)?;
        if let Some(work) = &command.plan.message.work_item_id {
            work_keys.insert(WorkKey::new(WorkFamily::Work, work));
        }
        if mode == stops::TaskStopPhaseInstallMode::Current {
            tasks::preflight_task_write_snapshot_with_budget_tx(
                tx,
                &original_task_proof,
                request,
                ledger,
            )?
            .require_current()?;
        }
        let work_proof = crate::runtime_db::work_snapshot::prepare_original_work_write_tx(
            tx, scope, &work_keys,
        )?;
        crate::runtime_db::work_snapshot::preflight_work_write_snapshot_tx(
            tx,
            &work_proof,
            work_request,
        )?
        .require_current()?;
        let detached = match &prepared.memory {
            Some(crate::runtime_db::dispatch_memory::DispatchMemoryIntent::Deferred {
                binding,
                frozen,
            }) => {
                let token = crate::runtime_db::dispatch_memory::prepare_detached_memory_tx(
                    tx,
                    &work_proof,
                    &prepared.descriptor,
                    frozen,
                )?
                .context("Stop Result Deferred omitted actual StartedTurn")?;
                crate::runtime_db::dispatch_memory::validate_detached_binding(&token, binding)?;
                Some(token)
            }
            _ => None,
        };
        let old = agent_state_tx(tx, &scope.agent_id)?
            .context("Stop Result actual owner State missing")?;
        let mut next = old.clone();
        next.pending = old
            .pending
            .checked_add(usize::from(previous.is_none()))
            .context("Stop Result pending overflow")?;
        let state = AgentStateMutation {
            expected: Some(Box::new(old)),
            record: Box::new(next),
        };
        validate_agent_state_mutation_tx(tx, Some(&state))?;
        let mut writer = crate::runtime_db::scoped_input_writes::ScopedInputWriter::new(
            tx,
            Some(scope),
            Some(&input),
        );
        let mut triggered = trigger_wait_and_enqueue_scoped_at_tx(
            tx,
            &mut writer,
            &command.plan.message,
            &queue,
            command.plan.message.created_at,
        )?;
        let (actual_result_ids, pending_changed) = if let Some(pending_command) = pending_command {
            let pending_ack = pending_command.execute_original_task_cleanup(
                cleanup.as_ref().context("Stop pending cleanup missing")?,
            )?;
            let result::TaskResultWriteOutcome::Changed(changed) = pending_ack.outcome else {
                anyhow::bail!("Stop pending Result returned another operation")
            };
            (pending_ack.actual_result_ids, changed)
        } else {
            (BTreeSet::new(), false)
        };
        apply_agent_state_mutation_tx(tx, Some(&state))?;
        let mut index = Vec::new();
        if triggered.message_inserted {
            index.push(RuntimeIndexChange::for_message(&triggered.message));
        }
        let mut effects = PostCommitEffects {
            agent_state: Some(state),
            messages: vec![triggered.message.clone()],
            queued_messages: vec![triggered.message.clone()],
            wait_condition_writes: triggered.take_wait_writes(),
            notify_scheduler: true,
            ..Default::default()
        };
        effects.task_write_keys.extend(
            actual_result_ids
                .iter()
                .map(|id| TaskKey::new(TaskFamily::ResultSettlement, id)),
        );
        let mut value = finish_transition_with_writer_tx(
            tx,
            &mut writer,
            true,
            &scope.agent_id,
            &[],
            &index,
            None,
            effects,
        )?;
        value.applied |= pending_changed || triggered.applied();
        for event in triggered.audit_events {
            value
                .effects
                .audit_events
                .push(super::AuditEventAck::new(event)?);
        }
        let actual_work: BTreeSet<_> = value
            .effects
            .wait_condition_writes
            .wait_ids
            .iter()
            .map(|id| WorkKey::new(WorkFamily::Wait, id))
            .collect();
        let final_state =
            agent_state_tx(tx, &scope.agent_id)?.context("Stop Result final State missing")?;
        let work = crate::runtime_db::work_snapshot::register_work_writes_tx(
            tx,
            &work_proof,
            &actual_work,
            &BTreeSet::new(),
            &final_state,
            work_request,
        )?;
        value.effects.work_input_preparation = Some(WorkInputPreparation {
            scope: scope.clone(),
            work_revision: work.delta.revision,
            owning_roots: work.owning_input_roots,
            completion_heads: work
                .delta
                .coverage
                .latest_results
                .iter()
                .filter_map(|(id, head)| head.clone().map(|head| (id.clone(), head)))
                .collect(),
        });
        value.effects.work_delta = Some(work.delta);
        if let Some(token) = detached {
            if !actual_work.is_empty() {
                let mut refs = prepared.memory.as_ref().expect("Deferred").input_roots();
                refs.insert(
                    crate::runtime::resident_input_evidence::InputEvidenceKey::new(
                        crate::runtime::resident_input_evidence::InputEvidenceFamily::Message,
                        &command.plan.message.id,
                    ),
                );
                if let Some(work) = &value.effects.work_input_preparation {
                    refs.extend(work.owning_roots.iter().cloned());
                }
                crate::runtime_db::dispatch_memory::record_detached_memory_tx(
                    token,
                    actual_work.clone(),
                    refs,
                )?;
            }
        }
        let message_seq = triggered
            .message
            .message_seq
            .context("Stop Result actual Message omitted assigned sequence")?;
        let (task_proof, sparse) = if let Some(cleanup) = cleanup {
            if mode == stops::TaskStopPhaseInstallMode::Current {
                (
                    Some(cleanup.into_task_write_proof(tx, &actual_result_ids)?),
                    None,
                )
            } else {
                (
                    None,
                    Some(tasks::register_original_task_result_cleanup_tx(
                        tx,
                        cleanup,
                        &value.effects.task_write_keys,
                    )?),
                )
            }
        } else if mode == stops::TaskStopPhaseInstallMode::Current {
            (Some(original_task_proof), None)
        } else {
            (None, None)
        };
        let actual = stops::acknowledge_task_stop_result_tx(
            selected,
            stops::TaskStopResultOutcome::Delivered {
                message_id: command.plan.message.id.clone(),
                message_seq,
                result_identity: pending.map(|pending| pending.result_identity),
            },
        )?;
        if let Some(proof) = task_proof {
            let facts = tasks::register_task_writes_with_stop_result_observation_tx(
                tx,
                &proof,
                &value.effects.task_write_keys,
                &final_state,
                request,
                ledger,
                &actual,
            )?;
            value.effects.task_delta = Some(facts.delta);
            value.effects.task_delta_requires_prepared_domain = true;
        }
        let invalidation = sparse.and_then(|ack| ack.invalidation).map(|change| {
            stops::TaskStopDomainInvalidation {
                base_revision: change.base_revision,
                revision: change.revision,
            }
        });
        if let Some(current) = original_current {
            value.effects.current_read_writes = Some(current.finish_with_audit_acks(
                &value.effects.audit_events,
                |visit| {
                    crate::runtime_db::current_read_writes::visit_effects(&value.effects, visit)
                },
            )?);
        }
        if let Some(native) = native_input {
            native.finish_delta_tx(tx, &mut value.effects.input_evidence_delta)?;
        }
        (value, actual, invalidation)
    };
    let invalidation = if value.effects.task_delta.is_some() {
        None
    } else if sparse_invalidation.is_some() {
        sparse_invalidation
    } else {
        tasks::invalidate_task_scope_for_stop_progress_tx(tx, actual.actual())?
    };
    value.applied |= actual.actual().changed();
    let mut ack = actual.actual().ack(invalidation, mode);
    ack.result = Some(actual.result_ack().clone());
    let mut install_keys =
        crate::runtime_db::input_recovery_install::InputMutationInstallKeys::from_effects(
            scope,
            &value.effects,
        )?;
    if let Some(work) = &value.effects.work_input_preparation {
        install_keys
            .input_roots
            .extend(work.owning_roots.iter().cloned());
        install_keys.completion_brief_ids.extend(
            work.completion_heads
                .values()
                .map(|head| head.brief_id.clone()),
        );
    }
    install_keys.validate()?;
    let outcome = InputMutationOutcome {
        result: InputMutationResult::TaskStopPhase { ack: Box::new(ack) },
        applied: value.applied,
        delivery_receipt: None,
        scopes: vec![InputMutationScopeOutcome {
            scope: scope.clone(),
            install_keys,
            audit_events: super::AuditEventAck::clone_batch(&value.effects.audit_events)?,
            notify_memory_index: value.effects.notify_memory_index,
            notify_scheduler: value.effects.notify_scheduler,
        }],
    };
    if let Some(base) = &prepared.auto_base_descriptor {
        crate::runtime_db::dispatch_memory::insert_original_auto_memory_tx(
            tx,
            base,
            &prepared.descriptor,
            prepared
                .memory
                .as_ref()
                .context("automatic Stop Result omitted intent")?,
        )?;
    }
    value.effects.fault = command.fault;
    inject_fault(command.fault, TransitionFaultPoint::BeforeCommit)?;
    let receipt = insert_input_mutation_receipt_tx(
        tx,
        &prepared.descriptor,
        &outcome,
        command.plan.message.created_at,
    )?;
    Ok(InputMutationExecution::Committed { value, receipt })
}
