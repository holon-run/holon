//! Same-transaction observations of an Attempt's actual canonical Turn closure.
//! A Message/Attempt turn_id alone remains only a preallocated/replay hint.
use super::*;
use crate::domain::execution_protocol::{
    AdmittedFences, ExecutionAttemptState, ExecutionSource, ExecutionSourceIdentity,
    StoredExecutionBinding,
};
use crate::runtime_db::RuntimeDb;
use crate::types::{
    AdmissionContext, AgentMessageDeliveryState, AgentState, AgentStatus, AuthorityClass,
    MessageDeliverySurface, MessageKind, MessageOrigin, QueueEntryRecord, QueueEntryStatus,
    TaskRecord, TurnTerminalKind,
};
use holon_domain::task_result_settlement::TaskResultSettlementState;

#[path = "input_evidence_closed_claim.rs"]
mod closed_claim;

fn isolated_delivery_hint_tx(
    tx: &Transaction<'_>,
    attempt: &ExecutionAttempt,
    message: &MessageEnvelope,
) -> Result<bool> {
    if attempt.turn_id.is_some() || !attempt.has_agent_lifecycle_binding() {
        return Ok(false);
    }
    let Some(delivery) =
        crate::runtime_db::agent_message_delivery::delivery_by_message_id_tx(tx, &message.id)?
    else {
        return Ok(false);
    };
    // Claim already bound and dispatched this exact delivery in the original
    // transaction. Its foreign caller's Turn hint is not a target assignment.
    Ok(delivery.state == AgentMessageDeliveryState::Dispatched
        && delivery.activation_id.as_deref() == Some(attempt.attempt_id.as_str())
        && delivery.turn_id.is_none()
        && crate::runtime::legacy_cross_agent_caller_bindings_match(message, &delivery))
}

/// A durable plain-delivery Claim deliberately has no ingress Turn hint.
/// Prove that omission without resolving the discarded hint or reclassifying the message.
fn discarded_plain_delivery_hint_tx(
    tx: &Transaction<'_>,
    scope: Option<&InputEvidenceScope>,
    attempt: &ExecutionAttempt,
    message: &MessageEnvelope,
) -> Result<bool> {
    let Some(scope) = scope else { return Ok(false) };
    if scope.agent_id != attempt.agent_id
        || attempt.turn_id.is_some()
        || !attempt.has_agent_lifecycle_binding()
        || attempt.source_message_id.as_deref() != Some(message.id.as_str())
        || !matches!(&attempt.source.identity, ExecutionSourceIdentity::QueueMessage { message_id }
            if message_id == &message.id)
    {
        return Ok(false);
    }
    let Some(decision) =
        crate::runtime_db::queue_source::prior_plain_delivery_tx(tx, scope, message)?
    else {
        return Ok(false);
    };
    plain_delivery_claim_matches_tx(tx, scope, attempt, &decision.activation_id)
}

fn plain_delivery_claim_matches_tx(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    attempt: &ExecutionAttempt,
    original_attempt_id: &str,
) -> Result<bool> {
    let mut id = attempt.attempt_id.clone();
    let mut predecessor = attempt.recovery_of_attempt_id.clone();
    let mut seen = BTreeSet::new();
    while seen.insert(id.clone()) {
        if id == original_attempt_id {
            return Ok(predecessor.is_none());
        }
        let Some(prior_id) = predecessor else { break };
        let key = Key::new(Family::Attempt, &prior_id);
        if canonical_input::revision_on(tx, scope, &key)?.is_none() {
            break;
        }
        let Some(payload) = payload_on(tx, &scope.agent_id, &key)? else {
            break;
        };
        let prior: ExecutionAttempt = serde_json::from_str(&payload)?;
        if prior.agent_id != scope.agent_id
            || prior.attempt_id != prior_id
            || prior.source != attempt.source
            || prior.source_message_id != attempt.source_message_id
            || prior.binding != attempt.binding
            || prior.state != ExecutionAttemptState::Interrupted
        {
            break;
        }
        id = prior_id;
        predecessor = prior.recovery_of_attempt_id;
    }
    Ok(false)
}

pub(crate) enum PlainQueueSettlementTurn {
    NotPlain,
    NoStart,
    Started(String),
}

impl RuntimeDb {
    /// A discarded ingress hint cannot identify the terminal Turn. Only the
    /// actual Start of this exact plain Claim (or its replay) can do so.
    pub(crate) fn plain_queue_settlement_turn(
        &self,
        attempt: &ExecutionAttempt,
        message: &MessageEnvelope,
    ) -> Result<PlainQueueSettlementTurn> {
        use PlainQueueSettlementTurn::*;
        if !attempt.has_agent_lifecycle_binding()
            || !matches!(&attempt.source.identity, ExecutionSourceIdentity::QueueMessage { message_id }
                if message_id == &message.id)
        {
            return Ok(NotPlain);
        }
        self.with_read(|conn| {
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Deferred)?;
            let Some(scope) =
                crate::runtime_db::input_evidence_writes::current_input_evidence_scopes_tx(
                    &tx,
                    &BTreeSet::from([attempt.agent_id.clone()]),
                )?
                .pop()
            else {
                return Ok(NotPlain);
            };
            let Some(decision) =
                crate::runtime_db::queue_source::prior_plain_delivery_tx(&tx, &scope, message)?
            else {
                return Ok(NotPlain);
            };
            ensure!(
                attempt.source_message_id.as_deref() == Some(message.id.as_str())
                    && canonical_input::revision_on(
                        &tx,
                        &scope,
                        &Key::new(Family::Attempt, &attempt.attempt_id)
                    )?
                    .is_some()
                    && plain_delivery_claim_matches_tx(
                        &tx,
                        &scope,
                        attempt,
                        &decision.activation_id
                    )?,
                "plain queue settlement does not descend from its original Claim"
            );
            let Some(state) = state_on(&tx, &scope.agent_id)? else {
                return Ok(NoStart);
            };
            let Some(binding) = state.current_execution_binding.as_ref().filter(|binding| {
                binding.activation_id.as_deref() == Some(attempt.attempt_id.as_str())
                    && binding.source_message_id == message.id
                    && binding.owner.as_ref() == Some(&attempt.turn_owner())
                    && state.current_turn_id.as_deref() == Some(binding.turn_id.as_str())
            }) else {
                return Ok(NoStart);
            };
            if !observed_turn(&tx, Some(&scope), &scope.agent_id, &binding.turn_id)? {
                return Ok(NoStart);
            }
            Ok(Started(binding.turn_id.clone()))
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ClosedClaimObservation {
    state: ExecutionAttemptState,
    outcome_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct AttemptTurnProof {
    source_message_id: Option<String>,
    source: ExecutionSource,
    binding: StoredExecutionBinding,
    fences: AdmittedFences,
    admitted_at: String,
    hint_turn_id: Option<String>,
    /// Empty is a verified claim-only observation, not missing metadata.
    pub(super) turn_keys: BTreeSet<Key>,
    /// Closed historical record, never permission to resume an unstarted claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    closed_claim: Option<ClosedClaimObservation>,
}
impl AttemptTurnProof {
    pub(super) fn equivalent(owner: &str, left: Option<&Self>, right: Option<&Self>) -> bool {
        match (left, right) {
            (None, None) => true,
            (Some(left), Some(right)) => {
                left.source_message_id == right.source_message_id
                    && left.source == right.source
                    && left.binding.matches_in_agent(&right.binding, owner)
                    && left.fences == right.fences
                    && left.admitted_at == right.admitted_at
                    && left.hint_turn_id == right.hint_turn_id
                    && left.turn_keys == right.turn_keys
                    && left.closed_claim == right.closed_claim
            }
            _ => false,
        }
    }

    pub(super) fn for_output(attempt: &ExecutionAttempt, turn_keys: BTreeSet<Key>) -> Self {
        Self {
            source_message_id: attempt.source_message_id.clone(),
            source: attempt.source.clone(),
            binding: (&attempt.binding).into(),
            fences: attempt.admitted_fences.clone(),
            admitted_at: attempt.admitted_at.clone(),
            hint_turn_id: attempt.turn_id.clone(),
            turn_keys,
            closed_claim: None,
        }
    }
    fn matches_attempt(&self, attempt: &ExecutionAttempt) -> bool {
        self.source_message_id == attempt.source_message_id
            && self.source == attempt.source
            && self.binding.matches_attempt(attempt)
            && self.fences == attempt.admitted_fences
            && self.admitted_at == attempt.admitted_at
            && self.closed_claim.as_ref().is_none_or(|closed| {
                attempt.state == closed.state
                    && attempt.run_id.is_none()
                    && attempt.terminal_outcome_id.as_ref() == Some(&closed.outcome_id)
            })
    }
}

fn canonical_turn(tx: &Transaction<'_>, agent: &str, turn_id: &str) -> Result<bool> {
    let record: Option<String> = tx
        .query_row(
            "SELECT payload_json FROM turn_records WHERE turn_id=?1",
            [turn_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(payload) = record else {
        return Ok(false);
    };
    let record: TurnRecord = serde_json::from_str(&payload)?;
    ensure!(
        record.agent_id == agent && record.turn_id == turn_id,
        "Attempt Turn has a different canonical scope"
    );
    Ok(true)
}
fn state_on(tx: &Transaction<'_>, agent: &str) -> Result<Option<AgentState>> {
    crate::runtime_db::repositories::projected_agent_state_on(tx, agent)
}
fn source_assignment(tx: &Transaction<'_>, attempt: &ExecutionAttempt) -> Result<Option<String>> {
    let Some(message) = &attempt.source_message_id else {
        return Ok(None);
    };
    let assignment: Option<(String, String)> = tx
        .query_row(
            "SELECT agent_id,turn_id FROM conversation_input_assignments WHERE message_id=?1",
            [message],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    assignment
        .map(|(agent, turn)| {
            ensure!(
                agent == attempt.agent_id,
                "Attempt source assignment belongs to another agent"
            );
            Ok(turn)
        })
        .transpose()
}

/// Provider recovery can consume a replay without attaching either batch.
/// The processed queue settlement publishes the per-message Outcome and
/// the next provider-recovery edge atomically with the completed replay.
/// Neither the immutable Message assignment nor the Wait outcome alone
/// identifies the replay Turn.
fn settled_batchless_replay_on(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    attempt: &ExecutionAttempt,
    source: &str,
    assigned: &str,
) -> Result<Option<(String, String)>> {
    let outcome_id = format!("outcome:message:{source}");
    if attempt.state != ExecutionAttemptState::Settled
        || !matches!(
            &attempt.source.identity,
            ExecutionSourceIdentity::RuntimeRecovery { recovery_id } if recovery_id == source
        )
        || attempt.terminal_outcome_id.as_deref() != Some(outcome_id.as_str())
    {
        return Ok(None);
    }

    let mut stmt = tx.prepare(
        "SELECT t.turn_id,t.payload_json,s.root_message_id,s.successor_message_id
           FROM turn_records t
           JOIN provider_recovery_successors s
             ON s.agent_id=t.agent_id AND s.source_turn_id=t.turn_id
          WHERE t.agent_id=?1 AND t.replay_source_turn_id=?2 AND t.trigger_message_id=?3
            AND t.identity_incarnation=?4 AND t.input_evidence_revision IS NOT NULL
            AND t.terminal_kind IN ('deferred_to_fallback','provider_failed_needs_recovery')
          LIMIT 2",
    )?;
    let rows = stmt
        .query_map(
            params![scope.agent_id, assigned, source, scope.identity_incarnation],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let [(turn_id, payload, root, successor)] = rows.as_slice() else {
        ensure!(rows.is_empty(), "ambiguous settled provider replay Turn");
        return Ok(None);
    };

    let turn: TurnRecord = serde_json::from_str(payload)?;
    if turn.idle_input_batch.is_some()
        || !turn.live_input_batches.is_empty()
        || !provider_replay::turn_matches_attempt_source(&turn, attempt)
        || !turn
            .replay
            .as_ref()
            .is_some_and(|replay| replay.prior_terminal.is_some())
    {
        return Ok(None);
    }
    let outcome_key = Key::new(Family::Outcome, &outcome_id);
    let successor_key = Key::new(Family::Message, successor);
    let turn_key = Key::new(Family::Turn, turn_id);
    for key in [&outcome_key, &successor_key, &turn_key] {
        if canonical_input::revision_on(tx, scope, key)?.is_none()
            || canonical_input::prune_revision_on(tx, scope, key)?.is_some()
        {
            return Ok(None);
        }
    }
    let outcome = crate::runtime_db::outcome_reads::decode_outcome_payload(
        &payload_on(tx, &scope.agent_id, &outcome_key)?
            .context("missing provider replay Outcome")?,
    )?;
    let message: MessageEnvelope = serde_json::from_str(
        &payload_on(tx, &scope.agent_id, &successor_key)?
            .context("missing settled provider successor")?,
    )?;
    use crate::runtime::provider_recovery::{continuity_sources, successor_budget_root};
    if outcome.outcome_id != outcome_id
        || outcome.attempt_id != attempt.attempt_id
        || !outcome.outcome.matches_binding(&attempt.binding)
        || message.agent_id != scope.agent_id
        || message.id != *successor
        || !matches!(continuity_sources(&message), Ok(Some((ref actual, ref input, kind)))
            if actual == turn_id && input == source
                && turn.terminal.as_ref().is_some_and(|terminal| terminal.kind == kind))
        || !matches!(successor_budget_root(&message), Ok(ref actual) if actual == root)
    {
        return Ok(None);
    }
    Ok(Some((turn_id.clone(), payload.clone())))
}

/// The immutable Message assignment names the original Turn; Attempt.turn_id
/// may be an unstamped ingress hint. Resolve the new Turn's exact input
/// activation and its persisted replay edge, never a sibling's Turn.
fn replay_turn_on(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    attempt: &ExecutionAttempt,
    assigned: &str,
) -> Result<Option<String>> {
    let (Some(prior_id), Some(source)) = (
        attempt.recovery_of_attempt_id.as_deref(),
        attempt.source_message_id.as_deref(),
    ) else {
        return Ok(None);
    };
    if prior_id == attempt.attempt_id
        || attempt
            .turn_id
            .as_deref()
            .is_some_and(|hint| hint != assigned)
    {
        return Ok(None);
    }
    let mut stmt = tx.prepare(
        "SELECT turn_id,payload_json FROM turn_records
         WHERE agent_id=?1 AND replay_source_turn_id=?2 AND trigger_message_id=?3
           AND identity_incarnation=?5 AND input_evidence_revision IS NOT NULL
           AND (json_extract(payload_json,'$.idle_input_batch.activation_id')=?4
                OR EXISTS (SELECT 1 FROM json_each(turn_records.payload_json,'$.live_input_batches') b
                            WHERE json_extract(b.value,'$.activation_id')=?4))
         LIMIT 2",
    )?;
    let candidates = stmt
        .query_map(
            params![
                attempt.agent_id,
                assigned,
                source,
                attempt.attempt_id,
                scope.identity_incarnation
            ],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let (actual, payload, batchless) = match candidates.as_slice() {
        [(actual, payload)] => (actual.clone(), payload.clone(), false),
        [] => {
            let Some((actual, payload)) =
                settled_batchless_replay_on(tx, scope, attempt, source, assigned)?
            else {
                return Ok(None);
            };
            (actual, payload, true)
        }
        _ => anyhow::bail!("ambiguous canonical replay Turn"),
    };
    let actual_turn: TurnRecord = serde_json::from_str(&payload)?;
    let original_key = Key::new(Family::Turn, assigned);
    let prior_key = Key::new(Family::Attempt, prior_id);
    for key in [&original_key, &prior_key] {
        ensure!(
            canonical_input::revision_on(tx, scope, key)?.is_some(),
            "replay predecessor lacks canonical incarnation membership"
        );
    }
    let original: TurnRecord = serde_json::from_str(
        &payload_on(tx, &attempt.agent_id, &original_key)?.context("missing replay source Turn")?,
    )?;
    let prior: ExecutionAttempt = serde_json::from_str(
        &payload_on(tx, &attempt.agent_id, &prior_key)?.context("missing replay predecessor")?,
    )?;
    ensure!(
        actual_turn.turn_id == actual
            && actual != assigned
            && original.turn_id == assigned
            && prior.attempt_id == prior_id
            && prior.agent_id == attempt.agent_id
            && prior.state == ExecutionAttemptState::Interrupted
            && prior.source_message_id == attempt.source_message_id
            && prior.turn_id == attempt.turn_id
            && prior.source == attempt.source
            && prior
                .binding
                .matches_in_agent(&attempt.binding, &attempt.agent_id)
            && prior.provenance == attempt.provenance
            && original.terminal.as_ref().map(|summary| summary.kind)
                == Some(TurnTerminalKind::Interrupted)
            && (batchless || provider_replay::turn_has_activation(&actual_turn, attempt))
            && provider_replay::original_turn_matches(&original, &actual_turn, &prior)
            && actual_turn.replay.as_ref().is_some_and(|replay| {
                replay.source_turn_id == assigned
                    && replay.source_message_id == source
                    && replay.reason == "interrupted_queue_claim_reentry"
                    && replay
                        .prior_terminal
                        .as_ref()
                        .is_none_or(|summary| original.terminal.as_ref() == Some(summary))
            }),
        "canonical replay Turn does not match its exact interrupted predecessor"
    );
    if let Some(ancestor_id) = &prior.recovery_of_attempt_id {
        let key = Key::new(Family::Attempt, ancestor_id);
        ensure!(
            canonical_input::revision_on(tx, scope, &key)?.is_some(),
            "replay ancestor lacks canonical incarnation membership"
        );
        let ancestor: ExecutionAttempt = serde_json::from_str(
            &payload_on(tx, &attempt.agent_id, &key)?.context("missing replay ancestor")?,
        )?;
        ensure!(
            ancestor.attempt_id == *ancestor_id && ancestor.agent_id == attempt.agent_id,
            "canonical replay ancestor differs from its stored identity"
        );
        if ancestor.source_message_id == prior.source_message_id {
            // This branch only proves a replay of the immutable assignment.
            // Longer scheduler chains can have a different immediate Turn.
            // Leave them to their exact attachment/Task recovery evidence;
            // do not infer a provider edge or reject the unrelated Attempt.
            return Ok(None);
        }
    }
    Ok(Some(actual))
}

/// A scheduler claim can predate both the Turn and Task result settlement.
/// Check the exact durable Task contract without turning it into Turn evidence.
fn exact_idle_task_result_claim(
    tx: &Transaction<'_>,
    attempt: &ExecutionAttempt,
    message: &MessageEnvelope,
    task_id: &str,
) -> Result<bool> {
    let (Some(work_item_id), Some(fence)) = (
        attempt.binding.work_item_id(),
        attempt.admitted_fences.rejoin.as_ref(),
    ) else {
        return Ok(false);
    };
    if message.kind != MessageKind::TaskResult
        || message.authority_class != AuthorityClass::RuntimeInstruction
        || message.delivery_surface != Some(MessageDeliverySurface::TaskRejoin)
        || message.admission_context != Some(AdmissionContext::RuntimeOwned)
        || message.task_id.as_deref() != Some(task_id)
        || message.work_item_id.as_deref() != Some(work_item_id)
        || !matches!(&message.origin, MessageOrigin::Task { task_id: id } if id == task_id)
    {
        return Ok(false);
    }

    let task: Option<(String, String)> = tx
        .query_row(
            "SELECT status,payload_json FROM tasks WHERE task_id=?1 AND owner_agent_id=?2",
            params![task_id, attempt.agent_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((status, payload)) = task else {
        return Ok(false);
    };
    let task: TaskRecord = serde_json::from_str(&payload)?;
    if task.id != task_id
        || task.agent_id != attempt.agent_id
        || task.work_item_id.as_deref() != Some(work_item_id)
        || !holon_domain::is_terminal_task_status(&task.status)
        || serde_json::to_value(&task.status)?.as_str() != Some(&status)
        || task.rejoin_fence().as_ref() != Ok(fence)
    {
        return Ok(false);
    }

    let settlement = holon_storage::task_result_settlement::latest_for_message_on(tx, &message.id)?;
    Ok(settlement.is_none_or(|record| {
        record.agent_id == attempt.agent_id
            && record.task_id == task_id
            && record.message_id == message.id
            && record.work_item_id.as_deref() == Some(work_item_id)
            && record.rejoin_generation == fence.generation
            && record.source == fence.source
            && record.task_status == status
            && match record.state {
                TaskResultSettlementState::PersistedPending => record.activation_id.is_none(),
                TaskResultSettlementState::CallerAdmitted => {
                    record.activation_id.as_deref() == Some(attempt.attempt_id.as_str())
                }
                TaskResultSettlementState::Settled => false,
            }
    }))
}

fn strict_unstarted(
    tx: &Transaction<'_>,
    scope: Option<&InputEvidenceScope>,
    attempt: &ExecutionAttempt,
    state: Option<&AgentState>,
) -> Result<bool> {
    use crate::domain::execution_protocol::ExecutionSourceIdentity;

    let Some(state) = state else { return Ok(false) };
    let Some(source) = attempt.source_message_id.as_deref() else {
        return Ok(false);
    };
    let active_interjection =
        state.status == AgentStatus::AwakeRunning && state.current_run_id.is_some();
    // An idle agent can retain an unrelated finished Turn's binding. The
    // exact source, activation and Turn checks below rule out this claim.
    let idle_claim = state.status == AgentStatus::AwakeIdle
        && scope.is_some()
        && attempt.run_id.is_none()
        && attempt.terminal_outcome_id.is_none()
        && attempt.binding.matches_agent_partition(&attempt.agent_id)
        && state.current_run_id.is_none();
    if attempt.state != ExecutionAttemptState::Open
        || !(active_interjection || idle_claim)
        || state.current_execution_binding.as_ref().is_some_and(|b| {
            b.activation_id.as_deref() == Some(attempt.attempt_id.as_str())
                || (idle_claim && b.source_message_id == source)
                || attempt.turn_id.as_deref() == Some(b.turn_id.as_str())
        })
        || attempt
            .turn_id
            .as_ref()
            .is_some_and(|id| state.current_turn_id.as_ref() == Some(id))
        || source_assignment(tx, attempt)?.is_some()
    {
        return Ok(false);
    }
    if idle_claim {
        if let Some(hint) = attempt.turn_id.as_deref() {
            if canonical_turn(tx, &attempt.agent_id, hint)? {
                return Ok(false);
            }
        }
    }
    let message: Option<(String, Option<i64>)> = tx
        .query_row(
            "SELECT payload_json,message_seq FROM messages WHERE message_id=?1 AND agent_id=?2",
            params![source, attempt.agent_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((payload, seq)) = message else {
        return Ok(false);
    };
    let message: MessageEnvelope = serde_json::from_str(&payload)?;
    if message.agent_id != attempt.agent_id
        || message.id != source
        || message.message_seq.and_then(|s| i64::try_from(s).ok()) != seq
        || message.message_seq != Some(attempt.source.generation)
        || message.message_seq != Some(attempt.admitted_fences.source_revision)
        || (message.turn_id != attempt.turn_id
            && !isolated_delivery_hint_tx(tx, attempt, &message)?
            && !discarded_plain_delivery_hint_tx(tx, scope, attempt, &message)?)
    {
        return Ok(false);
    }
    let exact_idle_source = !idle_claim
        || match &attempt.source.identity {
            ExecutionSourceIdentity::QueueMessage { message_id }
            | ExecutionSourceIdentity::InternalFollowup { message_id }
            | ExecutionSourceIdentity::TriggeredWait {
                trigger_message_id: message_id,
                ..
            }
            | ExecutionSourceIdentity::RuntimeRecovery {
                recovery_id: message_id,
            } => message_id == source,
            ExecutionSourceIdentity::WorkItemContinuation { work_item_id } => {
                message.work_item_id.as_ref() == Some(work_item_id)
                    && attempt.binding.work_item_id() == Some(work_item_id.as_str())
            }
            ExecutionSourceIdentity::TaskResult {
                task_id,
                result_message_id,
            } => {
                result_message_id == source
                    && exact_idle_task_result_claim(tx, attempt, &message, task_id)?
            }
            _ => false,
        };
    if !exact_idle_source {
        return Ok(false);
    }
    let queue: Option<(String, String, String)> = tx
        .query_row(
            "SELECT agent_id,status,payload_json FROM queue_entries WHERE message_id=?1",
            [source],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((agent, status, queue)) = queue else {
        return Ok(false);
    };
    let queue: QueueEntryRecord = serde_json::from_str(&queue)?;
    ensure!(
        agent == queue.agent_id
            && serde_json::to_value(&queue.status)?.as_str() == Some(status.as_str()),
        "claim queue normalized fields differ from payload"
    );
    Ok(queue.agent_id == attempt.agent_id
        && queue.message_id == source
        && (queue.status == QueueEntryStatus::Dequeued
            || (active_interjection && queue.status == QueueEntryStatus::Interjected)))
}

/// Only an exact recovery successor can disambiguate a message-wide assignment.
/// Never observe it recursively: that would prove it from this same edge.
fn assigned_to_successor(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    attempt: &ExecutionAttempt,
    state: Option<&AgentState>,
    turn: &str,
) -> Result<bool> {
    ensure!(
        scope.agent_id == attempt.agent_id,
        "Attempt proof scope changed"
    );
    // The caller already loaded State; only identity is needed for this fence.
    let identity = ContextDurableRead::new(tx, &scope.agent_id).identity_fact()?;
    if !identity.is_some_and(|identity| {
        identity.incarnation == scope.identity_incarnation
            && identity.status == AgentRegistryStatus::Active
    }) {
        return Err(InputEvidenceSnapshotError::RetiredScope.into());
    }
    let ids = {
        let mut stmt = tx.prepare(
            "SELECT attempt_id FROM execution_protocol_attempts
             WHERE agent_id=?1 AND recovery_of_attempt_id=?2 AND identity_incarnation=?3
               AND input_evidence_revision IS NOT NULL LIMIT 2",
        )?;
        let rows = stmt.query_map(
            params![
                attempt.agent_id,
                attempt.attempt_id,
                scope.identity_incarnation
            ],
            |r| r.get::<_, String>(0),
        )?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    };
    let [id] = ids.as_slice() else {
        return Ok(false);
    };
    let key = Key::new(Family::Attempt, id);
    let payload = payload_on(tx, &attempt.agent_id, &key)?.context("recovery successor missing")?;
    let successor: ExecutionAttempt = serde_json::from_str(&payload)?;
    ensure!(
        successor.attempt_id == *id && successor.agent_id == scope.agent_id,
        "recovery successor canonical scope changed"
    );
    if successor.attempt_id == attempt.attempt_id
        || successor.recovery_of_attempt_id.as_deref() != Some(attempt.attempt_id.as_str())
        || successor.source != attempt.source
        || successor.source_message_id != attempt.source_message_id
        || successor.binding != attempt.binding
        || successor.provenance != attempt.provenance
        || successor.admitted_fences.source_revision != successor.source.generation
    {
        return Ok(false);
    }
    if let Some(binding) = state.and_then(|s| s.current_execution_binding.as_ref()) {
        if binding.turn_id == turn {
            return Ok(binding.activation_id.as_deref() == Some(id.as_str())
                && successor.source_message_id.as_deref()
                    == Some(binding.source_message_id.as_str()));
        }
    }
    Ok(successor.run_id.is_some() && successor.turn_id.as_deref() == Some(turn))
}

/// Consistent Attempt attribution for projection-mismatch diagnostics: every
/// caller prints the same fields in the same order so incidents can be
/// correlated without re-deriving payload references.
fn attempt_attribution(attempt: &ExecutionAttempt) -> String {
    format!(
        "agent {} attempt {} turn {} source_message {}",
        attempt.agent_id,
        attempt.attempt_id,
        attempt.turn_id.as_deref().unwrap_or("none"),
        attempt.source_message_id.as_deref().unwrap_or("none")
    )
}

/// A Turn locator must belong to the same canonical namespace.
fn observed_turn(
    tx: &Transaction<'_>,
    scope: Option<&InputEvidenceScope>,
    agent: &str,
    turn: &str,
) -> Result<bool> {
    if let Some(scope) = scope {
        let key = Key::new(Family::Turn, turn);
        return Ok(canonical_input::revision_on(tx, scope, &key)?.is_some()
            || canonical_input::prune_revision_on(tx, scope, &key)?.is_some());
    }
    canonical_turn(tx, agent, turn)
}

fn closed_claim_on(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    attempt: &ExecutionAttempt,
) -> Result<Option<ClosedClaimObservation>> {
    // A run can be reserved before a Turn is installed (for example a
    // stopped provider pause). The reservation alone is not a Turn edge.
    if (attempt.run_id.is_some() && attempt.turn_id.is_some())
        || !matches!(
            attempt.state,
            ExecutionAttemptState::Interrupted
                | ExecutionAttemptState::Settled
                | ExecutionAttemptState::ProtocolViolation
        )
    {
        return Ok(None);
    }
    let Some(id) = &attempt.terminal_outcome_id else {
        return Ok(None);
    };
    let payload: Option<String> = tx.query_row(
        "SELECT payload_json FROM execution_protocol_outcomes WHERE agent_id=?1 AND attempt_id=?2
           AND outcome_id=?3 AND identity_incarnation=?4 AND input_evidence_revision IS NOT NULL",
        params![scope.agent_id, attempt.attempt_id, id, scope.identity_incarnation],
        |row| row.get(0),
    ).optional()?;
    let Some(payload) = payload else {
        return Ok(None);
    };
    let outcome = crate::runtime_db::outcome_reads::decode_outcome_payload(&payload)?;
    ensure!(
        outcome.attempt_id == attempt.attempt_id
            && outcome.outcome_id == *id
            && outcome.outcome.matches_binding(&attempt.binding),
        "claim-only outcome does not match canonical Attempt"
    );
    Ok(Some(ClosedClaimObservation {
        state: attempt.state,
        outcome_id: id.clone(),
    }))
}

pub(super) fn observe(
    tx: &Transaction<'_>,
    scope: Option<&InputEvidenceScope>,
    attempt: &ExecutionAttempt,
    prior: Option<&AttemptTurnProof>,
) -> Result<AttemptTurnProof> {
    if let Some(scope) = scope {
        ensure!(
            scope.agent_id == attempt.agent_id,
            "Attempt observation scope changed"
        );
        ensure!(
            canonical_input::revision_on(
                tx,
                scope,
                &Key::new(Family::Attempt, &attempt.attempt_id)
            )?
            .is_some(),
            "Attempt has no canonical membership in this incarnation"
        );
    }
    if let Some(prior) = prior {
        ensure!(
            prior.matches_attempt(attempt),
            "Attempt Turn proof source/fences changed"
        );
        if scope.is_none() && prior.hint_turn_id != attempt.turn_id {
            ensure!(
                attempt
                    .turn_id
                    .as_deref()
                    .map(|id| canonical_turn(tx, &attempt.agent_id, id))
                    .transpose()?
                    .unwrap_or(false),
                "Attempt changed its hint without a canonical Turn"
            );
        }
    }
    let state = state_on(tx, &attempt.agent_id)?;
    let (assignment, canonical_closed_claim) = match scope {
        Some(scope) => (
            source_assignment(tx, attempt)?,
            closed_claim_on(tx, scope, attempt)?,
        ),
        None => (None, None),
    };
    let mut turns = BTreeSet::new();
    if let Some(turn) = attempt.turn_id.as_deref() {
        // A preallocated hint is not, on its own, a Turn edge.
        if observed_turn(tx, scope, &attempt.agent_id, turn)? {
            if canonical_closed_claim.is_some()
                && assignment.is_none()
                && !state
                    .as_ref()
                    .and_then(|state| state.current_execution_binding.as_ref())
                    .is_some_and(|binding| {
                        binding.activation_id.as_deref() == Some(attempt.attempt_id.as_str())
                            && binding.turn_id == turn
                    })
            {
                return Err(InputEvidenceSnapshotError::NeedsPreparation(format!(
                    "closed historical claim cannot acquire an actual Turn for {}",
                    attempt_attribution(attempt)
                ))
                .into());
            }
            turns.insert(Key::new(Family::Turn, turn));
        }
    }
    if let Some(binding) = state
        .as_ref()
        .and_then(|s| s.current_execution_binding.as_ref())
    {
        if binding.activation_id.as_deref() == Some(attempt.attempt_id.as_str())
            || ((scope.is_none() || attempt.run_id.is_some())
                && attempt.source_message_id.as_deref() == Some(binding.source_message_id.as_str())
                && attempt.turn_id.as_deref() == Some(binding.turn_id.as_str()))
        {
            turns.insert(Key::new(Family::Turn, &binding.turn_id));
        }
    }
    let assignment = if scope.is_none() {
        source_assignment(tx, attempt)?
    } else {
        assignment
    };
    if let Some(turn) = assignment {
        if scope.is_none() && !canonical_turn(tx, &attempt.agent_id, &turn)? {
            return Err(InputEvidenceSnapshotError::UnprovableAttemptTurn(
                UnprovableAttemptTurn::from_attempt(
                    attempt,
                    "started/assigned Attempt Turn is missing",
                    Some(turn),
                ),
            )
            .into());
        }
        let successor_owned = if turns.is_empty()
            && attempt.state == ExecutionAttemptState::Interrupted
            && attempt.run_id.is_none()
        {
            match scope {
                Some(scope) => assigned_to_successor(tx, scope, attempt, state.as_ref(), &turn)?,
                None => false,
            }
        } else {
            false
        };
        if !successor_owned {
            if let Some(scope) = scope {
                if let Some(replay) = replay_turn_on(tx, scope, attempt, &turn)? {
                    turns.insert(Key::new(Family::Turn, replay));
                }
            }
            turns.insert(Key::new(Family::Turn, turn));
        }
    }
    if let Some(prior) = prior {
        turns.extend(prior.turn_keys.iter().cloned());
    }
    for key in &turns {
        if !observed_turn(tx, scope, &attempt.agent_id, &key.id)? {
            return Err(InputEvidenceSnapshotError::UnprovableAttemptTurn(
                UnprovableAttemptTurn::from_attempt(
                    attempt,
                    "started/assigned Attempt Turn is missing",
                    Some(key.id.clone()),
                ),
            )
            .into());
        }
    }
    let mut closed_claim = prior.and_then(|proof| proof.closed_claim.clone());
    if closed_claim.is_some() && !turns.is_empty() {
        return Err(InputEvidenceSnapshotError::NeedsPreparation(format!(
            "closed historical claim cannot acquire an actual Turn for {}",
            attempt_attribution(attempt)
        ))
        .into());
    }
    if turns.is_empty() && prior.is_none() {
        let unstarted = strict_unstarted(tx, scope, attempt, state.as_ref())?;
        if !unstarted {
            closed_claim = match scope {
                Some(_) => canonical_closed_claim,
                None => closed_claim::original_observation(tx, attempt, state.as_ref())?,
            };
            if closed_claim.is_none() {
                return Err(InputEvidenceSnapshotError::UnprovableAttemptTurn(
                    UnprovableAttemptTurn::from_attempt(
                        attempt,
                        match scope {
                            Some(_) => {
                                "Attempt has no actual Turn or canonical claim-only relation"
                            }
                            None => "Attempt lacks fixed claim-only Turn proof",
                        },
                        attempt.turn_id.clone(),
                    ),
                )
                .into());
            }
        } else if let Some(scope) = scope {
            let source = attempt
                .source_message_id
                .as_deref()
                .context("unstarted Attempt has no source")?;
            ensure!(
                canonical_input::revision_on(tx, scope, &Key::new(Family::Message, source))?
                    .is_some(),
                "unstarted Attempt source is not owned by this incarnation"
            );
        }
    }
    let mut proof = AttemptTurnProof::for_output(attempt, turns);
    proof.closed_claim = closed_claim;
    Ok(proof)
}

pub(super) fn for_current(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    _binding: &Binding,
    attempt: &ExecutionAttempt,
) -> Result<AttemptTurnProof> {
    observe(tx, Some(scope), attempt, None)
}

pub(super) fn for_load(
    tx: &Transaction<'_>,
    scope: &InputEvidenceScope,
    binding: &Binding,
    attempt: &ExecutionAttempt,
) -> Result<AttemptTurnProof> {
    for_current(tx, scope, binding, attempt)
}

pub(super) fn capture(
    tx: &Transaction<'_>,
    seed: &str,
    phase: &str,
    attempt: &ExecutionAttempt,
) -> Result<AttemptTurnProof> {
    let proof = observe(tx, None, attempt, None)?;
    let json = serde_json::to_string(&proof)?;
    tx.execute("INSERT INTO input_evidence_seed_attempt_turns(seed_id,capture_phase,attempt_id,proof_json) VALUES(?1,?2,?3,?4) ON CONFLICT DO NOTHING",params![seed,phase,attempt.attempt_id,json])?;
    let actual:String=tx.query_row("SELECT proof_json FROM input_evidence_seed_attempt_turns WHERE seed_id=?1 AND capture_phase=?2 AND attempt_id=?3",params![seed,phase,attempt.attempt_id],|r|r.get(0))?;
    ensure!(actual == json, "fixed Attempt Turn proof changed");
    Ok(proof)
}

#[cfg(holon_lib_test_shard = "b")]
#[cfg(test)]
mod tests {
    use super::*;
    use crate::{domain::execution_protocol::*, runtime_db::RuntimeDb, types::*};

    #[test]
    fn canonical_turn_membership_excludes_foreign_incarnations() -> Result<()> {
        let mut connection = rusqlite::Connection::open_in_memory()?;
        let tx = connection.transaction()?;
        tx.execute_batch(
            "CREATE TABLE turn_records(agent_id TEXT,turn_id TEXT,identity_incarnation INTEGER,input_evidence_revision INTEGER);
             CREATE TABLE input_evidence_prune_tombstones(agent_id TEXT,identity_incarnation INTEGER,family TEXT,record_id TEXT,prune_revision INTEGER);
             INSERT INTO turn_records VALUES('agent','turn',1,5);
             INSERT INTO input_evidence_prune_tombstones
               (agent_id,identity_incarnation,family,record_id,prune_revision)
             VALUES('agent',1,'turn','pruned',6);",
        )?;
        let first = InputEvidenceScope {
            agent_id: "agent".into(),
            identity_incarnation: 1,
        };
        let second = InputEvidenceScope {
            identity_incarnation: 2,
            ..first.clone()
        };
        for id in ["turn", "pruned"] {
            assert!(observed_turn(&tx, Some(&first), "agent", id)?);
            assert!(!observed_turn(&tx, Some(&second), "agent", id)?);
        }
        assert!(!observed_turn(&tx, Some(&first), "agent", "hint")?);
        Ok(())
    }

    #[test]
    fn input_claim_only_isolation_requires_the_exact_dispatched_delivery() -> Result<()> {
        for variant in [
            "exact",
            "missing",
            "activation",
            "queued",
            "caller",
            "bindings",
        ] {
            let dir = tempfile::tempdir()?;
            let db = RuntimeDb::open_and_migrate(
                dir.path().join("runtime.sqlite"),
                dir.path().join("runtime.lock"),
            )?;
            db.transaction(|tx| {
                let caller = AgentMessageCallerContext {
                    caller_principal: "runtime:agent-invocation".into(),
                    caller_agent_id: Some("caller".into()),
                    principal_kind: AgentMessagePrincipalKind::RuntimeCapability,
                    route: "agent_invocation".into(),
                    origin: MessageOrigin::Task { task_id: "caller-task".into() },
                    authority_class: AuthorityClass::RuntimeInstruction,
                    delivery_surface: MessageDeliverySurface::RuntimeSystem,
                    admission_context: AdmissionContext::RuntimeOwned,
                    current_turn_id: Some("caller-turn".into()),
                    current_task_id: Some("caller-task".into()),
                    current_work_item_id: Some("caller-work".into()),
                    inherited_routing_context: None, routing_activation_id: None,
                };
                let mut prepared = crate::runtime::AgentMessageDeliveryService::prepare(
                    AgentMessageSendRequest {
                        target_agent_id: "target".into(),
                        content: MessageBody::Text { text: "legacy invocation".into() },
                        client_idempotency_key: "legacy".into(), correlation_id: None,
                        causation_id: None, requested_priority: None, forward: false, reply_context_id: None,
                    }, caller.clone(),
                )?;
                prepared.message.turn_id.clone_from(&caller.current_turn_id);
                prepared.message.task_id.clone_from(&caller.current_task_id);
                prepared.message.work_item_id.clone_from(&caller.current_work_item_id);
                let message = crate::runtime_db::evidence::append_message_tx(tx, &prepared.message)?.0;
                let mut state = AgentState::new("target");
                state.status = AgentStatus::AwakeRunning;
                state.current_run_id = Some("original-claim-run".into());
                crate::runtime_db::evidence::upsert_agent_state_tx(tx, &state)?;
                crate::runtime_db::repositories::upsert_queue_entry_tx(tx, &QueueEntryRecord {
                    message_id: message.id.clone(), agent_id: "target".into(),
                    priority: message.priority.clone(), status: QueueEntryStatus::Dequeued,
                    created_at: message.created_at, updated_at: message.created_at,
                })?;
                let attempt = ExecutionAttempt {
    input_projection: None,
                    attempt_id: "original-claim".into(), agent_id: "target".into(),
                    source_message_id: Some(message.id.clone()),
                    source: ExecutionSource {
                        identity: ExecutionSourceIdentity::QueueMessage { message_id: message.id.clone() },
                        generation: message.message_seq.unwrap(),
                    },
                    binding: crate::domain::execution_protocol::ExecutionBinding::AgentLifecycle {
                        agent_id: "target".into(),
                    },
                    provenance: ExecutionProvenance {
                        origin: ExecutionOrigin::Task, trust: ExecutionTrust::RuntimeInstruction,
                        priority: ExecutionPriority::Normal, correlation_id: None, causation_id: None,
                    },
                    admitted_fences: AdmittedFences {
                        source_revision: message.message_seq.unwrap(), work_item_source_revision: None,
                        work_item_generation: None, rejoin: None, agent_control_revision: 1,
                        host_registry_revision: 1,
                    },
                    state: ExecutionAttemptState::Open, run_id: None, turn_id: None,
                    recovery_of_attempt_id: None, terminal_outcome_id: None,
                    admitted_at: message.created_at.to_rfc3339(), terminal_at: None,
                };
                let mut execution = ExecutionProtocolState::empty("target");
                execution.attempts.insert(attempt.attempt_id.clone(), attempt.clone());
                crate::runtime_db::transitions::persist_state_tx(tx, &execution)?;
                let mut delivery = prepared.record;
                delivery.outcome = AgentMessageDeliveryOutcome::Accepted;
                delivery.state = AgentMessageDeliveryState::Dispatched;
                delivery.activation_id = Some(attempt.attempt_id.clone());
                match variant {
                    "activation" => delivery.activation_id = Some("different-claim".into()),
                    "queued" => delivery.state = AgentMessageDeliveryState::Queued,
                    "caller" => delivery.caller.caller_agent_id = Some("target".into()),
                    "bindings" => delivery.caller.current_turn_id = Some("different-turn".into()),
                    _ => {},
                }
                if variant != "missing" {
                    crate::runtime_db::agent_message_delivery::insert_delivery_tx(tx, &delivery)?;
                }
                let actual = crate::runtime_db::transitions::execution_protocol_repository::load_state_unchecked_tx(tx, "target")?;
                let proof = observe(tx, None, &actual.attempts[&attempt.attempt_id], None);
                if variant == "exact" {
                    assert!(proof?.turn_keys.is_empty());
                } else {
                    assert!(proof.is_err(), "{variant} must not grant claim-only isolation");
                }
                let stored: String = tx.query_row("SELECT payload_json FROM messages WHERE message_id=?1", [&message.id], |row| row.get(0))?;
                assert_eq!(serde_json::from_str::<MessageEnvelope>(&stored)?.turn_id, caller.current_turn_id);
                Ok(())
            })?;
        }
        Ok(())
    }
}
