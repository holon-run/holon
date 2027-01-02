//! Verified `model_lineage_recovery` reply-route reconstruction.
//!
//! Delivery records prove who sent an original request; the live execution
//! and its verified provider-recovery lineage prove whether this recovery turn
//! may still answer that request. Neither side suffices alone.

use std::collections::BTreeSet;

use anyhow::Result;
use rusqlite::{params, OptionalExtension, Transaction};

use super::{
    foreign_turn_bound_tx, idle_batch_admits_reply_source, live_batch_admits_reply_source, remote,
};
use crate::{
    domain::execution_protocol::{
        ExecutionAttempt, ExecutionAttemptState, ExecutionProtocolState, ExecutionSourceIdentity,
    },
    runtime::provider_recovery::{self, ProviderRecoverySource},
    types::{
        AgentMessageDeliveryRecord, AgentMessageDeliveryState, MessageEnvelope, TurnRecord,
        TurnTerminalKind, TurnTriggerSummary,
    },
};

const MAX_DIRECTIVE_HOPS: usize = 64;
const MAX_RECOVERY_ATTEMPT_HOPS: usize = 128;

pub(super) struct VerifiedProviderRecoveryHop {
    pub turn: TurnRecord,
    pub anchor_message_id: String,
    pub attempts: Vec<ExecutionAttempt>,
    pub replayed_source: Option<(TurnRecord, ExecutionAttempt)>,
}

pub(super) struct VerifiedProviderRecoveryChain {
    pub source: ProviderRecoverySource,
    hops: Vec<VerifiedProviderRecoveryHop>,
    chain_input_ids: BTreeSet<String>,
}

impl VerifiedProviderRecoveryChain {
    pub(super) fn contains_chain_input(&self, message_id: &str) -> bool {
        self.chain_input_ids.contains(message_id)
    }

    pub(super) fn admits_local_reply_source_tx(
        &self,
        tx: &Transaction<'_>,
        agent_id: &str,
        message: &MessageEnvelope,
        delivery: &AgentMessageDeliveryRecord,
    ) -> Result<bool> {
        if !delivery.authenticates_agent_message(message) {
            return Ok(false);
        }
        self.admits_chain_delivery_tx(tx, agent_id, message, delivery)
    }

    /// Preserve local implicit-route ambiguity when a recovered turn also carries
    /// an authenticated remote invocation, without altering `reply_remote` scope.
    pub(super) fn admits_remote_invocation_ambiguity_tx(
        &self,
        tx: &Transaction<'_>,
        agent_id: &str,
        message: &MessageEnvelope,
        delivery: &AgentMessageDeliveryRecord,
    ) -> Result<bool> {
        if !remote::authenticates_invocation(delivery, message) {
            return Ok(false);
        }
        self.admits_chain_delivery_tx(tx, agent_id, message, delivery)
    }

    fn admits_chain_delivery_tx(
        &self,
        tx: &Transaction<'_>,
        agent_id: &str,
        message: &MessageEnvelope,
        delivery: &AgentMessageDeliveryRecord,
    ) -> Result<bool> {
        if holon_domain::message_has_provider_recovery_provenance(message)
            || matches!(
                delivery.state,
                AgentMessageDeliveryState::Failed
                    | AgentMessageDeliveryState::CancelledByDeletion
                    | AgentMessageDeliveryState::Rejected
            )
        {
            return Ok(false);
        }
        if self.admits_root_anchor_tx(tx, agent_id, message, delivery)? {
            return Ok(true);
        }
        self.admits_batch_member_tx(tx, agent_id, message, delivery)
    }

    fn admits_root_anchor_tx(
        &self,
        tx: &Transaction<'_>,
        agent_id: &str,
        message: &MessageEnvelope,
        delivery: &AgentMessageDeliveryRecord,
    ) -> Result<bool> {
        let Some(root_hop) = self.hops.first() else {
            return Ok(false);
        };
        if message.id != self.source.root_message.id
            || *message != self.source.root_message
            || root_hop.anchor_message_id != message.id
            || !root_hop.turn.input_message_ids.contains(&message.id)
        {
            return Ok(false);
        }
        let root_ingress_turn_id = root_hop
            .turn
            .replay
            .as_ref()
            .filter(|replay| {
                replay.source_message_id == message.id
                    && replay.reason == "interrupted_queue_claim_reentry"
            })
            .map(|replay| replay.source_turn_id.as_str())
            .unwrap_or(root_hop.turn.turn_id.as_str());
        let assigned_turn =
            holon_storage::conversation::context_assigned_turn_tx(tx, agent_id, &message.id)
                .ok()
                .flatten();
        if assigned_turn.as_deref() != Some(root_ingress_turn_id)
            && assigned_turn.as_deref() != Some(root_hop.turn.turn_id.as_str())
        {
            return Ok(false);
        }
        let attempts_match_turn = root_hop.attempts.iter().all(|attempt| {
            attempt.turn_id.is_none()
                || attempt.turn_id.as_deref() == Some(root_ingress_turn_id)
                || attempt.turn_id.as_deref() == Some(root_hop.turn.turn_id.as_str())
        });
        if !attempts_match_turn {
            return Ok(false);
        }
        let queue_status = tx
            .query_row(
                "SELECT status FROM queue_entries WHERE agent_id = ?1 AND message_id = ?2",
                params![agent_id, message.id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        let ingress_matches = match message.turn_id.as_deref() {
            None => queue_status.as_deref() == Some("processed"),
            Some(stamped)
                if stamped == root_ingress_turn_id || stamped == root_hop.turn.turn_id =>
            {
                queue_status
                    .as_deref()
                    .is_none_or(|status| status == "processed")
            }
            Some(legacy_hint) => {
                queue_status.as_deref() == Some("processed")
                    && !foreign_turn_bound_tx(tx, agent_id, legacy_hint)?
            }
        };
        if !ingress_matches {
            return Ok(false);
        }
        let activation_matches = delivery
            .activation_id
            .as_deref()
            .is_none_or(|activation_id| {
                root_hop
                    .attempts
                    .iter()
                    .any(|attempt| attempt.attempt_id == activation_id)
            });
        let turn_matches = delivery.turn_id.as_deref().is_none_or(|turn_id| {
            turn_id == root_hop.turn.turn_id || turn_id == root_ingress_turn_id
        });
        Ok(activation_matches && turn_matches)
    }

    fn admits_batch_member_tx(
        &self,
        tx: &Transaction<'_>,
        agent_id: &str,
        message: &MessageEnvelope,
        delivery: &AgentMessageDeliveryRecord,
    ) -> Result<bool> {
        let interjected = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM queue_entries
             WHERE agent_id = ?1 AND message_id = ?2 AND status = 'interjected')",
            params![agent_id, message.id],
            |row| row.get::<_, bool>(0),
        )?;
        if !interjected {
            return Ok(false);
        }
        for hop in &self.hops {
            if !hop.turn.input_message_ids.contains(&message.id) {
                continue;
            }
            for attempt in &hop.attempts {
                if admits_batch_member_on_turn_attempt_tx(
                    tx,
                    &hop.turn,
                    attempt,
                    &hop.anchor_message_id,
                    message,
                    delivery,
                )? {
                    return Ok(true);
                }
            }
            if let Some((replayed_turn, initial_attempt)) = hop.replayed_source.as_ref() {
                if admits_batch_member_on_turn_attempt_tx(
                    tx,
                    replayed_turn,
                    initial_attempt,
                    &hop.anchor_message_id,
                    message,
                    delivery,
                )? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

fn admits_batch_member_on_turn_attempt_tx(
    tx: &Transaction<'_>,
    batch_turn: &TurnRecord,
    attempt: &ExecutionAttempt,
    anchor_message_id: &str,
    message: &MessageEnvelope,
    delivery: &AgentMessageDeliveryRecord,
) -> Result<bool> {
    if delivery
        .turn_id
        .as_deref()
        .is_some_and(|turn_id| turn_id != batch_turn.turn_id)
    {
        return Ok(false);
    }
    // Bind structural validation, candidate membership, and delivery
    // association to the exact same batch; evaluate idle and live
    // independently before combining their verdicts.
    let idle_delivery_ok = delivery.activation_id.is_none() && delivery.turn_id.is_none();
    let idle_admitted = idle_delivery_ok
        && idle_batch_admits_reply_source(
            tx,
            batch_turn,
            &attempt.attempt_id,
            anchor_message_id,
            message,
            true,
        )?;
    let live_delivery_ok = (delivery.activation_id.is_none() && delivery.turn_id.is_none())
        || (delivery.activation_id.as_deref() == Some(attempt.attempt_id.as_str())
            && delivery.turn_id.as_deref() == Some(batch_turn.turn_id.as_str()));
    let live_admitted = live_delivery_ok
        && delivery.accepted_at.is_some()
        && live_batch_admits_reply_source(tx, batch_turn, &attempt.attempt_id, message)?;
    Ok(idle_admitted || live_admitted)
}

pub(super) fn resolve_verified_provider_recovery_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    turn: &TurnRecord,
    attempt: &ExecutionAttempt,
    binding_source_id: &str,
) -> Result<Option<VerifiedProviderRecoveryChain>> {
    if attempt.recovery_of_attempt_id.is_none()
        || !matches!(
            &attempt.source.identity,
            ExecutionSourceIdentity::RuntimeRecovery { recovery_id }
                if recovery_id == binding_source_id
        )
    {
        return Ok(None);
    }
    let Some(anchor) = read_agent_message_tx(tx, agent_id, binding_source_id)? else {
        return Ok(None);
    };
    if !holon_domain::message_has_provider_recovery_provenance(&anchor)
        || turn.trigger.as_ref() != Some(&TurnTriggerSummary::from_message(&anchor))
    {
        return Ok(None);
    }
    let Some(protocol) = load_targeted_recovery_protocol_tx(tx, agent_id, attempt, &anchor)? else {
        return Ok(None);
    };
    let Ok(Some(source)) = provider_recovery::resolve_for_context_with_sources(
        &anchor,
        || Ok(Some(protocol.clone())),
        |id| read_agent_message_tx(tx, agent_id, id),
        |id| read_agent_turn_tx(tx, agent_id, id),
        |id| holon_storage::conversation::context_assigned_turn_tx(tx, agent_id, id),
    ) else {
        return Ok(None);
    };
    if !source.matches_attempt(&anchor, turn, attempt, &protocol, |id| {
        read_agent_turn_tx(tx, agent_id, id)
    })? {
        return Ok(None);
    }

    let mut hops = Vec::with_capacity(source.source_turns.len());
    let mut chain_input_ids = BTreeSet::new();
    for source_turn in &source.source_turns {
        if source_turn.agent_id != agent_id
            || source_turn.effective_owner() != turn.effective_owner()
            || !source_turn
                .terminal
                .as_ref()
                .is_some_and(|terminal| provider_recovery::is_recoverable_terminal(terminal.kind))
        {
            return Ok(None);
        }
        let Some(trigger_id) = source_turn
            .trigger
            .as_ref()
            .and_then(|trigger| trigger.message_id.as_deref())
        else {
            return Ok(None);
        };
        if !source_turn
            .input_message_ids
            .iter()
            .any(|id| id == trigger_id)
        {
            return Ok(None);
        }
        let hop_ingress_turn_id = source_turn
            .replay
            .as_ref()
            .filter(|replay| {
                replay.source_message_id == trigger_id
                    && replay.reason == "interrupted_queue_claim_reentry"
            })
            .map(|replay| replay.source_turn_id.as_str())
            .unwrap_or(source_turn.turn_id.as_str());
        let attempts: Vec<ExecutionAttempt> = source
            .predecessors
            .iter()
            .filter(|prior| prior.source_message_id.as_deref() == Some(trigger_id))
            .cloned()
            .collect();
        // Normal provider failures settle their execution attempt; an
        // Interrupted attempt cannot masquerade as a settled provider hop.
        if attempts.is_empty()
            || attempts
                .last()
                .is_none_or(|settled| settled.state != ExecutionAttemptState::Settled)
            || attempts.iter().any(|prior| {
                prior.agent_id != agent_id
                    || !prior.binding.matches_in_agent(&attempt.binding, agent_id)
                    || !(prior.turn_id.is_none()
                        || prior.turn_id.as_deref() == Some(hop_ingress_turn_id)
                        || prior.turn_id.as_deref() == Some(source_turn.turn_id.as_str()))
            })
        {
            return Ok(None);
        }
        let replayed_source = if hop_ingress_turn_id != source_turn.turn_id {
            match (
                read_agent_turn_tx(tx, agent_id, hop_ingress_turn_id)?,
                attempts
                    .iter()
                    .find(|prior| prior.state == ExecutionAttemptState::Interrupted)
                    .cloned(),
            ) {
                (Some(replayed_turn), Some(initial_attempt))
                    if replayed_turn.effective_owner() == turn.effective_owner()
                        && replayed_turn.terminal.as_ref().is_none_or(|terminal| {
                            terminal.kind == TurnTerminalKind::Interrupted
                        })
                        && replayed_turn
                            .trigger
                            .as_ref()
                            .and_then(|trigger| trigger.message_id.as_deref())
                            == Some(trigger_id)
                        && replayed_turn
                            .input_message_ids
                            .iter()
                            .any(|id| id == trigger_id) =>
                {
                    Some((replayed_turn, initial_attempt))
                }
                _ => None,
            }
        } else {
            None
        };
        chain_input_ids.extend(source_turn.input_message_ids.iter().cloned());
        hops.push(VerifiedProviderRecoveryHop {
            turn: source_turn.clone(),
            anchor_message_id: trigger_id.to_owned(),
            attempts,
            replayed_source,
        });
    }
    if hops.is_empty() {
        return Ok(None);
    }
    Ok(Some(VerifiedProviderRecoveryChain {
        source,
        hops,
        chain_input_ids,
    }))
}

fn read_agent_message_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    message_id: &str,
) -> Result<Option<MessageEnvelope>> {
    tx.query_row(
        "SELECT payload_json FROM messages WHERE agent_id = ?1 AND message_id = ?2",
        params![agent_id, message_id],
        |row| row.get::<_, String>(0),
    )
    .optional()?
    .map(|payload| serde_json::from_str::<MessageEnvelope>(&payload))
    .transpose()
    .map(|opt| opt.filter(|message| message.agent_id == agent_id && message.id == message_id))
    .map_err(Into::into)
}

fn read_agent_turn_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    turn_id: &str,
) -> Result<Option<TurnRecord>> {
    tx.query_row(
        "SELECT payload_json FROM turn_records WHERE agent_id = ?1 AND turn_id = ?2",
        params![agent_id, turn_id],
        |row| row.get::<_, String>(0),
    )
    .optional()?
    .map(|payload| serde_json::from_str::<TurnRecord>(&payload))
    .transpose()
    .map(|opt| opt.filter(|turn| turn.agent_id == agent_id && turn.turn_id == turn_id))
    .map_err(Into::into)
}

/// Two-column equality lookup (`agent_id=? AND <expr>=?`) backed by the
/// `(agent_id, json_extract(payload_json, '$.source_message_id'), ...)`
/// expression indexes (`idx_execution_protocol_source_message` /
/// `idx_execution_attempt_source_run`). Loading every attempt for each hop's
/// `source_message_id` preserves `provider_recovery::resolve_with`'s
/// ambiguous-predecessor detection without scanning the agent's history.
pub(super) const ATTEMPTS_BY_SOURCE_MESSAGE_SQL: &str =
    "SELECT payload_json FROM execution_protocol_attempts \
     WHERE agent_id = ?1 AND json_extract(payload_json, '$.source_message_id') = ?2";

/// Build a bounded protocol slice covering only this recovery chain's attempts
/// and their outcomes via indexed/primary-key lookups, never a full-agent scan.
fn load_targeted_recovery_protocol_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    current_attempt: &ExecutionAttempt,
    anchor: &MessageEnvelope,
) -> Result<Option<ExecutionProtocolState>> {
    let mut protocol = ExecutionProtocolState::empty(agent_id);
    load_attempt_chain_tx(tx, agent_id, &mut protocol, current_attempt.clone())?;

    let mut cursor = anchor.clone();
    let mut seen = BTreeSet::new();
    let mut by_source_stmt = tx.prepare(ATTEMPTS_BY_SOURCE_MESSAGE_SQL)?;
    loop {
        if seen.len() >= MAX_DIRECTIVE_HOPS || !seen.insert(cursor.id.clone()) {
            break;
        }
        let Ok(Some((_, source_message_id, _))) = provider_recovery::continuity_sources(&cursor)
        else {
            return Ok(None);
        };
        let rows = by_source_stmt.query_map(params![agent_id, source_message_id], |row| {
            row.get::<_, String>(0)
        })?;
        for row in rows {
            let candidate: ExecutionAttempt = serde_json::from_str(&row?)?;
            load_attempt_chain_tx(tx, agent_id, &mut protocol, candidate)?;
        }
        let Some(next) = read_agent_message_tx(tx, agent_id, &source_message_id)? else {
            break;
        };
        if holon_domain::message_has_provider_recovery_provenance(&next) {
            cursor = next;
        } else {
            break;
        }
    }
    Ok(Some(protocol))
}

fn load_attempt_chain_tx(
    tx: &Transaction<'_>,
    agent_id: &str,
    protocol: &mut ExecutionProtocolState,
    seed: ExecutionAttempt,
) -> Result<()> {
    let mut current = seed;
    for _ in 0..MAX_RECOVERY_ATTEMPT_HOPS {
        if current.agent_id != agent_id {
            break;
        }
        if let Some(outcome_id) = current.terminal_outcome_id.as_deref() {
            if !protocol.outcomes.contains_key(outcome_id) {
                if let Some(payload) = tx
                    .query_row(
                        "SELECT payload_json FROM execution_protocol_outcomes
                         WHERE agent_id = ?1 AND outcome_id = ?2",
                        params![agent_id, outcome_id],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()?
                {
                    let outcome =
                        crate::runtime_db::outcome_reads::decode_outcome_payload(&payload)?;
                    protocol
                        .outcomes
                        .insert(outcome.outcome_id.clone(), outcome);
                }
            }
        }
        let prior_id = current.recovery_of_attempt_id.clone();
        let attempt_id = current.attempt_id.clone();
        let already_loaded = protocol.attempts.insert(attempt_id, current).is_some();
        if already_loaded {
            break;
        }
        let Some(prior_id) = prior_id else {
            break;
        };
        if protocol.attempts.contains_key(&prior_id) {
            break;
        }
        let Some(payload) = tx
            .query_row(
                "SELECT payload_json FROM execution_protocol_attempts
                 WHERE agent_id = ?1 AND attempt_id = ?2",
                params![agent_id, prior_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?
        else {
            break;
        };
        current = serde_json::from_str(&payload)?;
    }
    Ok(())
}
