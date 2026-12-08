//! Closed Timer commands preserve their original merge/new-wake branch.
use super::*;
use crate::runtime::{
    input_evidence_budget::InputEvidenceBudgetLedger,
    resident_scheduling::{
        CanonicalSchedulingFact, SchedulingCaptureRequest, SchedulingFamily, SchedulingKey,
        SchedulingWakeStatus,
    },
};
use crate::runtime_db::{
    scheduling_snapshot as scheduling, TimerCancel, TimerFire, TimerWakeRecord,
};

#[derive(Debug, serde::Serialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub(crate) enum PreparedTimerTransition {
    Create {
        record: crate::types::TimerRecord,
        #[serde(skip)]
        fault: Option<TransitionFaultPoint>,
    },
    Fire {
        command: Box<TimerFire>,
        pending: Option<TimerWakeRecord>,
        #[serde(skip)]
        fault: Option<TransitionFaultPoint>,
    },
    Cancel {
        command: Box<TimerCancel>,
        pending: Option<TimerWakeRecord>,
        #[serde(skip)]
        fault: Option<TransitionFaultPoint>,
    },
    Reschedule {
        expected: Box<crate::types::TimerRecord>,
        record: Box<crate::types::TimerRecord>,
        changed_at: chrono::DateTime<chrono::Utc>,
        #[serde(skip)]
        fault: Option<TransitionFaultPoint>,
    },
    EditContent {
        expected: Box<crate::types::TimerRecord>,
        record: Box<crate::types::TimerRecord>,
        #[serde(skip)]
        fault: Option<TransitionFaultPoint>,
    },
}
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum TimerMutationOutcome {
    Created {
        record: crate::types::TimerRecord,
    },
    Fired {
        result: crate::runtime_db::TimerFireResult,
    },
    Cancelled {
        result: crate::runtime_db::TimerCancelResult,
    },
    Rescheduled {
        record: crate::types::TimerRecord,
    },
    ContentEdited {
        record: crate::types::TimerRecord,
    },
}
impl PreparedTimerTransition {
    pub(crate) fn create(
        record: crate::types::TimerRecord,
        fault: Option<TransitionFaultPoint>,
    ) -> Self {
        Self::Create { record, fault }
    }
    pub(crate) fn fire(
        command: TimerFire,
        pending: Option<TimerWakeRecord>,
        fault: Option<TransitionFaultPoint>,
    ) -> Self {
        Self::Fire {
            command: Box::new(command),
            pending,
            fault,
        }
    }
    pub(crate) fn cancel(
        command: TimerCancel,
        pending: Option<TimerWakeRecord>,
        fault: Option<TransitionFaultPoint>,
    ) -> Self {
        Self::Cancel {
            command: Box::new(command),
            pending,
            fault,
        }
    }
    pub(super) fn agent_id(&self) -> &str {
        &self.record().agent_id
    }
    fn record(&self) -> &crate::types::TimerRecord {
        match self {
            Self::Create { record, .. } => record,
            Self::Fire { command, .. } => &command.record,
            Self::Cancel { command, .. } => &command.record,
            Self::Reschedule { record, .. } | Self::EditContent { record, .. } => record,
        }
    }
    pub(super) fn new_wake(&self) -> Option<(&MessageEnvelope, &QueueEntryRecord)> {
        match self {
            Self::Fire {
                command,
                pending: None,
                ..
            } => Some((&command.message, &command.queue_entry)),
            _ => None,
        }
    }
    pub(super) fn cancellation_waits_tx(
        &self,
        tx: &rusqlite::Transaction<'_>,
    ) -> Result<Option<Vec<crate::types::WaitConditionRecord>>> {
        match self {
            Self::Cancel { command, .. } => {
                repositories::timer_cancellation_waits_tx(tx, &command.record).map(Some)
            }
            _ => Ok(None),
        }
    }

    pub(super) fn queue_write_address(&self) -> Option<&str> {
        match self {
            Self::Fire {
                command,
                pending: None,
                ..
            } => Some(&command.queue_entry.message_id),
            Self::Cancel {
                pending: Some(wake),
                ..
            } => Some(&wake.message_id),
            _ => None,
        }
    }
    pub(super) fn validate(&self, scope: &InputEvidenceScope) -> Result<()> {
        anyhow::ensure!(
            self.agent_id() == scope.agent_id && !self.record().id.is_empty(),
            "Timer command namespace differs"
        );
        match self {
            Self::Create { record, .. } => anyhow::ensure!(
                record.status == crate::types::TimerStatus::Active && record.fire_count == 0,
                "Timer creation is not a fresh Active timer"
            ),
            Self::Fire {
                command, pending, ..
            } => {
                anyhow::ensure!(
                    command.expected.agent_id == scope.agent_id
                        && command.expected.id == command.record.id
                        && command.message.agent_id == scope.agent_id
                        && command.queue_entry.agent_id == scope.agent_id
                        && command.queue_entry.message_id == command.message.id
                        && command.agent_state.0.id == scope.agent_id
                        && command.agent_state.1.id == scope.agent_id,
                    "Timer fire targets differ from primary scope"
                );
                anyhow::ensure!(
                    matches!(&command.message.origin,crate::types::MessageOrigin::Timer {timer_id} if timer_id==&command.record.id)
                        && command.message.kind == crate::types::MessageKind::TimerTick
                        && command.queue_entry.status == QueueEntryStatus::Queued,
                    "Timer fire has another wake source"
                );
                validate_dispatch_preserved(&command.agent_state.0, &command.agent_state.1)?;
                validate_pending(pending, &command.record.id)?;
            }
            Self::Cancel {
                command, pending, ..
            } => {
                anyhow::ensure!(
                    command.expected.agent_id == scope.agent_id
                        && command.expected.id == command.record.id
                        && command
                            .agent_state
                            .as_ref()
                            .is_none_or(|(a, b)| a.id == scope.agent_id && b.id == scope.agent_id),
                    "Timer cancellation namespace differs"
                );
                if let Some((expected, record)) = &command.agent_state {
                    validate_dispatch_preserved(expected, record)?;
                }
                validate_pending(pending, &command.record.id)?;
                anyhow::ensure!(
                    command.agent_state.is_some() == pending.is_some(),
                    "Timer cancellation State differs from frozen pending branch"
                );
            }
            Self::Reschedule {
                expected, record, ..
            } => {
                use crate::types::TimerStatus::{Active, Paused};
                anyhow::ensure!(
                    matches!(
                        (&expected.status, &record.status),
                        (Active, Paused) | (Paused, Active)
                    ),
                    "Timer reschedule must change live status"
                );
                let mut unchanged = (**record).clone();
                unchanged.status = expected.status.clone();
                unchanged.next_fire_at = expected.next_fire_at;
                unchanged.paused_remaining_ms = expected.paused_remaining_ms;
                unchanged.schedule_generation = expected.schedule_generation;
                anyhow::ensure!(
                    &unchanged == expected.as_ref(),
                    "Timer reschedule altered identity, schedule, or history"
                );
                let valid = match record.status {
                    Paused => {
                        expected.schedule_generation.checked_add(1)
                            == Some(record.schedule_generation)
                            && record.next_fire_at.is_none()
                            && record.paused_remaining_ms.is_some() == record.calendar.is_none()
                    }
                    Active => {
                        expected.schedule_generation == record.schedule_generation
                            && record.next_fire_at.is_some()
                            && record.paused_remaining_ms.is_none()
                    }
                    _ => false,
                };
                anyhow::ensure!(valid, "Timer reschedule data differs from its status");
            }
            Self::EditContent {
                expected, record, ..
            } => {
                let mut unchanged = record.as_ref().clone();
                unchanged.content.clone_from(&expected.content);
                anyhow::ensure!(
                    &unchanged == expected.as_ref() && record.content != expected.content,
                    "Timer content edit must change content only"
                );
            }
        }
        Ok(())
    }
    pub(super) fn execute_tx(
        &self,
        tx: &Transaction<'_>,
        db: &RuntimeDb,
        _scheduling: &SchedulingTransaction<'_, '_>,
        scope: &InputEvidenceScope,
        work: &crate::runtime_db::work_snapshot::WorkDomainLoadRequest,
        tasks: &crate::runtime_db::task_snapshot::TaskDomainLoadRequest,
        ledger: &InputEvidenceBudgetLedger,
        memory: Option<&mut crate::runtime_db::dispatch_memory::DispatchMemoryTransactionBudget>,
    ) -> Result<(TransitionCommit, InputMutationResult)> {
        let mut value = TransitionCommit::default();
        let outcome = match self {
            Self::Create { record, fault } => {
                inject_fault(*fault, TransitionFaultPoint::AfterValidation)?;
                repositories::upsert_timer_tx(tx, record)?;
                value.applied = true;
                value.effects.fault = *fault;
                value
                    .effects
                    .scheduling_write_keys
                    .insert(timer_selector(&record.id));
                let actual = repositories::timer_tx(tx, &record.id)?
                    .context("Timer creation ACK missing")?;
                value.effects.timers.push(actual.clone());
                inject_fault(*fault, TransitionFaultPoint::AfterCanonicalWrites)?;
                TimerMutationOutcome::Created { record: actual }
            }
            Self::Fire {
                command,
                pending,
                fault,
            } => {
                let mut actual_audits = Vec::new();
                let ack = db.timers().fire_with_wait_tx(
                    tx,
                    command,
                    *fault,
                    Some((scope, work, tasks, ledger)),
                    true,
                    &mut value.effects.wait_condition_writes,
                    &mut actual_audits,
                    memory,
                )?;
                for event in actual_audits {
                    value
                        .effects
                        .audit_events
                        .push(super::AuditEventAck::new(event)?);
                }
                value.applied = ack.record.advanced;
                value.effects.input_evidence_delta = ack.input_delta;
                value.effects.work_delta = ack.work_delta;
                value.effects.task_delta = ack.task_delta;
                value.effects.task_delta_requires_prepared_domain = true;
                value.effects.agent_state = ack.agent_state;
                if ack.record.advanced {
                    value.effects.fault = *fault;
                    value.effects.timers.push(
                        repositories::timer_tx(tx, &command.record.id)?
                            .context("Timer fire ACK missing")?,
                    );
                    value
                        .effects
                        .scheduling_write_keys
                        .insert(timer_selector(&command.record.id));
                }
                if ack.record.wake_created {
                    anyhow::ensure!(pending.is_none(), "Timer merge unexpectedly created a wake");
                    value
                        .effects
                        .scheduling_write_keys
                        .insert(wake_selector(&command.record.id, &command.message.id));
                    let message = ack
                        .record
                        .message
                        .as_ref()
                        .context("Timer wake ACK has no Message")?;
                    value.effects.messages.push(message.clone());
                    value.effects.queued_messages.push(message.clone());
                    value.effects.notify_scheduler = true;
                }
                TimerMutationOutcome::Fired { result: ack.record }
            }
            Self::Cancel {
                command,
                pending,
                fault,
            } => {
                inject_fault(*fault, TransitionFaultPoint::AfterValidation)?;
                let mut result = db.timers().cancel_tx(tx, command, Some(scope))?;
                value.applied = result.cancelled;
                value.effects = Box::new(std::mem::take(&mut result.effects));
                if result.cancelled {
                    value.effects.fault = *fault;
                    value
                        .effects
                        .scheduling_write_keys
                        .insert(timer_selector(&command.record.id));
                    if let Some(wake) = pending {
                        value
                            .effects
                            .scheduling_write_keys
                            .insert(wake_selector(&wake.timer_id, &wake.message_id));
                    }
                    value.effects.timers.push(
                        repositories::timer_tx(tx, &command.record.id)?
                            .context("Timer cancel ACK missing")?,
                    );
                    if let Some(id) = &result.dropped_message_id {
                        value.effects.removed_queue_message_ids.push(id.clone());
                    }
                    if let Some((expected, _)) = &command.agent_state {
                        let actual = crate::runtime_db::context_inputs::ContextDurableRead::new(
                            tx,
                            &scope.agent_id,
                        )
                        .scope_facts()?
                        .into_owned_state()?
                        .context("Timer cancel State ACK missing")?;
                        value.effects.agent_state = Some(AgentStateMutation {
                            expected: Some(Box::new(expected.clone())),
                            record: Box::new(actual),
                        });
                    }
                }
                inject_fault(*fault, TransitionFaultPoint::AfterCanonicalWrites)?;
                TimerMutationOutcome::Cancelled { result }
            }
            Self::Reschedule {
                record,
                changed_at,
                fault,
                ..
            } => {
                inject_fault(*fault, TransitionFaultPoint::AfterValidation)?;
                repositories::reschedule_timer_tx(tx, record, *changed_at)?;
                value.applied = true;
                value.effects.fault = *fault;
                value
                    .effects
                    .scheduling_write_keys
                    .insert(timer_selector(&record.id));
                let actual = repositories::timer_tx(tx, &record.id)?
                    .context("Timer reschedule ACK missing")?;
                value.effects.timers.push(actual.clone());
                inject_fault(*fault, TransitionFaultPoint::AfterCanonicalWrites)?;
                TimerMutationOutcome::Rescheduled { record: actual }
            }
            Self::EditContent { record, fault, .. } => {
                inject_fault(*fault, TransitionFaultPoint::AfterValidation)?;
                repositories::edit_timer_content_tx(tx, record)?;
                value.applied = true;
                value.effects.fault = *fault;
                value
                    .effects
                    .scheduling_write_keys
                    .insert(timer_selector(&record.id));
                let actual = repositories::timer_tx(tx, &record.id)?
                    .context("Timer content edit ACK missing")?;
                value.effects.timers.push(actual.clone());
                inject_fault(*fault, TransitionFaultPoint::AfterCanonicalWrites)?;
                TimerMutationOutcome::ContentEdited { record: actual }
            }
        };
        Ok((
            value,
            InputMutationResult::Timer {
                outcome: Box::new(outcome),
            },
        ))
    }
    pub(super) fn fault(&self) -> Option<TransitionFaultPoint> {
        match self {
            Self::Create { fault, .. }
            | Self::Fire { fault, .. }
            | Self::Cancel { fault, .. }
            | Self::Reschedule { fault, .. }
            | Self::EditContent { fault, .. } => *fault,
        }
    }
}
fn validate_dispatch_preserved(expected: &AgentState, record: &AgentState) -> Result<()> {
    anyhow::ensure!(
        record.current_run_id == expected.current_run_id
            && record.current_turn_id == expected.current_turn_id
            && record.current_execution_binding == expected.current_execution_binding
            && record.turn_index == expected.turn_index,
        "Timer cannot start/change an actual dispatch binding"
    );
    Ok(())
}
fn validate_pending(pending: &Option<TimerWakeRecord>, timer: &str) -> Result<()> {
    anyhow::ensure!(
        pending.as_ref().is_none_or(|wake| wake.timer_id == timer
            && wake.status == crate::runtime_db::TimerWakeStatus::Pending
            && !wake.message_id.is_empty()),
        "invalid frozen pending wake"
    );
    Ok(())
}
pub(super) struct SchedulingTransaction<'tx, 'conn> {
    proof: scheduling::SchedulingWriteProof<'tx, 'conn>,
    fire_wake: bool,
}
impl SchedulingTransaction<'_, '_> {
    pub(super) fn fires_wake(&self) -> bool {
        self.fire_wake
    }
    pub(super) fn finish(
        self,
        tx: &Transaction<'_>,
        value: &mut TransitionCommit,
        queue_pending: Option<usize>,
        request: &scheduling::SchedulingDomainLoadRequest,
        memory: Option<&mut crate::runtime_db::dispatch_memory::DispatchMemoryTransactionBudget>,
    ) -> Result<()> {
        let state = if let Some(mutation) = &value.effects.agent_state {
            mutation.record.as_ref()
        } else {
            // No State write means the original State remains the ACK.
            // The finalizer compares it with canonical SQL before publishing.
            self.proof.state_before()?
        };
        let projected_state;
        let state = match queue_pending.filter(|pending| *pending != state.pending) {
            Some(pending) => {
                projected_state = AgentState {
                    pending,
                    ..state.clone()
                };
                &projected_state
            }
            None => state,
        };
        let facts = scheduling::register_scheduling_writes_with_memory_budget_tx(
            tx,
            &self.proof,
            &value.effects.scheduling_write_keys,
            state,
            request,
            memory,
        )?;
        value.effects.scheduling_delta_requires_prepared_domain = facts.requires_prepared_domain;
        value.effects.scheduling_delta = Some(Box::new(facts.delta));
        Ok(())
    }
}
pub(super) fn prepare_tx<'tx, 'conn>(
    tx: &'tx Transaction<'conn>,
    prepared: &PreparedInputTransition,
    scope: &InputEvidenceScope,
    request: &scheduling::SchedulingDomainLoadRequest,
    ledger: &InputEvidenceBudgetLedger,
    mut memory: Option<&mut crate::runtime_db::dispatch_memory::DispatchMemoryTransactionBudget>,
) -> Result<Option<SchedulingTransaction<'tx, 'conn>>> {
    let (timer, queue_claim, terminal_queue) = match prepared.command.as_ref() {
        InputTransitionCommand::Timer(timer) => (Some(timer), None, None),
        InputTransitionCommand::Queue(queue) => {
            let record = queue_mutation_record(&queue.command.mutation);
            let terminal = matches!(
                record.status,
                QueueEntryStatus::Processed
                    | QueueEntryStatus::Aborted
                    | QueueEntryStatus::Dropped
                    | QueueEntryStatus::Quarantined
            );
            if queue.timer_wake_claim.is_none() && !terminal {
                return Ok(None);
            }
            (
                None,
                queue.timer_wake_claim.as_ref(),
                terminal.then_some(record),
            )
        }
        InputTransitionCommand::QueueHeadNoProgress { command, .. } => {
            (None, None, Some(&command.quarantined))
        }
        _ => return Ok(None),
    };
    let terminal_timer = terminal_queue
        .map(|queue| terminal_queue_timer_tx(tx, scope, &queue.message_id))
        .transpose()?
        .flatten();
    let Some(id) = timer
        .map(|timer| timer.record().id.as_str())
        .or_else(|| queue_claim.map(|claim| claim.timer_id.as_str()))
        .or_else(|| terminal_timer.as_deref())
    else {
        return Ok(None);
    };
    let timer_key = timer_selector(id);
    let mut keys = BTreeSet::from([timer_key.clone()]);
    let mut proof = scheduling::prepare_scheduling_write_with_memory_budget_tx(
        tx,
        scope,
        &keys,
        request,
        ledger,
        memory.as_deref_mut(),
    )?;
    let mut fire_wake = false;
    if let Some(timer) = timer {
        timer.validate(scope)?;
        match timer {
            PreparedTimerTransition::Create { .. } => anyhow::ensure!(
                proof.fact_before(&timer_key).is_none(),
                "Timer creation ID already exists"
            ),
            PreparedTimerTransition::Reschedule { expected, .. } => anyhow::ensure!(
                matches!(proof.fact_before(&timer_key), Some(CanonicalSchedulingFact::Timer(actual)) if actual == expected.as_ref()),
                "Timer reschedule compare-and-swap mismatch"
            ),
            PreparedTimerTransition::EditContent { expected, .. } => anyhow::ensure!(
                matches!(proof.fact_before(&timer_key), Some(CanonicalSchedulingFact::Timer(actual)) if actual == expected.as_ref()),
                "Timer content edit compare-and-swap mismatch"
            ),
            PreparedTimerTransition::Fire {
                command, pending, ..
            } => {
                if matches!(proof.fact_before(&timer_key),Some(CanonicalSchedulingFact::Timer(actual)) if actual==&command.expected&&actual.status==crate::types::TimerStatus::Active)
                {
                    verify_pending_presence(tx, id, pending)?;
                    fire_wake = pending.is_none();
                    let message = pending
                        .as_ref()
                        .map_or(command.message.id.as_str(), |w| w.message_id.as_str());
                    keys.insert(wake_selector(id, message));
                    if fire_wake {
                        verify_queue_owned_tx(tx, scope, &command.queue_entry.message_id)?;
                    }
                }
            }
            PreparedTimerTransition::Cancel {
                command, pending, ..
            } => {
                if matches!(proof.fact_before(&timer_key),Some(CanonicalSchedulingFact::Timer(actual)) if actual==&command.expected&&actual.status.is_live())
                {
                    verify_pending_presence(tx, id, pending)?;
                    if let Some(wake) = pending {
                        keys.insert(wake_selector(id, &wake.message_id));
                        verify_queue_owned_tx(tx, scope, &wake.message_id)?;
                    }
                }
            }
        }
    }
    if let Some(claim) = queue_claim {
        keys.insert(wake_selector(&claim.timer_id, &claim.message_id));
    }
    if let (Some(queue), Some(timer)) = (terminal_queue, terminal_timer.as_deref()) {
        keys.insert(wake_selector(timer, &queue.message_id));
    }
    scheduling::reserve_scheduling_write_keys_tx(
        tx,
        &mut proof,
        &keys,
        request,
        memory.as_deref_mut(),
    )?;
    if let Some(pending) = timer.and_then(|timer| match timer {
        PreparedTimerTransition::Fire { pending, .. }
        | PreparedTimerTransition::Cancel { pending, .. } => pending.as_ref(),
        _ => None,
    }) {
        if let Some(CanonicalSchedulingFact::TimerWake(actual)) =
            proof.fact_before(&wake_selector(id, &pending.message_id))
        {
            anyhow::ensure!(
                actual.status == SchedulingWakeStatus::Pending
                    && actual.fire_count == pending.fire_count
                    && actual.created_at == pending.created_at
                    && actual.updated_at == pending.updated_at
                    && actual.incorporated_at == pending.incorporated_at
                    && actual.cancelled_at == pending.cancelled_at,
                "frozen pending wake changed"
            );
        }
    }
    Ok(Some(SchedulingTransaction { proof, fire_wake }))
}

fn timer_selector(id: &str) -> SchedulingKey {
    SchedulingKey::new(SchedulingFamily::Timer, id)
}

fn wake_selector(timer: &str, message: &str) -> SchedulingKey {
    SchedulingKey::wake(timer, message)
}

fn terminal_queue_timer_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    message: &str,
) -> Result<Option<String>> {
    let mut statement = tx.prepare(
        "SELECT w.timer_id FROM timer_wakes w JOIN timers t ON t.timer_id=w.timer_id
         WHERE w.message_id=?1 AND t.agent_id=?2 AND w.status='pending'",
    )?;
    let timers = statement
        .query_map(rusqlite::params![message, scope.agent_id], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    anyhow::ensure!(timers.len() <= 1, "Queue has multiple pending Timer wakes");
    Ok(timers.into_iter().next())
}

fn verify_pending_presence(
    tx: &Transaction<'_>,
    timer: &str,
    pending: &Option<TimerWakeRecord>,
) -> Result<()> {
    let (count,exact):(usize,bool)=tx.query_row("SELECT COUNT(*),COALESCE(MAX(message_id=?2 AND fire_count=?3),0) FROM timer_wakes WHERE timer_id=?1 AND status='pending'",rusqlite::params![timer,pending.as_ref().map(|w|w.message_id.as_str()),pending.as_ref().map(|w|w.fire_count)],|r|Ok((r.get(0)?,r.get(1)?)))?;
    anyhow::ensure!(
        if pending.is_some() {
            count == 1 && exact
        } else {
            count == 0
        },
        "Timer pending branch changed before business SQL"
    );
    Ok(())
}
fn verify_queue_owned_tx(tx: &Transaction<'_>, scope: &InputEvidenceScope, id: &str) -> Result<()> {
    let owned: bool = tx.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM queue_entries WHERE message_id=?1 AND agent_id<>?2)",
        rusqlite::params![id, scope.agent_id],
        |r| r.get(0),
    )?;
    anyhow::ensure!(owned, "Timer Queue target belongs to another scope");
    Ok(())
}
pub(super) fn default_request(
    work: &crate::runtime_db::work_snapshot::WorkDomainLoadRequest,
) -> scheduling::SchedulingDomainLoadRequest {
    scheduling::SchedulingDomainLoadRequest {
        capture: SchedulingCaptureRequest::current(),
        record_limit: work.record_limit,
        byte_limit: work.byte_limit,
    }
}
